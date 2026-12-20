use std::{
    any::TypeId,
    cell::Cell,
    fmt::Debug,
    mem::{MaybeUninit, align_of, size_of},
    ptr,
};

mod arena;
mod refcell;

pub use crate::types::arena::{
    Link, LinkArena, LinkKey, NodeIdx, NodeKey, NodeStore, SignalArena, SignalIdx,
};

/// Zero-sized marker that pins a reactive handle to the thread that created it.
///
/// Handles are thin references into a thread-local node graph: their keys only
/// identify nodes within the creating thread's system, so moving a handle to
/// another thread would silently alias an unrelated node there. A raw pointer
/// is neither `Send` nor `Sync`, and `PhantomData` is zero-sized, `Copy`, and
/// `Clone` — handles keep their layout and their `Copy`/`Clone` impls.
///
/// Every public handle carries this marker; the examples below must not
/// compile — they are the regression test for that guarantee:
///
/// ```compile_fail
/// use samara_signals::*;
/// let s = signal(1);
/// std::thread::spawn(move || { s.get(); }); // `Signal` is `!Send`
/// ```
///
/// ```compile_fail
/// use samara_signals::*;
/// fn share<T: Sync>(_: &T) {}
/// let s = signal(1);
/// share(&s); // `Signal` is `!Sync`
/// ```
///
/// ```compile_fail
/// use samara_signals::*;
/// let c = computed(|_prev: Option<i32>| 1);
/// std::thread::spawn(move || { c.get(); }); // `Computed` is `!Send`
/// ```
///
/// ```compile_fail
/// use samara_signals::*;
/// let e = effect(|| {});
/// std::thread::spawn(move || { e.dispose(); }); // `Effect` is `!Send`
/// ```
///
/// ```compile_fail
/// use samara_signals::*;
/// let sc = scope(|| {});
/// std::thread::spawn(move || { sc.dispose(); }); // `Scope` is `!Send`
/// ```
pub(crate) type Local = std::marker::PhantomData<*const ()>;

/// Trait for type-erased derived node operations.
pub trait ComputedOps {
    fn update(&mut self) -> bool;
    /// Returns raw pointer to the cached value and its `TypeId` in a single
    /// vtable call; panics on a never-evaluated node.
    fn value_ptr(&self) -> (*const (), TypeId);
}

/// Computed node without equality check (always dirty after update)
pub struct ComputedNodeInner<T, F> {
    value: Option<T>,
    getter: F,
}

impl<T: 'static, F: Fn(Option<T>) -> T + 'static> ComputedNodeInner<T, F> {
    pub fn new(getter: F) -> Self {
        Self {
            value: None,
            getter,
        }
    }
}

impl<T: 'static, F: Fn(Option<T>) -> T + 'static> ComputedOps for ComputedNodeInner<T, F> {
    #[inline]
    fn update(&mut self) -> bool {
        self.value = Some((self.getter)(self.value.take()));
        true
    }

    #[inline]
    fn value_ptr(&self) -> (*const (), TypeId) {
        (
            self.value.as_ref().unwrap() as *const T as *const (),
            TypeId::of::<T>(),
        )
    }
}

/// Memo node with equality check (only dirty if value changed)
pub struct MemoNodeInner<T: PartialEq, F> {
    value: Option<T>,
    getter: F,
}

impl<T: PartialEq + 'static, F: Fn() -> T + 'static> MemoNodeInner<T, F> {
    pub fn new(getter: F) -> Self {
        Self {
            value: None,
            getter,
        }
    }
}

impl<T: PartialEq + 'static, F: Fn() -> T + 'static> ComputedOps for MemoNodeInner<T, F> {
    #[inline]
    fn update(&mut self) -> bool {
        let new_value = (self.getter)();
        let changed = self.value.as_ref().is_some_and(|prev| prev != &new_value);
        self.value = Some(new_value);
        changed
    }

    #[inline]
    fn value_ptr(&self) -> (*const (), TypeId) {
        (
            self.value.as_ref().unwrap() as *const T as *const (),
            TypeId::of::<T>(),
        )
    }
}

const INLINE_CAP: usize = 16;
const INLINE_ALIGN: usize = 8;

#[repr(C, align(8))]
struct InlineBuf([MaybeUninit<u8>; INLINE_CAP]);

/// Inline-first type-erased storage for `Signal<T>`.
///
/// Values with `size_of::<T>() <= 16` and `align_of::<T>() <= 8` are stored
/// directly inside `buf` with zero heap allocation, zero pointer indirection,
/// and zero virtual dispatch on reads/writes. Larger or over-aligned values
/// spill to a heap `Box<T>` whose raw pointer sits in `buf`.
pub struct SignalStorage {
    type_id: TypeId,
    drop_fn: Option<unsafe fn(*mut u8)>,
    buf: InlineBuf,
}

impl SignalStorage {
    #[inline(always)]
    const fn is_inline<T>() -> bool {
        size_of::<T>() <= INLINE_CAP && align_of::<T>() <= INLINE_ALIGN
    }

    /// Zero-cost empty placeholder used while swapping out a signal's value
    /// across re-entrant `with`/`update` callbacks.
    #[inline(always)]
    pub fn empty() -> Self {
        Self {
            type_id: TypeId::of::<()>(),
            drop_fn: None,
            buf: InlineBuf([MaybeUninit::uninit(); INLINE_CAP]),
        }
    }

    #[inline]
    pub fn new<T: 'static>(value: T) -> Self {
        let mut buf = InlineBuf([MaybeUninit::uninit(); INLINE_CAP]);
        let drop_fn: Option<unsafe fn(*mut u8)> = if Self::is_inline::<T>() {
            unsafe {
                (buf.0.as_mut_ptr() as *mut T).write(value);
            }
            if std::mem::needs_drop::<T>() {
                unsafe fn drop_inline<T>(p: *mut u8) {
                    unsafe { ptr::drop_in_place(p as *mut T) };
                }
                Some(drop_inline::<T>)
            } else {
                None
            }
        } else {
            let raw = Box::into_raw(Box::new(value));
            unsafe {
                (buf.0.as_mut_ptr() as *mut *mut T).write(raw);
            }
            unsafe fn drop_boxed<T>(p: *mut u8) {
                let raw = unsafe { *(p as *mut *mut T) };
                drop(unsafe { Box::from_raw(raw) });
            }
            Some(drop_boxed::<T>)
        };

        Self {
            type_id: TypeId::of::<T>(),
            drop_fn,
            buf,
        }
    }

    #[inline(always)]
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        if self.type_id != TypeId::of::<T>() {
            return None;
        }
        if Self::is_inline::<T>() {
            Some(unsafe { &*(self.buf.0.as_ptr() as *const T) })
        } else {
            let raw = unsafe { *(self.buf.0.as_ptr() as *const *mut T) };
            Some(unsafe { &*raw })
        }
    }

    #[inline(always)]
    pub fn downcast_mut<T: 'static>(&mut self) -> Option<&mut T> {
        if self.type_id != TypeId::of::<T>() {
            return None;
        }
        if Self::is_inline::<T>() {
            Some(unsafe { &mut *(self.buf.0.as_mut_ptr() as *mut T) })
        } else {
            let raw = unsafe { *(self.buf.0.as_mut_ptr() as *mut *mut T) };
            Some(unsafe { &mut *raw })
        }
    }
}

impl Drop for SignalStorage {
    #[inline]
    fn drop(&mut self) {
        if let Some(drop_fn) = self.drop_fn {
            unsafe { drop_fn(self.buf.0.as_mut_ptr() as *mut u8) };
        }
    }
}

/// Compact borrow state for runtime borrow checking (4 bytes).
/// - bit 31 (`PENDING_REMOVE`): node disposed while borrowed; last borrower frees the slot
/// - bit 30 (`WRITING`): active exclusive write borrow
/// - bits 0..30 (`READ_MASK`): active shared read borrow count
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BorrowState(u32);

impl BorrowState {
    pub const UNUSED: Self = Self(0);
    const PENDING_REMOVE: u32 = 1 << 31;
    const WRITING: u32 = 1 << 30;
    const READ_MASK: u32 = !(Self::PENDING_REMOVE | Self::WRITING);
}

pub struct SignalNode {
    pub value: SignalStorage,
    pub borrow_state: Cell<BorrowState>,
}

impl SignalNode {
    /// Check if a read borrow is allowed, panic if not.
    #[inline]
    pub fn borrow_read_check(&self) {
        let state = self.borrow_state.get().0;
        if (state & BorrowState::WRITING) != 0 {
            panic!("Cannot borrow signal as readable while already borrowed as writable");
        }
        let reads = state & BorrowState::READ_MASK;
        debug_assert!(reads < BorrowState::READ_MASK, "read borrow count overflow");
        self.borrow_state.set(BorrowState(state + 1));
    }

    /// Check that the signal is currently unborrowed (for non-reentrant
    /// in-place mutations on `!needs_drop::<T>()` types where no user code runs).
    #[inline]
    pub fn check_unborrowed_for_write(&self) {
        let state = self.borrow_state.get().0;
        if (state & BorrowState::READ_MASK) != 0 {
            panic!("Cannot borrow signal as writable while already borrowed as readable");
        }
        if (state & BorrowState::WRITING) != 0 {
            panic!("Cannot have multiple write guards to the same signal");
        }
    }

    /// Check if a write borrow is allowed, panic if not.
    #[inline]
    pub fn borrow_write_check(&self) {
        self.check_unborrowed_for_write();
        let state = self.borrow_state.get().0;
        self.borrow_state.set(BorrowState(state | BorrowState::WRITING));
    }

    /// Release a read borrow. Returns `true` if the signal was disposed while
    /// borrowed and this was the final borrow (caller must free the arena slot).
    #[inline]
    pub fn release_read(&self) -> bool {
        let state = self.borrow_state.get().0;
        if (state & BorrowState::READ_MASK) == 0 {
            panic!("Invalid borrow state during read release");
        }
        let next = state - 1;
        self.borrow_state.set(BorrowState(next));
        next == BorrowState::PENDING_REMOVE
    }

    /// Release a write borrow. Returns `true` if the signal was disposed while
    /// borrowed and this was the final borrow (caller must free the arena slot).
    #[inline]
    pub fn release_write(&self) -> bool {
        let state = self.borrow_state.get().0;
        if (state & BorrowState::WRITING) == 0 {
            panic!("Invalid borrow state during write release");
        }
        let next = state & !BorrowState::WRITING;
        self.borrow_state.set(BorrowState(next));
        next == BorrowState::PENDING_REMOVE
    }

    /// Called when the owning node is disposed. If any borrow is currently
    /// active, marks `PENDING_REMOVE` and returns `true` (deferring slot
    /// deallocation until the last borrower drops); otherwise returns `false`.
    #[inline]
    pub fn mark_pending_remove_if_borrowed(&self) -> bool {
        let state = self.borrow_state.get().0;
        if (state & (BorrowState::WRITING | BorrowState::READ_MASK)) != 0 {
            self.borrow_state
                .set(BorrowState(state | BorrowState::PENDING_REMOVE));
            true
        } else {
            false
        }
    }
}

pub struct EffectNode {
    pub effect: Box<dyn FnMut()>,
}

pub enum NodeInner {
    Effect(EffectNode),
    Computed(Box<dyn ComputedOps>),
    Signal(SignalIdx),
    None,
}

#[cfg(feature = "serde")]
impl serde::Serialize for NodeInner {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // Serialize only the variant name, not the contents
        let variant_name = match self {
            NodeInner::Effect(_) => "Effect",
            NodeInner::Computed(_) => "Computed",
            NodeInner::Signal(_) => "Signal",
            NodeInner::None => "None",
        };
        serializer.serialize_str(variant_name)
    }
}

impl Debug for NodeInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Effect(_) => write!(f, "Effect"),
            Self::Computed(_) => write!(f, "Computed"),
            Self::Signal(_) => write!(f, "Signal"),
            Self::None => write!(f, "None"),
        }
    }
}

pub use crate::flags::ReactiveFlags;

pub use crate::types::refcell::RefCell;

pub use crate::types::refcell::{Location, caller};
#[cfg(feature = "serde")]
pub use crate::types::refcell::serialize_location;

use std::cell::{Cell, UnsafeCell};
use std::num::NonZeroU32;

use crate::types::{BorrowState, SignalNode, SignalStorage};

/// Compact 32-bit signal payload index (4 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SignalIdx(NonZeroU32);

impl SignalIdx {
    #[inline(always)]
    fn from_index(idx: usize) -> Self {
        debug_assert!(idx < u32::MAX as usize);
        Self(unsafe { NonZeroU32::new_unchecked((idx as u32) + 1) })
    }

    #[inline(always)]
    pub(crate) fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

const SIGNAL_CHUNK_SHIFT: usize = 6;
const SIGNAL_CHUNK_SIZE: usize = 1 << SIGNAL_CHUNK_SHIFT; // 64 signals per page
const SIGNAL_CHUNK_MASK: usize = SIGNAL_CHUNK_SIZE - 1;

/// Paged, address-stable arena for `SignalNode` payloads that encapsulates all
/// borrow-checking, downcasting, and deferred-drop invariants.
///
/// - Keeps `NodeInner` at 24 bytes so inline signal storage never bloats
///   `Memo`/`Effect` slots.
/// - Allocates in fixed-address 64-slot `Box` pages so creating new signals
///   never moves existing inline values (references returned by
///   `SignalReadGuard::deref` stay valid across arena growth).
/// - Wraps each slot in `UnsafeCell` and checks `BorrowState` through a shared
///   reference *before* ever taking `&mut SignalNode`, preventing Stacked
///   Borrows violations even on failed/caught write attempts.
/// - Defers slot deallocation while any guard/borrow is active so references
///   obtained prior to scope disposal never use-after-free.
#[derive(Default)]
pub struct SignalArena {
    chunks: Vec<Box<[UnsafeCell<Option<SignalNode>>; SIGNAL_CHUNK_SIZE]>>,
    next_slot: usize,
    free: Vec<SignalIdx>,
}

impl SignalArena {
    #[inline(always)]
    fn slot_ptr(&self, idx: SignalIdx) -> *mut Option<SignalNode> {
        let i = idx.index();
        let chunk = i >> SIGNAL_CHUNK_SHIFT;
        let offset = i & SIGNAL_CHUNK_MASK;
        // SAFETY: `idx` was allocated by `insert` so `chunk < chunks.len()`.
        unsafe {
            self.chunks
                .get_unchecked(chunk)
                .get_unchecked(offset)
                .get()
        }
    }

    #[inline(always)]
    fn slot_ref(&self, idx: SignalIdx) -> &SignalNode {
        let ptr = self.slot_ptr(idx);
        debug_assert!(unsafe { (*ptr).is_some() }, "stale SignalIdx");
        unsafe { (*ptr).as_ref().unwrap_unchecked() }
    }

    /// SAFETY: caller must have already verified exclusive write access via
    /// `slot_ref(idx).borrow_write_check()` or `check_unborrowed_for_write()`.
    #[inline(always)]
    unsafe fn slot_mut_unchecked(&self, idx: SignalIdx) -> &mut SignalNode {
        let ptr = self.slot_ptr(idx);
        debug_assert!(unsafe { (*ptr).is_some() }, "stale SignalIdx");
        unsafe { (*ptr).as_mut().unwrap_unchecked() }
    }

    /// Insert a new signal value into the arena and return its index.
    #[inline]
    pub fn insert<T: 'static>(&mut self, initial: T) -> SignalIdx {
        let node = SignalNode {
            value: SignalStorage::new(initial),
            borrow_state: Cell::new(BorrowState::UNUSED),
        };
        if let Some(idx) = self.free.pop() {
            // SAFETY: slot is on the free list so no live handle/guard references it.
            unsafe {
                *self.slot_ptr(idx) = Some(node);
            }
            idx
        } else {
            let i = self.next_slot;
            let chunk = i >> SIGNAL_CHUNK_SHIFT;
            if chunk == self.chunks.len() {
                let page: Box<[UnsafeCell<Option<SignalNode>>; SIGNAL_CHUNK_SIZE]> =
                    Box::new(std::array::from_fn(|_| UnsafeCell::new(None)));
                self.chunks.push(page);
            }
            self.next_slot = i + 1;
            let idx = SignalIdx::from_index(i);
            // SAFETY: fresh slot, no existing references.
            unsafe {
                *self.slot_ptr(idx) = Some(node);
            }
            idx
        }
    }

    /// Remove a signal slot. If any borrow is active, marks `PENDING_REMOVE`
    /// and returns `None` (deferring drop until the last borrower releases);
    /// otherwise removes the slot immediately and returns `Some(SignalNode)` so
    /// the caller can drop `T` *after* releasing the `ReactiveSystem` borrow.
    #[inline]
    pub fn remove(&mut self, idx: SignalIdx) -> Option<SignalNode> {
        if self.slot_ref(idx).mark_pending_remove_if_borrowed() {
            return None;
        }
        let taken = unsafe { (*self.slot_ptr(idx)).take() };
        self.free.push(idx);
        taken
    }

    /// Free a slot whose removal was deferred while a guard/borrow was active.
    #[inline]
    pub fn free_deferred(&mut self, idx: SignalIdx) -> Option<SignalNode> {
        let ptr = self.slot_ptr(idx);
        debug_assert!(unsafe { (*ptr).is_some() }, "double free_deferred on SignalIdx");
        let taken = unsafe { (*ptr).take() };
        self.free.push(idx);
        taken
    }

    // ---- Borrow acquisition & pointer access ----

    /// Increment shared read borrow count (for `SignalReadGuard`).
    #[inline]
    pub fn borrow_read(&self, idx: SignalIdx) {
        self.slot_ref(idx).borrow_read_check();
    }

    /// Acquire exclusive write borrow (for `SignalWriteGuard`).
    #[inline]
    pub fn borrow_write(&self, idx: SignalIdx) {
        self.slot_ref(idx).borrow_write_check();
    }

    /// Increment read borrow and return a downcast `*const T` valid until
    /// `release_read` / `release_read_fast` is called.
    #[inline]
    pub fn acquire_read_ptr<T: 'static>(&self, idx: SignalIdx) -> *const T {
        let node = self.slot_ref(idx);
        node.borrow_read_check();
        node.value
            .downcast_ref::<T>()
            .expect("Signal type mismatch") as *const T
    }

    /// Downcast shared pointer for an already-borrowed guard (`SignalReadGuard`
    /// / `SignalWriteGuard::deref`).
    #[inline]
    pub fn value_ref_ptr<T: 'static>(&self, idx: SignalIdx) -> *const T {
        self.slot_ref(idx)
            .value
            .downcast_ref::<T>()
            .expect("Signal type mismatch") as *const T
    }

    /// Downcast mutable pointer for an already-borrowed `SignalWriteGuard::deref_mut`.
    #[inline]
    pub fn value_mut_ptr<T: 'static>(&self, idx: SignalIdx) -> *mut T {
        // SAFETY: `SignalWriteGuard` holds the exclusive `WRITING` borrow.
        unsafe { self.slot_mut_unchecked(idx) }
            .value
            .downcast_mut::<T>()
            .expect("Signal type mismatch") as *mut T
    }

    // ---- Borrow release ----

    /// Decrement read borrow count; returns `true` only if the slot was
    /// disposed while borrowed and now needs `free_deferred(idx)`.
    #[inline(always)]
    pub fn release_read_fast(&self, idx: SignalIdx) -> bool {
        self.slot_ref(idx).release_read()
    }

    /// Decrement read borrow and free the slot if removal was deferred.
    #[inline]
    pub fn release_read(&mut self, idx: SignalIdx) -> Option<SignalNode> {
        if self.slot_ref(idx).release_read() {
            self.free_deferred(idx)
        } else {
            None
        }
    }

    /// Release write borrow and free the slot if removal was deferred.
    #[inline]
    pub fn release_write(&mut self, idx: SignalIdx) -> Option<SignalNode> {
        if self.slot_ref(idx).release_write() {
            self.free_deferred(idx)
        } else {
            None
        }
    }

    // ---- Checked write operations ----

    /// Borrow-checked replace for `needs_drop::<T>()` values. Returns `(old,
    /// deferred_node)` so both are dropped *after* releasing the system borrow.
    #[inline]
    pub fn replace_value<T: 'static>(
        &mut self,
        idx: SignalIdx,
        value: T,
    ) -> (T, Option<SignalNode>) {
        self.slot_ref(idx).borrow_write_check();
        // SAFETY: `borrow_write_check` just succeeded.
        let old = std::mem::replace(
            unsafe { self.slot_mut_unchecked(idx) }
                .value
                .downcast_mut::<T>()
                .expect("Signal type mismatch"),
            value,
        );
        let deferred = self.release_write(idx);
        (old, deferred)
    }

    /// Non-reentrant in-place mutation for `!needs_drop::<T>()` values where
    /// `f` runs no user code. Checks `borrow_state` via shared ref first.
    #[inline]
    pub fn mutate_unborrowed<T: 'static, R>(
        &self,
        idx: SignalIdx,
        f: impl FnOnce(&mut T) -> R,
    ) -> R {
        self.slot_ref(idx).check_unborrowed_for_write();
        // SAFETY: `check_unborrowed_for_write` confirmed no active borrows.
        let slot = unsafe { self.slot_mut_unchecked(idx) }
            .value
            .downcast_mut::<T>()
            .expect("Signal type mismatch");
        f(slot)
    }

    /// Acquire exclusive write borrow and swap out `SignalStorage` so a user
    /// `update` closure can run with no `ReactiveSystem` borrow held.
    #[inline]
    pub fn take_for_update(&self, idx: SignalIdx) -> SignalStorage {
        self.slot_ref(idx).borrow_write_check();
        // SAFETY: `borrow_write_check` just succeeded.
        std::mem::replace(
            &mut unsafe { self.slot_mut_unchecked(idx) }.value,
            SignalStorage::empty(),
        )
    }

    /// Restore `SignalStorage` after `take_for_update`, release the write
    /// borrow, and return any deferred `SignalNode` if disposed during update.
    #[inline]
    pub fn restore_after_update(
        &mut self,
        idx: SignalIdx,
        value: SignalStorage,
    ) -> Option<SignalNode> {
        // SAFETY: caller holds the exclusive `WRITING` borrow from `take_for_update`.
        unsafe { self.slot_mut_unchecked(idx) }.value = value;
        self.release_write(idx)
    }
}

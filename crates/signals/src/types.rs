use ::slotmap::new_key_type;
use serde::Serialize;
use std::{any::Any, cell::Cell, fmt::Debug};

mod refcell;
mod slotmap;

new_key_type! {
    pub struct LinkKey;
    pub struct NodeKey;
}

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

/// Trait for type-erased derived node operations
pub trait ComputedOps {
    fn update(&mut self) -> bool;
    /// The current value as `&dyn Any`; panics on a never-evaluated node.
    /// Entry points must run `computed_ensure_fresh` first.
    fn value_any(&self) -> &dyn Any;
}

/// Computed node without equality check (always dirty after update)
pub struct ComputedNodeInner<T> {
    value: Option<T>,
    getter: Box<dyn Fn(Option<T>) -> T + 'static>,
}

impl<T: 'static> ComputedNodeInner<T> {
    pub fn new(getter: Box<dyn Fn(Option<T>) -> T + 'static>) -> Self {
        Self {
            value: None,
            getter,
        }
    }
}

impl<T: 'static> ComputedOps for ComputedNodeInner<T> {
    #[inline]
    fn update(&mut self) -> bool {
        self.value = Some((self.getter)(self.value.take()));
        true
    }

    #[inline]
    fn value_any(&self) -> &dyn Any {
        self.value.as_ref().unwrap()
    }
}

/// Memo node with equality check (only dirty if value changed)
pub struct MemoNodeInner<T: PartialEq> {
    prev: Option<T>,
    curr: Option<T>,
    getter: Box<dyn Fn() -> T + 'static>,
}

impl<T: PartialEq + 'static> MemoNodeInner<T> {
    pub fn new(getter: Box<dyn Fn() -> T + 'static>) -> Self {
        Self {
            prev: None,
            curr: None,
            getter,
        }
    }

    pub fn value(&self) -> &T {
        self.curr.as_ref().or(self.prev.as_ref()).unwrap()
    }
}

impl<T: PartialEq + 'static> ComputedOps for MemoNodeInner<T> {
    #[inline]
    fn update(&mut self) -> bool {
        let new_value = (self.getter)();
        match (&self.prev, &self.curr) {
            (None, None) | (None, Some(_)) => {
                self.prev = self.curr.take();
                self.curr = Some(new_value);
            }
            (Some(_), None) => {
                self.curr = Some(new_value);
            }
            (Some(_), Some(_)) => {
                std::mem::swap(&mut self.prev, &mut self.curr);
                self.curr = Some(new_value);
            }
        }
        match (&self.prev, &self.curr) {
            (Some(prev_val), Some(curr_val)) => prev_val != curr_val,
            _ => false,
        }
    }

    #[inline]
    fn value_any(&self) -> &dyn Any {
        self.value()
    }
}

/// Borrow state for runtime borrow checking (like RefCell)
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BorrowState {
    Unused,         // No active borrows
    Reading(usize), // Number of active read guards
    Writing,        // Active write guard (exclusive)
}

pub struct SignalNode {
    pub value: Box<dyn Any>,
    pub borrow_state: Cell<BorrowState>,
}

impl SignalNode {
    /// Check if a read borrow is allowed, panic if not
    #[inline]
    pub fn borrow_read_check(&self) {
        match self.borrow_state.get() {
            BorrowState::Unused => {
                self.borrow_state.set(BorrowState::Reading(1));
            }
            BorrowState::Reading(count) => {
                self.borrow_state.set(BorrowState::Reading(count + 1));
            }
            BorrowState::Writing => {
                panic!("Cannot borrow signal as readable while already borrowed as writable");
            }
        }
    }

    /// Check if a write borrow is allowed, panic if not
    #[inline]
    pub fn borrow_write_check(&self) {
        match self.borrow_state.get() {
            BorrowState::Unused => {
                self.borrow_state.set(BorrowState::Writing);
            }
            BorrowState::Reading(_) => {
                panic!("Cannot borrow signal as writable while already borrowed as readable");
            }
            BorrowState::Writing => {
                panic!("Cannot have multiple write guards to the same signal");
            }
        }
    }

    /// Release a read borrow
    #[inline]
    pub fn release_read(&self) {
        match self.borrow_state.get() {
            BorrowState::Reading(count) if count > 1 => {
                self.borrow_state.set(BorrowState::Reading(count - 1));
            }
            BorrowState::Reading(1) => {
                self.borrow_state.set(BorrowState::Unused);
            }
            _ => panic!("Invalid borrow state during read release"),
        }
    }

    /// Release a write borrow
    #[inline]
    pub fn release_write(&self) {
        match self.borrow_state.get() {
            BorrowState::Writing => {
                self.borrow_state.set(BorrowState::Unused);
            }
            _ => panic!("Invalid borrow state during write release"),
        }
    }
}

pub struct EffectNode {
    pub effect: Box<RefCell<dyn FnMut()>>,
}

pub enum NodeInner {
    Effect(EffectNode),
    Computed(Box<RefCell<dyn ComputedOps>>),
    Signal(SignalNode),
    None,
}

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

/// Field order is load-bearing — but in the OPPOSITE direction of the
/// obvious guess: `flags` deliberately sits at the END of the struct.
/// Nodes are slot-adjacent in the slotmap (slot stride 120 bytes), so
/// end-of-node flags of consecutive nodes land 8 bytes apart and share
/// cache lines: the propagate/check_dirty walks mark flags across chain
/// neighbors, and that accidental density (~8 flags per line) measured
/// FASTER than packing flags with the link heads at the struct front
/// (~1 flag per line). `#[repr(C)]` locks this layout so rustc's
/// unspecified repr(Rust) field reordering cannot silently change it.
#[derive(Debug, Serialize)]
#[repr(C)]
pub struct ReactiveNode {
    pub inner: NodeInner,
    pub deps: Option<LinkKey>,
    pub deps_tail: Option<LinkKey>,
    pub subs: Option<LinkKey>,
    pub subs_tail: Option<LinkKey>,
    pub parent: Option<NodeKey>,
    pub child: Option<NodeKey>,
    pub next: Option<NodeKey>,
    pub prev: Option<NodeKey>,
    pub flags: ReactiveFlags,
    #[serde(serialize_with = "serialize_location")]
    pub caller: Location,
}

impl ReactiveNode {
    /// Create a new reactive node with the given inner type, flags, and parent.
    pub(crate) fn new(
        inner: NodeInner,
        flags: ReactiveFlags,
        parent: Option<NodeKey>,
        caller: Location,
    ) -> Self {
        Self {
            inner,
            deps: None,
            deps_tail: None,
            subs: None,
            subs_tail: None,
            flags,
            parent,
            child: None,
            next: None,
            prev: None,
            caller,
        }
    }

    /// Swap the effect closure out, leaving `NodeInner::None` in its place.
    /// The caller must restore it or let it drop (if the node dies during
    /// the callback, the Box owns and frees the closure). Returns `None`
    /// when the closure is already swapped out (re-entrant run) or the node
    /// is not an effect — callers treat it as "skip; the in-flight run
    /// settles the state".
    pub(crate) fn take_effect(&mut self) -> Option<Box<RefCell<dyn FnMut()>>> {
        match std::mem::replace(&mut self.inner, NodeInner::None) {
            NodeInner::Effect(EffectNode { effect }) => Some(effect),
            NodeInner::None => None,
            other => {
                self.inner = other;
                None
            }
        }
    }

    /// Swap the computed getter storage out, leaving `NodeInner::None`.
    /// Same contract as `take_effect`.
    pub(crate) fn take_computed(&mut self) -> Option<Box<RefCell<dyn ComputedOps>>> {
        match std::mem::replace(&mut self.inner, NodeInner::None) {
            NodeInner::Computed(inner) => Some(inner),
            other => {
                self.inner = other;
                None
            }
        }
    }
}

/// Field order is load-bearing in a non-obvious way: `next_dep` (the
/// pointer check_dirty's walk chases) deliberately sits at the END of the
/// struct. Links are slot-adjacent in the slotmap (slot stride 64 bytes),
/// so consecutive links' next_dep fields land 8 bytes apart and share
/// cache lines; walking a chain's dep list then touches ~8 links per line.
/// Reordering "hot fields first" (dep/sub/next_* at offset 0) measurably
/// regressed the propagation benchmark by ~2%. `#[repr(C)]` locks this
/// layout against rustc's unspecified repr(Rust) field reordering.
#[derive(Debug, Clone, Serialize)]
#[repr(C)]
pub struct Link {
    pub version: usize,
    pub dep: NodeKey,
    pub sub: NodeKey,
    pub prev_sub: Option<LinkKey>,
    pub next_sub: Option<LinkKey>,
    pub prev_dep: Option<LinkKey>,
    pub next_dep: Option<LinkKey>,
}

pub use crate::flags::ReactiveFlags;

pub use crate::types::refcell::RefCell;

pub use crate::types::refcell::{Location, caller, serialize_location};
pub use crate::types::slotmap::UnsafeSlotMap;

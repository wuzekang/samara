use crate::future::CancelState;
use crate::types::{
    ComputedOps, LinkArena, LinkKey, NodeIdx, NodeInner, NodeKey, NodeStore, ReactiveFlags,
    RefCell, SignalArena, SignalNode, caller,
};
use std::{any::Any, any::TypeId, cell::Cell, collections::HashMap, rc::Rc};

mod batching;
mod computed;
mod context;
mod effect;
mod lifecycle;
mod links;
mod propagation;
mod signal;

/// Values removed from the reactive graph during disposal that may contain user
/// `Drop` implementations and must therefore be dropped *after* releasing the
/// `ReactiveSystem` borrow.
#[derive(Default)]
pub struct DropBag {
    pub inners: Vec<NodeInner>,
    pub signals: Vec<SignalNode>,
    pub contexts: Vec<HashMap<TypeId, Rc<dyn Any>>>,
    pub cleanups: Vec<Vec<Box<dyn FnOnce()>>>,
}

#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ReactiveSystem {
    pub cycle: u32,
    pub run_depth: usize,
    pub batch_depth: usize,
    pub notify_index: usize,
    pub queued_length: usize,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub queued: Vec<NodeKey>,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub stack: Vec<LinkKey>,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub check_stack: Vec<LinkKey>,
    pub root: NodeIdx,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub active_sub: Cell<Option<NodeIdx>>,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub current_scope: Cell<NodeIdx>,
    pub nodes: NodeStore,
    pub links: LinkArena,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub signals: SignalArena,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub cleanups: HashMap<NodeIdx, Vec<Box<dyn FnOnce()>>>,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub contexts: HashMap<NodeIdx, HashMap<TypeId, Rc<dyn Any>>>,
    /// `Computed` boxes whose owning scope was disposed while a `ComputedRef`
    /// or `computed_get` clone was active; dropped when `read_borrows` hits 0.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub deferred_computed_drops: HashMap<NodeKey, (u16, Box<dyn ComputedOps>)>,
    /// Removable cancellation hooks for `ScopedFuture`s so short-lived futures
    /// in long-lived scopes never leak entries on completion/drop.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub next_cancel_id: u64,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub scoped_cancels: HashMap<NodeIdx, HashMap<u64, Rc<CancelState>>>,
}

impl ReactiveSystem {
    pub fn new() -> Self {
        let mut nodes = NodeStore::default();
        let links = LinkArena::default();

        // Create root scope node (no parent, so parent = None)
        let (root, _root_key) =
            nodes.insert(NodeInner::None, ReactiveFlags::NONE, None, caller());

        Self {
            cycle: 0,
            run_depth: 0,
            batch_depth: 0,
            notify_index: 0,
            queued_length: 0,
            queued: Vec::new(),
            stack: Vec::new(),
            check_stack: Vec::new(),
            root,
            active_sub: Cell::new(None),
            current_scope: Cell::new(root),
            nodes,
            links,
            signals: SignalArena::default(),
            cleanups: HashMap::new(),
            contexts: HashMap::new(),
            deferred_computed_drops: HashMap::new(),
            next_cancel_id: 1,
            scoped_cancels: HashMap::new(),
        }
    }
}

/// Borrow-checked handle to the thread-local reactive system.
///
/// One `RefCell<_>` per thread (see `runtime::REACTIVE_SYSTEM`).
/// All borrows are statement- or phase-scoped; user callbacks (effect
/// bodies, getters, update fns) must only run while NO borrow is held,
/// so user code re-enters the system sequentially instead of aliasing it.
pub type ReactiveSystemRef<T> = RefCell<T>;

use crate::types::{
    LinkArena, LinkKey, NodeIdx, NodeInner, NodeKey, NodeStore, ReactiveFlags, RefCell,
    SignalArena, caller,
};
use std::{cell::Cell, collections::HashMap, rc::Rc};

mod batching;
mod computed;
mod context;
mod effect;
mod lifecycle;
mod links;
mod propagation;
mod signal;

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
    pub contexts: HashMap<NodeIdx, HashMap<std::any::TypeId, Rc<dyn std::any::Any>>>,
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
            root,
            active_sub: Cell::new(None),
            current_scope: Cell::new(root),
            nodes,
            links,
            signals: SignalArena::default(),
            cleanups: HashMap::new(),
            contexts: HashMap::new(),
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

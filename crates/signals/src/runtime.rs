use crate::future::CancelState;
use crate::system::ReactiveSystemRef;
use crate::types::{Location, RefCell, SignalIdx};
use crate::{NodeKey, system::ReactiveSystem};
use std::rc::Rc;

thread_local! {
    pub static REACTIVE_SYSTEM: ReactiveRuntime = ReactiveRuntime::new();
}

pub struct ReactiveRuntime {
    pub inner: ReactiveSystemRef<ReactiveSystem>,
}

impl ReactiveRuntime {
    pub fn new() -> Self {
        Self {
            inner: RefCell::new(ReactiveSystem::new()),
        }
    }

    // Context methods
    #[inline]
    pub fn provide_context<T: 'static>(&self, value: T) {
        let old = self.inner.borrow_mut().provide_context(value);
        // Drop any displaced context value OUTSIDE the system borrow.
        drop(old);
    }

    #[inline]
    pub fn use_context<T: 'static + Clone>(&self) -> Option<T> {
        // Clone only the `Rc` pointer under borrow, then invoke `T::clone()`
        // outside the system borrow so re-entrant `Clone` cannot alias.
        let rc = self.inner.borrow().get_context_rc::<T>()?;
        rc.downcast_ref::<T>().cloned()
    }

    #[inline]
    pub fn has_context<T: 'static>(&self) -> bool {
        self.inner.borrow().has_context::<T>()
    }

    #[inline]
    pub fn has_local_context<T: 'static>(&self) -> bool {
        self.inner.borrow().has_local_context::<T>()
    }

    #[inline]
    pub fn new_effect<F: FnMut() + 'static>(&self, effect: F, caller: Location) -> NodeKey {
        ReactiveSystem::new_effect(&self.inner, effect, caller)
    }

    pub fn new_effect_cascade<F: FnMut() + 'static>(&self, effect: F, caller: Location) -> NodeKey {
        ReactiveSystem::new_effect_cascade(&self.inner, effect, caller)
    }

    #[inline]
    pub fn new_scope<F: FnOnce() + 'static>(&self, f: F, caller: Location) -> NodeKey {
        ReactiveSystem::new_scope(&self.inner, f, caller)
    }

    #[inline]
    pub fn new_child_scope(&self, parent: NodeKey, caller: Location) -> NodeKey {
        self.inner.borrow_mut().new_child_scope(parent, caller)
    }

    #[inline]
    pub fn trigger<F: Fn() + 'static>(&self, f: F, caller: Location) {
        ReactiveSystem::trigger(&self.inner, f, caller);
    }

    #[inline]
    pub fn set_active_sub(&self, sub: Option<NodeKey>) -> Option<NodeKey> {
        let sys = self.inner.borrow();
        let next = sub.and_then(|k| sys.nodes.resolve(k));
        let prev = sys.set_active_sub(next);
        prev.filter(|&idx| sys.nodes.is_alive(idx))
            .map(|idx| sys.nodes.key_of(idx))
    }

    /// Whether the given node key still refers to a live node.
    #[inline]
    pub fn node_exists(&self, node: NodeKey) -> bool {
        self.inner.borrow().nodes.contains_key(node)
    }

    #[inline]
    pub fn restore_active_sub(&self, sub: Option<NodeKey>) {
        let sys = self.inner.borrow();
        let next = sub.and_then(|k| sys.nodes.resolve(k));
        sys.active_sub.set(next);
    }

    #[inline]
    pub fn dispose_scope(&self, node: NodeKey) {
        ReactiveSystem::dispose_scope(&self.inner, node);
    }

    #[inline]
    pub fn cleanup(&self) {
        ReactiveSystem::cleanup(&self.inner);
    }

    #[inline]
    pub fn computed_memo<F, T>(&self, getter: F, caller: Location) -> NodeKey
    where
        F: Fn() -> T + 'static,
        T: PartialEq + 'static,
    {
        self.inner.borrow_mut().computed_memo(getter, caller)
    }

    #[inline]
    pub fn computed_new<F, T>(&self, getter: F, caller: Location) -> NodeKey
    where
        F: Fn(Option<T>) -> T + 'static,
        T: 'static,
    {
        self.inner.borrow_mut().computed_new(getter, caller)
    }

    pub fn computed_track(&self, node: NodeKey) {
        ReactiveSystem::computed_track(&self.inner, node);
    }

    /// Ensure the computed is evaluated and fresh without tracking it.
    #[inline]
    pub fn computed_peek(&self, node: NodeKey) {
        ReactiveSystem::computed_ensure_fresh(&self.inner, node);
    }

    #[inline]
    pub fn computed_get<T>(&self, node: NodeKey) -> T
    where
        T: Clone + 'static,
    {
        ReactiveSystem::computed_get(&self.inner, node)
    }

    #[inline]
    pub fn computed_get_untracked<T>(&self, node: NodeKey) -> T
    where
        T: Clone + 'static,
    {
        ReactiveSystem::computed_get_untracked(&self.inner, node)
    }

    #[inline]
    pub fn computed_with<T: 'static, O>(
        &self,
        node: NodeKey,
        tracked: bool,
        f: impl FnOnce(&T) -> O,
    ) -> O {
        ReactiveSystem::computed_with(&self.inner, node, tracked, f)
    }

    #[inline]
    pub fn computed_acquire_read(&self, node: NodeKey) {
        self.inner.borrow_mut().computed_acquire_read(node);
    }

    #[inline]
    pub fn computed_release_read(&self, node: NodeKey) {
        let deferred = self.inner.borrow_mut().computed_release_read(node);
        drop(deferred);
    }

    #[inline]
    pub fn computed_value_ptr<T: 'static>(&self, node: NodeKey) -> *const T {
        self.inner.borrow().computed_value_ptr::<T>(node)
    }

    #[inline]
    pub fn signal_new<T: 'static>(&self, initial: T, caller: Location) -> NodeKey {
        self.inner.borrow_mut().signal_new(initial, caller)
    }

    /// Shared, downcast-checked pointer to a signal's value by `SignalIdx`.
    #[inline]
    pub fn signal_value_ref_idx<T: 'static>(&self, sig_idx: SignalIdx) -> *const T {
        self.inner.borrow().signals.value_ref_ptr::<T>(sig_idx)
    }

    /// Unique, downcast-checked pointer to a signal's value by `SignalIdx`.
    #[inline]
    pub fn signal_value_mut_idx<T: 'static>(&self, sig_idx: SignalIdx) -> *mut T {
        self.inner.borrow().signals.value_mut_ptr::<T>(sig_idx)
    }

    #[inline]
    pub fn signal_track(&self, node: NodeKey) {
        self.inner.borrow_mut().signal_track(node);
    }

    #[inline]
    pub fn signal_get<T: 'static + Clone>(&self, node: NodeKey) -> T {
        ReactiveSystem::signal_get(&self.inner, node)
    }

    #[inline]
    pub fn signal_get_tracked<T: 'static + Clone>(&self, node: NodeKey) -> T {
        ReactiveSystem::signal_get_tracked(&self.inner, node)
    }

    #[inline]
    pub fn signal_notify(&self, node: NodeKey) {
        ReactiveSystem::signal_notify(&self.inner, node);
    }

    #[inline]
    pub fn signal_set_silent<T: 'static>(&self, node: NodeKey, value: T) {
        ReactiveSystem::signal_set_silent(&self.inner, node, value);
    }

    /// Location where the given node was created.
    pub fn node_caller(&self, node: NodeKey) -> crate::types::Location {
        let sys = self.inner.borrow();
        let idx = sys
            .nodes
            .resolve(node)
            .expect("Node accessed after cleanup");
        sys.nodes.cold(idx).caller
    }

    #[inline]
    pub fn signal_set<T: 'static>(&self, node: NodeKey, value: T) {
        ReactiveSystem::signal_set(&self.inner, node, value);
    }

    #[inline]
    pub fn signal_add_assign_i32(&self, node: NodeKey, rhs: i32) {
        ReactiveSystem::signal_add_assign_i32(&self.inner, node, rhs);
    }

    /// Run `f` on a shared reference to the value, optionally tracking it as a
    /// dependency.
    #[inline]
    pub fn signal_with<T: 'static, O>(
        &self,
        node: NodeKey,
        tracked: bool,
        f: impl FnOnce(&T) -> O,
    ) -> O {
        ReactiveSystem::signal_with(&self.inner, node, tracked, f)
    }

    #[inline]
    pub fn signal_update<T: 'static>(&self, node: NodeKey, f: impl FnOnce(&mut T) -> ()) {
        ReactiveSystem::signal_update(&self.inner, node, f);
    }

    #[inline]
    pub fn signal_borrow_read_check(&self, node: NodeKey) -> SignalIdx {
        self.inner.borrow_mut().signal_borrow_read_check(node)
    }

    #[inline]
    pub fn signal_borrow_write_check(&self, node: NodeKey) -> SignalIdx {
        self.inner.borrow_mut().signal_borrow_write_check(node)
    }

    #[inline]
    pub fn signal_release_read_idx(&self, sig_idx: SignalIdx) {
        let deferred = self.inner.borrow_mut().release_signal_read_idx(sig_idx);
        drop(deferred);
    }

    #[inline]
    pub fn signal_release_write_idx(&self, sig_idx: SignalIdx) {
        let deferred = self.inner.borrow_mut().release_signal_write_idx(sig_idx);
        drop(deferred);
    }

    #[inline]
    pub fn start_batch(&self) {
        self.inner.borrow_mut().start_batch();
    }

    #[inline]
    pub fn end_batch(&self) {
        ReactiveSystem::end_batch(&self.inner);
    }

    #[inline]
    pub fn abort_batch(&self) {
        self.inner.borrow_mut().abort_batch();
    }

    #[inline]
    pub fn count(&self) -> (usize, usize) {
        self.inner.borrow().count()
    }

    #[inline]
    // Field accessors for internal use
    pub fn current_scope(&self) -> NodeKey {
        let sys = self.inner.borrow();
        sys.nodes.key_of(sys.current_scope.get())
    }

    #[inline]
    pub fn active_sub(&self) -> Option<NodeKey> {
        let sys = self.inner.borrow();
        sys.active_sub
            .get()
            .filter(|&idx| sys.nodes.is_alive(idx))
            .map(|idx| sys.nodes.key_of(idx))
    }

    #[inline]
    pub fn set_current_scope(&self, scope: NodeKey) {
        let sys = self.inner.borrow();
        let idx = sys.nodes.resolve(scope).unwrap_or(sys.root);
        sys.current_scope.set(idx);
    }

    #[inline]
    /// The root scope node every other node descends from.
    pub fn root(&self) -> NodeKey {
        let sys = self.inner.borrow();
        sys.nodes.key_of(sys.root)
    }

    #[inline]
    pub fn on_cleanup<F: FnOnce() + 'static>(&self, f: F) {
        let mut sys = self.inner.borrow_mut();
        let current = sys.current_scope.get();
        sys.cleanups.entry(current).or_default().push(Box::new(f));
    }

    #[inline]
    pub(crate) fn register_scoped_cancel(&self, scope: NodeKey, state: Rc<CancelState>) -> u64 {
        let mut sys = self.inner.borrow_mut();
        let Some(idx) = sys.nodes.resolve(scope) else {
            state.cancel();
            return 0;
        };
        let id = sys.next_cancel_id;
        sys.next_cancel_id = sys.next_cancel_id.wrapping_add(1).max(1);
        sys.scoped_cancels.entry(idx).or_default().insert(id, state);
        id
    }

    #[inline]
    pub(crate) fn unregister_scoped_cancel(&self, scope: NodeKey, id: u64) {
        if id == 0 {
            return;
        }
        let mut sys = self.inner.borrow_mut();
        if let Some(idx) = sys.nodes.resolve(scope) {
            if let Some(map) = sys.scoped_cancels.get_mut(&idx) {
                map.remove(&id);
                if map.is_empty() {
                    sys.scoped_cancels.remove(&idx);
                }
            }
        }
    }
}

// Implement Serialize for ReactiveRuntime by serializing the inner ReactiveSystem
#[cfg(feature = "serde")]
impl serde::Serialize for ReactiveRuntime {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        self.inner.borrow().serialize(serializer)
    }
}

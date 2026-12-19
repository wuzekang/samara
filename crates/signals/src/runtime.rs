use crate::system::ReactiveSystemRef;
use crate::types::{Location, RefCell};
use crate::{NodeKey, system::ReactiveSystem};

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
        self.inner.borrow_mut().provide_context(value);
    }

    #[inline]
    pub fn use_context<T: 'static + Clone>(&self) -> Option<T> {
        self.inner.borrow().use_context()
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
    pub fn restore_acative_sub(&self, sub: Option<NodeKey>) {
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
    pub fn signal_new<T: 'static>(&self, initial: T, caller: Location) -> NodeKey {
        self.inner.borrow_mut().signal_new(initial, caller)
    }

    /// Shared, downcast-checked pointer to a signal's value (read guards).
    ///
    /// Contract: the pointer is only valid while the node is alive and its
    /// value is not swapped out (signal update/with); guard derefs re-fetch
    /// it on every access and must not hold it across scope disposal.
    #[inline]
    pub fn signal_value_ref<T: 'static>(&self, node: NodeKey) -> *const T {
        let sys = self.inner.borrow();
        sys.signal_ref(node)
            .value
            .downcast_ref::<T>()
            .map(|v| v as *const T)
            .expect("Signal type mismatch")
    }

    /// Unique, downcast-checked pointer to a signal's value (write guards).
    ///
    /// Same contract as `signal_value_ref`.
    #[inline]
    pub fn signal_value_mut<T: 'static>(&self, node: NodeKey) -> *mut T {
        let mut sys = self.inner.borrow_mut();
        sys.signal(node)
            .value
            .downcast_mut::<T>()
            .map(|v| v as *mut T)
            .expect("Signal type mismatch")
    }

    #[inline]
    pub fn signal_track(&self, node: NodeKey) {
        self.inner.borrow_mut().signal_track(node);
    }

    #[inline]
    pub fn signal_get<T: 'static + Clone>(&self, node: NodeKey) -> T {
        self.inner.borrow_mut().signal_get(node)
    }

    #[inline]
    pub fn signal_get_tracked<T: 'static + Clone>(&self, node: NodeKey) -> T {
        self.inner.borrow_mut().signal_get_tracked(node)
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
    ///
    /// The value is swapped out for a zero-cost empty placeholder so `f` runs
    /// with no system borrow held and may re-enter the reactive system freely.
    /// A drop guard restores the value and releases the borrow even if `f` panics.
    #[inline]
    pub fn signal_with<T: 'static, O>(
        &self,
        node: NodeKey,
        tracked: bool,
        f: impl FnOnce(&T) -> O,
    ) -> O {
        let taken = {
            let mut sys = self.inner.borrow_mut();
            let signal = sys.signal(node);
            signal.borrow_read_check();
            let val = std::mem::replace(&mut signal.value, crate::types::SignalStorage::empty());
            if tracked {
                sys.signal_track(node);
            }
            val
        };

        struct RestoreGuard<'a> {
            runtime: &'a ReactiveRuntime,
            node: NodeKey,
            taken: Option<crate::types::SignalStorage>,
        }
        impl Drop for RestoreGuard<'_> {
            fn drop(&mut self) {
                if let Some(taken) = self.taken.take() {
                    let mut sys = self.runtime.inner.borrow_mut();
                    if sys.nodes.contains_key(self.node) {
                        let signal = sys.signal(self.node);
                        signal.value = taken;
                        signal.release_read();
                    }
                    // else: scope disposed inside f; `taken` frees the value on drop.
                }
            }
        }

        let guard = RestoreGuard {
            runtime: self,
            node,
            taken: Some(taken),
        };
        let value_ref = guard
            .taken
            .as_ref()
            .unwrap()
            .downcast_ref::<T>()
            .expect("Signal type mismatch");
        f(value_ref)
    }

    #[inline]
    pub fn signal_update<T: 'static>(&self, node: NodeKey, f: impl FnOnce(&mut T) -> ()) {
        ReactiveSystem::signal_update(&self.inner, node, f);
    }

    #[inline]
    pub fn signal_borrow_read_check(&self, node: NodeKey) {
        self.inner.borrow_mut().signal_borrow_read_check(node);
    }

    #[inline]
    pub fn signal_borrow_write_check(&self, node: NodeKey) {
        self.inner.borrow_mut().signal_borrow_write_check(node);
    }

    #[inline]
    pub fn signal_release_read(&self, node: NodeKey) {
        self.inner.borrow_mut().signal_release_read(node);
    }

    #[inline]
    pub fn signal_release_write(&self, node: NodeKey) {
        self.inner.borrow_mut().signal_release_write(node);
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

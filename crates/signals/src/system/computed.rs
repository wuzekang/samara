use crate::system::ReactiveSystemRef;
use crate::types::Location;
use crate::types::{
    ComputedNodeInner, ComputedOps, MemoNodeInner, NodeIdx, NodeInner, NodeKey, ReactiveFlags,
};

impl super::ReactiveSystem {
    /// Create a new memo node (with equality check)
    pub fn computed_memo<F, T>(&mut self, getter: F, caller: Location) -> NodeKey
    where
        F: Fn() -> T + 'static,
        T: PartialEq + 'static,
    {
        let inner: Box<dyn ComputedOps> = Box::new(MemoNodeInner::new(getter));
        let parent = self.current_scope.get();
        let (idx, key) = self.nodes.insert(
            NodeInner::Computed(inner),
            ReactiveFlags::NONE,
            Some(parent),
            caller,
        );
        self.link_child(idx);
        key
    }

    /// Create a new computed node (without equality check)
    pub fn computed_new<F, T>(&mut self, getter: F, caller: Location) -> NodeKey
    where
        F: Fn(Option<T>) -> T + 'static,
        T: 'static,
    {
        let inner: Box<dyn ComputedOps> = Box::new(ComputedNodeInner::new(getter));
        let parent = self.current_scope.get();
        let (idx, key) = self.nodes.insert(
            NodeInner::Computed(inner),
            ReactiveFlags::NONE,
            Some(parent),
            caller,
        );
        self.link_child(idx);
        key
    }

    /// Link the active subscriber to `node` (the tracking tail shared by
    /// computed_track and computed_get).
    #[inline]
    pub fn link_active_sub(&mut self, node: NodeIdx) {
        if let Some(sub) = self.active_sub.get() {
            let cycle = self.cycle;
            self.link(node, sub, cycle);
        }
    }

    /// Track a computed access for reactive dependencies
    pub fn computed_track(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        Self::computed_ensure_fresh(this, node);

        let mut sys = this.borrow_mut();
        // ensure_fresh may run getters (user code) that dispose this node;
        // linking a removed slot would be an unchecked write.
        let idx = sys
            .nodes
            .resolve(node)
            .expect("Computed accessed after cleanup");
        sys.link_active_sub(idx);
    }

    /// Recompute the computed if dirty, pending, or never evaluated, without
    /// subscribing the active subscriber.
    ///
    /// Invariant: must run before reading the value via `value_ptr()`, which
    /// panics on a never-evaluated node.
    pub fn computed_ensure_fresh(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        let (idx, flags, deps, subs) = {
            let sys = this.borrow();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            let hot = *sys.nodes.hot(idx);
            (idx, hot.flags, hot.deps, hot.subs)
        };

        // Check if dirty or pending
        if flags.contains(ReactiveFlags::DIRTY)
            || (flags.contains(ReactiveFlags::PENDING)
                && (Self::check_dirty(this, deps.unwrap(), idx)
                    || {
                        this.borrow_mut()
                            .nodes
                            .hot_mut(idx)
                            .flags
                            .remove(ReactiveFlags::PENDING);
                        false
                    }))
        {
            if Self::update_computed(this, idx) {
                if let Some(subs) = subs {
                    this.borrow_mut().shallow_propagate(subs);
                }
            }
        } else if flags.is_empty() {
            Self::update_computed_inner(this, idx);
        }
    }

    /// Get a computed value (cloned, with tracking)
    #[inline]
    pub fn computed_get<T>(this: &ReactiveSystemRef<Self>, node: NodeKey) -> T
    where
        T: Clone + 'static,
    {
        // Fast path: when the computed is already clean (neither dirty, pending,
        // nor uninitialized), validate, read, and link in a single lookup + borrow.
        {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            let flags = sys.nodes.hot(idx).flags;
            if !flags.intersects(ReactiveFlags::DIRTY | ReactiveFlags::PENDING) && !flags.is_empty()
            {
                let value = match sys.nodes.inner(idx) {
                    NodeInner::Computed(inner) => {
                        let (ptr, ty) = inner.value_ptr();
                        assert_eq!(ty, std::any::TypeId::of::<T>(), "Computed type mismatch");
                        unsafe { (*(ptr as *const T)).clone() }
                    }
                    _ => panic!("Node is not a Computed"),
                };
                sys.link_active_sub(idx);
                return value;
            }
        }

        Self::computed_ensure_fresh(this, node);

        // Value read + subscriber link under ONE system borrow. The link runs
        // after the read: no user code sits between, and the liveness expect
        // gates it — linking a node whose scope was disposed inside
        // ensure_fresh's getters would write into a removed slot.
        let mut sys = this.borrow_mut();
        let idx = sys
            .nodes
            .resolve(node)
            .expect("Computed accessed after cleanup");
        let value = match sys.nodes.inner(idx) {
            NodeInner::Computed(inner) => {
                let (ptr, ty) = inner.value_ptr();
                assert_eq!(ty, std::any::TypeId::of::<T>(), "Computed type mismatch");
                unsafe { (*(ptr as *const T)).clone() }
            }
            _ => panic!("Node is not a Computed"),
        };
        sys.link_active_sub(idx);
        value
    }

    /// Get a computed value (cloned, without tracking)
    #[inline]
    pub fn computed_get_untracked<T>(this: &ReactiveSystemRef<Self>, node: NodeKey) -> T
    where
        T: Clone + 'static,
    {
        {
            let sys = this.borrow();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            let flags = sys.nodes.hot(idx).flags;
            if !flags.intersects(ReactiveFlags::DIRTY | ReactiveFlags::PENDING) && !flags.is_empty()
            {
                return match sys.nodes.inner(idx) {
                    NodeInner::Computed(inner) => {
                        let (ptr, ty) = inner.value_ptr();
                        assert_eq!(ty, std::any::TypeId::of::<T>(), "Computed type mismatch");
                        unsafe { (*(ptr as *const T)).clone() }
                    }
                    _ => panic!("Node is not a Computed"),
                };
            }
        }

        Self::computed_ensure_fresh(this, node);

        let sys = this.borrow();
        let idx = sys
            .nodes
            .resolve(node)
            .expect("Computed accessed after cleanup");
        match sys.nodes.inner(idx) {
            NodeInner::Computed(inner) => {
                let (ptr, ty) = inner.value_ptr();
                assert_eq!(ty, std::any::TypeId::of::<T>(), "Computed type mismatch");
                unsafe { (*(ptr as *const T)).clone() }
            }
            _ => panic!("Node is not a Computed"),
        }
    }

    /// Run `f` on a shared reference to the computed's cached value, swapping
    /// out its inner box so `f` runs with no system borrow held (re-entrant and
    /// panic-safe).
    #[inline]
    pub fn computed_with<T: 'static, O>(
        this: &ReactiveSystemRef<Self>,
        node: NodeKey,
        tracked: bool,
        f: impl FnOnce(&T) -> O,
    ) -> O {
        Self::computed_ensure_fresh(this, node);

        let taken = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            if tracked {
                sys.link_active_sub(idx);
            }
            sys.nodes
                .take_computed(idx)
                .expect("Node is not a Computed")
        };

        struct RestoreGuard<'a> {
            this: &'a ReactiveSystemRef<super::ReactiveSystem>,
            node: NodeKey,
            taken: Option<Box<dyn ComputedOps>>,
        }
        impl Drop for RestoreGuard<'_> {
            fn drop(&mut self) {
                if let Some(taken) = self.taken.take() {
                    let mut sys = self.this.borrow_mut();
                    if let Some(idx) = sys.nodes.resolve(self.node) {
                        *sys.nodes.inner_mut(idx) = NodeInner::Computed(taken);
                    }
                    // else: disposed inside f; `taken` frees on drop.
                }
            }
        }

        let guard = RestoreGuard {
            this,
            node,
            taken: Some(taken),
        };
        let (ptr, ty) = guard.taken.as_ref().unwrap().value_ptr();
        assert_eq!(ty, std::any::TypeId::of::<T>(), "Computed type mismatch");
        f(unsafe { &*(ptr as *const T) })
    }
}

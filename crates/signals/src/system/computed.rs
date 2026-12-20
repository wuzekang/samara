use crate::system::ReactiveSystemRef;
use crate::types::Location;
use crate::types::{
    ComputedNodeInner, ComputedOps, MemoNodeInner, NodeIdx, NodeInner, NodeKey, ReactiveFlags,
};

/// RAII pin that releases a shared `Computed` read borrow on drop (including
/// unwind), falling back to a cold drop path only if disposed while borrowed.
struct ComputedReadPin<'a> {
    this: &'a ReactiveSystemRef<super::ReactiveSystem>,
    node: NodeKey,
}

impl Drop for ComputedReadPin<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if self.this.borrow_mut().computed_release_read_fast(self.node) {
            super::ReactiveSystem::drop_deferred_computed(self.this, self.node);
        }
    }
}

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
        let (idx, flags, deps) = {
            let sys = this.borrow();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            let hot = *sys.nodes.hot(idx);
            (idx, hot.flags, hot.deps)
        };

        // Check if dirty or pending
        if flags.contains(ReactiveFlags::DIRTY)
            || (flags.contains(ReactiveFlags::PENDING)
                && (deps.is_some_and(|d| Self::check_dirty(this, d, idx))
                    || {
                        let mut sys = this.borrow_mut();
                        if let Some(idx) = sys.nodes.resolve(node) {
                            sys.nodes
                                .hot_mut(idx)
                                .flags
                                .remove(ReactiveFlags::PENDING);
                        }
                        false
                    }))
        {
            let Some(idx) = this.borrow().nodes.resolve(node) else {
                return;
            };
            if Self::update_computed(this, idx) {
                let mut sys = this.borrow_mut();
                if let Some(idx) = sys.nodes.resolve(node) {
                    if let Some(subs) = sys.nodes.hot(idx).subs {
                        sys.shallow_propagate(subs);
                    }
                }
            }
        } else if flags.is_empty() {
            Self::update_computed_inner(this, idx);
        }
    }

    /// Acquire a read borrow on a live computed node.
    #[inline]
    pub fn computed_acquire_read(&mut self, node: NodeKey) {
        let idx = self
            .nodes
            .resolve(node)
            .expect("Computed accessed after cleanup");
        if !matches!(self.nodes.inner(idx), NodeInner::Computed(_)) {
            panic!("Node is not a Computed");
        }
        let hot = self.nodes.hot_mut(idx);
        hot.read_borrows = hot
            .read_borrows
            .checked_add(1)
            .expect("Computed read borrow count overflow");
    }

    /// Fast path for releasing a computed read borrow: decrements `read_borrows`
    /// in place when the node is still alive (99.99% of calls), returning `true`
    /// only when the node was disposed while borrowed so the cold path can free
    /// any deferred `Box<dyn ComputedOps>`.
    #[inline(always)]
    pub fn computed_release_read_fast(&mut self, node: NodeKey) -> bool {
        if let Some(idx) = self.nodes.resolve(node) {
            let hot = self.nodes.hot_mut(idx);
            debug_assert!(hot.read_borrows > 0, "Computed read borrow underflow");
            hot.read_borrows -= 1;
            false
        } else {
            true
        }
    }

    #[cold]
    #[inline(never)]
    pub fn drop_deferred_computed(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        let deferred = {
            let mut sys = this.borrow_mut();
            if let Some((count, _)) = sys.deferred_computed_drops.get_mut(&node) {
                *count -= 1;
                if *count == 0 {
                    sys.deferred_computed_drops.remove(&node).map(|(_, b)| b)
                } else {
                    None
                }
            } else {
                None
            }
        };
        drop(deferred);
    }

    /// Release a read borrow on a computed node, returning any deferred
    /// `Box<dyn ComputedOps>` whose owning scope was disposed while borrowed.
    #[inline]
    pub fn computed_release_read(
        &mut self,
        node: NodeKey,
    ) -> Option<Box<dyn crate::types::ComputedOps>> {
        if !self.computed_release_read_fast(node) {
            return None;
        }
        if !self.deferred_computed_drops.is_empty() {
            if let Some((count, _)) = self.deferred_computed_drops.get_mut(&node) {
                *count -= 1;
                if *count == 0 {
                    return self.deferred_computed_drops.remove(&node).map(|(_, b)| b);
                }
            }
        }
        None
    }

    /// Resolve a live `Computed`'s cached value pointer.
    ///
    /// Note: any reference `&T` already obtained from `ComputedRef::deref`
    /// *before* scope disposal remains valid via `deferred_computed_drops`
    /// until the guard drops, while a *new* deref after disposal panics.
    #[inline]
    pub fn computed_value_ptr<T: 'static>(&self, node: NodeKey) -> *const T {
        let idx = self
            .nodes
            .resolve(node)
            .expect("Computed accessed after cleanup");
        let (ptr, ty) = match self.nodes.inner(idx) {
            NodeInner::Computed(inner) => inner.value_ptr(),
            _ => panic!("Node is not a Computed"),
        };
        assert_eq!(ty, std::any::TypeId::of::<T>(), "Computed type mismatch");
        ptr as *const T
    }

    /// Get a computed value (cloned, with tracking). Runs `T::clone()` outside
    /// any `ReactiveSystem` borrow while holding a `read_borrows` pin so
    /// re-entrant or panicking `Clone` impls cannot alias or UAF.
    #[inline]
    pub fn computed_get<T>(this: &ReactiveSystemRef<Self>, node: NodeKey) -> T
    where
        T: Clone + 'static,
    {
        // Fast path: when already clean, link first, then pin `read_borrows`
        // immediately around `(*ptr).clone()` so LLVM can fold away the pin
        // for trivial `Copy`/`Clone` types like `i32`.
        let fast_ptr = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            let flags = sys.nodes.hot(idx).flags;
            if !flags.intersects(ReactiveFlags::DIRTY | ReactiveFlags::PENDING) && !flags.is_empty()
            {
                sys.link_active_sub(idx);
                Some(sys.computed_pin_ptr::<T>(idx))
            } else {
                None
            }
        };
        if let Some(ptr) = fast_ptr {
            let _pin = ComputedReadPin { this, node };
            return unsafe { (*ptr).clone() };
        }

        Self::computed_ensure_fresh(this, node);

        let ptr = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            sys.link_active_sub(idx);
            sys.computed_pin_ptr::<T>(idx)
        };
        let _pin = ComputedReadPin { this, node };
        unsafe { (*ptr).clone() }
    }

    /// Get a computed value (cloned, without tracking). Runs `T::clone()`
    /// outside any `ReactiveSystem` borrow.
    #[inline]
    pub fn computed_get_untracked<T>(this: &ReactiveSystemRef<Self>, node: NodeKey) -> T
    where
        T: Clone + 'static,
    {
        let fast_ptr = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            let flags = sys.nodes.hot(idx).flags;
            if !flags.intersects(ReactiveFlags::DIRTY | ReactiveFlags::PENDING) && !flags.is_empty()
            {
                Some(sys.computed_pin_ptr::<T>(idx))
            } else {
                None
            }
        };
        if let Some(ptr) = fast_ptr {
            let _pin = ComputedReadPin { this, node };
            return unsafe { (*ptr).clone() };
        }

        Self::computed_ensure_fresh(this, node);

        let ptr = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            sys.computed_pin_ptr::<T>(idx)
        };
        let _pin = ComputedReadPin { this, node };
        unsafe { (*ptr).clone() }
    }

    /// Run `f` on a shared reference to the computed's cached value while
    /// pinning `read_borrows` (no swap needed, so nested `with` / `get` and
    /// `ComputedRef` coexist cleanly and scope disposal defers dropping `T`).
    #[inline]
    pub fn computed_with<T: 'static, O>(
        this: &ReactiveSystemRef<Self>,
        node: NodeKey,
        tracked: bool,
        f: impl FnOnce(&T) -> O,
    ) -> O {
        Self::computed_ensure_fresh(this, node);

        let ptr = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Computed accessed after cleanup");
            if tracked {
                sys.link_active_sub(idx);
            }
            sys.computed_pin_ptr::<T>(idx)
        };

        let _pin = ComputedReadPin { this, node };
        f(unsafe { &*ptr })
    }

    /// Type-check a live computed node, extract `*const T`, and increment `read_borrows`.
    #[inline(always)]
    fn computed_pin_ptr<T: 'static>(&mut self, idx: NodeIdx) -> *const T {
        let ptr = match self.nodes.inner(idx) {
            NodeInner::Computed(inner) => {
                let (ptr, ty) = inner.value_ptr();
                assert_eq!(ty, std::any::TypeId::of::<T>(), "Computed type mismatch");
                ptr as *const T
            }
            _ => panic!("Node is not a Computed"),
        };
        self.nodes.hot_mut(idx).read_borrows += 1;
        ptr
    }
}

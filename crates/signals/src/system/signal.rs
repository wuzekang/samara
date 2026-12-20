use crate::system::ReactiveSystemRef;
use crate::types::Location;
use crate::{
    flags::ReactiveFlags,
    types::{NodeIdx, NodeInner, NodeKey, SignalIdx, SignalNode, SignalStorage},
};

/// RAII pin that releases a shared signal read borrow on drop (including unwind),
/// deferring slot deallocation to a cold path if the signal was disposed while borrowed.
pub(crate) struct SignalReadPin<'a> {
    this: &'a ReactiveSystemRef<super::ReactiveSystem>,
    sig_idx: SignalIdx,
}

impl<'a> SignalReadPin<'a> {
    #[inline(always)]
    pub(crate) fn new(this: &'a ReactiveSystemRef<super::ReactiveSystem>, sig_idx: SignalIdx) -> Self {
        Self { this, sig_idx }
    }
}

impl Drop for SignalReadPin<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if self.this.borrow().signals.release_read_fast(self.sig_idx) {
            super::ReactiveSystem::drop_deferred_signal(self.this, self.sig_idx);
        }
    }
}

impl super::ReactiveSystem {
    /// Create a new signal node
    pub fn signal_new<T: 'static>(&mut self, initial: T, caller: Location) -> NodeKey {
        let parent = self.current_scope.get();
        let sig_idx = self.signals.insert(initial);
        let (idx, key) = self.nodes.insert(
            NodeInner::Signal(sig_idx),
            ReactiveFlags::MUTABLE,
            Some(parent),
            caller,
        );
        self.link_child(idx);
        key
    }

    /// Track a signal access for reactive dependencies
    #[inline]
    pub fn signal_track(&mut self, node: NodeKey) {
        let idx = self
            .nodes
            .resolve(node)
            .expect("Signal accessed after cleanup");
        self.signal_track_idx(idx);
    }

    #[inline]
    fn signal_track_idx(&mut self, idx: NodeIdx) {
        let hot = *self.nodes.hot(idx);
        if hot.flags.contains(ReactiveFlags::DIRTY) {
            self.update_signal(idx);
            if let Some(subs) = hot.subs {
                self.shallow_propagate(subs);
            }
        }
        let mut sub = self.active_sub.get();
        while let Some(sub_idx) = sub {
            if self
                .nodes
                .hot(sub_idx)
                .flags
                .intersects(ReactiveFlags::MUTABLE | ReactiveFlags::WATCHING)
            {
                self.link(idx, sub_idx, self.cycle);
                break;
            }
            sub = self
                .nodes
                .hot(sub_idx)
                .subs
                .map(|deps| self.links[deps].sub);
        }
    }

    /// Resolve a signal node's `SignalIdx`.
    #[inline]
    pub fn signal_idx(&self, node: NodeKey) -> SignalIdx {
        let idx = self
            .nodes
            .resolve(node)
            .expect("Signal accessed after cleanup");
        self.signal_idx_by_node(idx)
    }

    #[inline]
    pub fn signal_idx_by_node(&self, idx: NodeIdx) -> SignalIdx {
        let NodeInner::Signal(sig_idx) = *self.nodes.inner(idx) else {
            panic!("Node is not a Signal");
        };
        sig_idx
    }

    /// Release a read borrow by `SignalIdx`. Returns any deferred `SignalNode`
    /// that must be dropped *after* releasing the `ReactiveSystem` borrow.
    #[inline]
    pub fn release_signal_read_idx(&mut self, sig_idx: SignalIdx) -> Option<SignalNode> {
        self.signals.release_read(sig_idx)
    }

    /// Release a write borrow by `SignalIdx`. Returns any deferred `SignalNode`
    /// that must be dropped *after* releasing the `ReactiveSystem` borrow.
    #[inline]
    pub fn release_signal_write_idx(&mut self, sig_idx: SignalIdx) -> Option<SignalNode> {
        self.signals.release_write(sig_idx)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn drop_deferred_signal(this: &ReactiveSystemRef<Self>, sig_idx: SignalIdx) {
        let deferred = this.borrow_mut().signals.free_deferred(sig_idx);
        drop(deferred);
    }

    /// Mark a signal node `DIRTY` and propagate to subscribers; returns `true`
    /// if the caller should call [`Self::flush`].
    #[inline]
    fn mark_dirty_and_propagate(&mut self, idx: NodeIdx) -> bool {
        let hot = self.nodes.hot_mut(idx);
        hot.flags = ReactiveFlags::MUTABLE | ReactiveFlags::DIRTY;
        if let Some(subs) = hot.subs {
            let inner_write = self.run_depth > 0;
            self.propagate(subs, inner_write);
            self.batch_depth == 0
        } else {
            false
        }
    }

    /// Run `f` on a shared reference to the signal's value, optionally tracking
    /// it as a dependency. Runs `f` with no `ReactiveSystem` borrow held.
    #[inline]
    pub fn signal_with<T: 'static, O>(
        this: &ReactiveSystemRef<Self>,
        node: NodeKey,
        tracked: bool,
        f: impl FnOnce(&T) -> O,
    ) -> O {
        let (sig_idx, ptr) = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Signal accessed after cleanup");
            if tracked {
                sys.signal_track_idx(idx);
            }
            let sig_idx = sys.signal_idx_by_node(idx);
            let ptr = sys.signals.acquire_read_ptr::<T>(sig_idx);
            (sig_idx, ptr)
        };

        let _pin = SignalReadPin::new(this, sig_idx);
        f(unsafe { &*ptr })
    }

    /// Get a signal value (without tracking). Runs `T::clone()` outside any
    /// `ReactiveSystem` borrow so re-entrant or panicking `Clone` impls are sound.
    #[inline]
    pub fn signal_get<T: 'static + Clone>(this: &ReactiveSystemRef<Self>, node: NodeKey) -> T {
        let (sig_idx, ptr) = {
            let sys = this.borrow();
            let sig_idx = sys.signal_idx(node);
            let ptr = sys.signals.acquire_read_ptr::<T>(sig_idx);
            (sig_idx, ptr)
        };

        let _pin = SignalReadPin::new(this, sig_idx);
        unsafe { (*ptr).clone() }
    }

    /// Read a signal's value and track it as a dependency. Runs `T::clone()`
    /// outside any `ReactiveSystem` borrow.
    #[inline]
    pub fn signal_get_tracked<T: 'static + Clone>(
        this: &ReactiveSystemRef<Self>,
        node: NodeKey,
    ) -> T {
        let (sig_idx, ptr) = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Signal accessed after cleanup");
            sys.signal_track_idx(idx);
            let sig_idx = sys.signal_idx_by_node(idx);
            let ptr = sys.signals.acquire_read_ptr::<T>(sig_idx);
            (sig_idx, ptr)
        };

        let _pin = SignalReadPin::new(this, sig_idx);
        unsafe { (*ptr).clone() }
    }

    /// Notify subscribers of a signal change
    #[inline]
    pub fn signal_notify(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        let should_flush = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Signal accessed after cleanup");
            sys.mark_dirty_and_propagate(idx)
        };

        if should_flush {
            Self::flush(this);
        }
    }

    /// Set a signal value WITHOUT notifying subscribers.
    #[inline]
    pub fn signal_set_silent<T: 'static>(this: &ReactiveSystemRef<Self>, node: NodeKey, value: T) {
        let mut sys = this.borrow_mut();
        let sig_idx = sys.signal_idx(node);
        if std::mem::needs_drop::<T>() {
            let (old, deferred) = sys.signals.replace_value(sig_idx, value);
            drop(sys);
            drop(deferred);
            drop(old);
        } else {
            sys.signals.mutate_unborrowed::<T, _>(sig_idx, |slot| *slot = value);
        }
    }

    /// Set a signal value
    #[inline]
    pub fn signal_set<T: 'static>(this: &ReactiveSystemRef<Self>, node: NodeKey, value: T) {
        let should_flush = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Signal accessed after cleanup");
            let sig_idx = sys.signal_idx_by_node(idx);
            if std::mem::needs_drop::<T>() {
                let (old, deferred) = sys.signals.replace_value(sig_idx, value);
                drop(sys);
                drop(deferred);
                drop(old);
                let mut sys = this.borrow_mut();
                let Some(idx) = sys.nodes.resolve(node) else {
                    return;
                };
                sys.mark_dirty_and_propagate(idx)
            } else {
                sys.signals.mutate_unborrowed::<T, _>(sig_idx, |slot| *slot = value);
                sys.mark_dirty_and_propagate(idx)
            }
        };
        if should_flush {
            Self::flush(this);
        }
    }

    /// Non-reentrant in-place addition for `Signal<i32>` (`AddAssign<i32>`).
    #[inline]
    pub fn signal_add_assign_i32(this: &ReactiveSystemRef<Self>, node: NodeKey, rhs: i32) {
        let should_flush = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Signal accessed after cleanup");
            let sig_idx = sys.signal_idx_by_node(idx);
            sys.signals.mutate_unborrowed::<i32, _>(sig_idx, |slot| *slot += rhs);
            sys.mark_dirty_and_propagate(idx)
        };
        if should_flush {
            Self::flush(this);
        }
    }

    /// Update a signal value (re-entrant and panic-safe).
    #[inline]
    pub fn signal_update<T: 'static>(
        this: &ReactiveSystemRef<Self>,
        node: NodeKey,
        f: impl FnOnce(&mut T) -> (),
    ) {
        let (sig_idx, taken) = {
            let sys = this.borrow();
            let sig_idx = sys.signal_idx(node);
            let taken = sys.signals.take_for_update(sig_idx);
            (sig_idx, taken)
        };

        struct UpdateRestore<'a> {
            this: &'a ReactiveSystemRef<super::ReactiveSystem>,
            sig_idx: SignalIdx,
            taken: Option<SignalStorage>,
        }
        impl Drop for UpdateRestore<'_> {
            fn drop(&mut self) {
                if let Some(taken) = self.taken.take() {
                    let deferred = self
                        .this
                        .borrow_mut()
                        .signals
                        .restore_after_update(self.sig_idx, taken);
                    drop(deferred);
                }
            }
        }

        let mut guard = UpdateRestore {
            this,
            sig_idx,
            taken: Some(taken),
        };
        let slot = guard
            .taken
            .as_mut()
            .unwrap()
            .downcast_mut::<T>()
            .expect("Signal type mismatch");
        f(slot);

        let taken = guard.taken.take().unwrap();
        let should_flush = {
            let (should_flush, deferred) = {
                let mut sys = this.borrow_mut();
                let deferred = sys.signals.restore_after_update(sig_idx, taken);
                let should_flush = sys
                    .nodes
                    .resolve(node)
                    .is_some_and(|idx| sys.mark_dirty_and_propagate(idx));
                (should_flush, deferred)
            };
            drop(deferred);
            should_flush
        };
        if should_flush {
            Self::flush(this);
        }
    }

    /// Acquire a read borrow on a signal node and return its `SignalIdx`.
    #[inline]
    pub fn signal_borrow_read_check(&mut self, node: NodeKey) -> SignalIdx {
        let sig_idx = self.signal_idx(node);
        self.signals.borrow_read(sig_idx);
        sig_idx
    }

    /// Acquire a write borrow on a signal node and return its `SignalIdx`.
    #[inline]
    pub fn signal_borrow_write_check(&mut self, node: NodeKey) -> SignalIdx {
        let sig_idx = self.signal_idx(node);
        self.signals.borrow_write(sig_idx);
        sig_idx
    }
}

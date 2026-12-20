use crate::system::ReactiveSystemRef;
use crate::types::Location;
use crate::{
    flags::ReactiveFlags,
    types::{NodeIdx, NodeInner, NodeKey, SignalNode, SignalStorage},
};

impl super::ReactiveSystem {
    /// Create a new signal node
    pub fn signal_new<T: 'static>(&mut self, initial: T, caller: Location) -> NodeKey {
        use crate::types::BorrowState;
        use std::cell::Cell;
        let parent = self.current_scope.get();
        let sig_idx = self.signals.insert(SignalNode {
            value: SignalStorage::new(initial),
            borrow_state: Cell::new(BorrowState::UNUSED),
        });
        let (idx, key) = self.nodes.insert(
            NodeInner::Signal(sig_idx),
            ReactiveFlags::MUTABLE,
            Some(parent),
            caller,
        );
        self.link_child(idx);
        key
    }

    /// Get a shared reference to a signal from node key
    #[inline]
    pub fn signal_ref(&self, node: NodeKey) -> &SignalNode {
        let idx = self
            .nodes
            .resolve(node)
            .expect("Signal accessed after cleanup");
        self.signal_ref_by_idx(idx)
    }

    #[inline]
    fn signal_ref_by_idx(&self, idx: NodeIdx) -> &SignalNode {
        let NodeInner::Signal(sig_idx) = *self.nodes.inner(idx) else {
            panic!("Node is not a Signal");
        };
        self.signals.get(sig_idx)
    }

    /// Get a signal from node key
    #[inline]
    pub fn signal(&mut self, node: NodeKey) -> &mut SignalNode {
        let idx = self
            .nodes
            .resolve(node)
            .expect("Signal accessed after cleanup");
        self.signal_by_idx(idx)
    }

    #[inline]
    fn signal_by_idx(&self, idx: NodeIdx) -> &mut SignalNode {
        let NodeInner::Signal(sig_idx) = *self.nodes.inner(idx) else {
            panic!("Node is not a Signal");
        };
        self.signals.get_mut(sig_idx)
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

    /// Get a signal value (without tracking)
    #[inline]
    pub fn signal_get<T: 'static + Clone>(&mut self, node: NodeKey) -> T {
        let signal = self.signal_ref(node);
        signal.borrow_read_check();
        let value = signal
            .value
            .downcast_ref::<T>()
            .expect("Signal type mismatch")
            .clone();
        signal.release_read();
        value
    }

    /// Read a signal's value and track it as a dependency, all under one
    /// system borrow (signal_track + signal_get fused; the separate calls
    /// cost an extra borrow per read).
    #[inline]
    pub fn signal_get_tracked<T: 'static + Clone>(&mut self, node: NodeKey) -> T {
        let idx = self
            .nodes
            .resolve(node)
            .expect("Signal accessed after cleanup");
        self.signal_track_idx(idx);
        let signal = self.signal_ref_by_idx(idx);
        signal.borrow_read_check();
        let value = signal
            .value
            .downcast_ref::<T>()
            .expect("Signal type mismatch")
            .clone();
        signal.release_read();
        value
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
            let hot = sys.nodes.hot_mut(idx);
            hot.flags = ReactiveFlags::MUTABLE | ReactiveFlags::DIRTY;
            if let Some(subs) = hot.subs {
                let inner_write = sys.run_depth > 0;
                sys.propagate(subs, inner_write);
                sys.batch_depth == 0
            } else {
                false
            }
        };

        if should_flush {
            Self::flush(this);
        }
    }

    /// Set a signal value WITHOUT notifying subscribers: dependents keep
    /// their stale results until something else invalidates them. Meant for
    /// internal bookkeeping that must not trigger effects.
    #[inline]
    pub fn signal_set_silent<T: 'static>(this: &ReactiveSystemRef<Self>, node: NodeKey, value: T) {
        let mut sys = this.borrow_mut();
        let signal = sys.signal(node);
        if std::mem::needs_drop::<T>() {
            signal.borrow_write_check();
            let old = std::mem::replace(
                signal
                    .value
                    .downcast_mut::<T>()
                    .expect("Signal type mismatch"),
                value,
            );
            signal.release_write();
            drop(sys);
            drop(old);
        } else {
            signal.check_unborrowed_for_write();
            *signal
                .value
                .downcast_mut::<T>()
                .expect("Signal type mismatch") = value;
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
            let signal = sys.signal_by_idx(idx);
            if std::mem::needs_drop::<T>() {
                signal.borrow_write_check();
                let old = std::mem::replace(
                    signal
                        .value
                        .downcast_mut::<T>()
                        .expect("Signal type mismatch"),
                    value,
                );
                signal.release_write();
                drop(sys);
                drop(old);
                let mut sys = this.borrow_mut();
                let Some(idx) = sys.nodes.resolve(node) else {
                    return;
                };
                let hot = sys.nodes.hot_mut(idx);
                hot.flags = ReactiveFlags::MUTABLE | ReactiveFlags::DIRTY;
                if let Some(subs) = hot.subs {
                    let inner_write = sys.run_depth > 0;
                    sys.propagate(subs, inner_write);
                    sys.batch_depth == 0
                } else {
                    false
                }
            } else {
                signal.check_unborrowed_for_write();
                *signal
                    .value
                    .downcast_mut::<T>()
                    .expect("Signal type mismatch") = value;

                let hot = sys.nodes.hot_mut(idx);
                hot.flags = ReactiveFlags::MUTABLE | ReactiveFlags::DIRTY;
                if let Some(subs) = hot.subs {
                    let inner_write = sys.run_depth > 0;
                    sys.propagate(subs, inner_write);
                    sys.batch_depth == 0
                } else {
                    false
                }
            }
        };
        if should_flush {
            Self::flush(this);
        }
    }

    /// Non-reentrant in-place addition for `Signal<i32>` (`AddAssign<i32>`):
    /// avoids `Box::new(())` swap and second `resolve`.
    #[inline]
    pub fn signal_add_assign_i32(this: &ReactiveSystemRef<Self>, node: NodeKey, rhs: i32) {
        let should_flush = {
            let mut sys = this.borrow_mut();
            let idx = sys
                .nodes
                .resolve(node)
                .expect("Signal accessed after cleanup");
            let signal = sys.signal_by_idx(idx);
            signal.check_unborrowed_for_write();
            *signal
                .value
                .downcast_mut::<i32>()
                .expect("Signal type mismatch") += rhs;

            let hot = sys.nodes.hot_mut(idx);
            hot.flags = ReactiveFlags::MUTABLE | ReactiveFlags::DIRTY;
            if let Some(subs) = hot.subs {
                let inner_write = sys.run_depth > 0;
                sys.propagate(subs, inner_write);
                sys.batch_depth == 0
            } else {
                false
            }
        };
        if should_flush {
            Self::flush(this);
        }
    }

    /// Update a signal value
    #[inline]
    pub fn signal_update<T: 'static>(
        this: &ReactiveSystemRef<Self>,
        node: NodeKey,
        f: impl FnOnce(&mut T) -> (),
    ) {
        // Swap the value out so `f` runs with NO system borrow held: `f` may
        // re-enter the reactive system (set other signals, dispose scopes...)
        // without aliasing. Box<()> is a ZST, so the placeholder never
        // allocates.
        let mut taken = {
            let mut sys = this.borrow_mut();
            let signal = sys.signal(node);
            signal.borrow_write_check();
            std::mem::replace(&mut signal.value, SignalStorage::empty())
        };

        let slot = taken.downcast_mut::<T>().expect("Signal type mismatch");
        f(slot);

        let should_flush = {
            let mut sys = this.borrow_mut();
            let Some(idx) = sys.nodes.resolve(node) else {
                // The owning scope was disposed inside f; `taken` still owns
                // the value and frees it when dropped on return.
                return;
            };
            let signal = sys.signal_by_idx(idx);
            signal.value = taken;
            signal.release_write();

            let hot = sys.nodes.hot_mut(idx);
            hot.flags = ReactiveFlags::MUTABLE | ReactiveFlags::DIRTY;
            if let Some(subs) = hot.subs {
                let inner_write = sys.run_depth > 0;
                sys.propagate(subs, inner_write);
                sys.batch_depth == 0
            } else {
                false
            }
        };
        if should_flush {
            Self::flush(this);
        }
    }

    /// Check if a read borrow is allowed, panic if not
    #[inline]
    pub fn signal_borrow_read_check(&mut self, node: NodeKey) {
        self.signal_ref(node).borrow_read_check();
    }

    /// Check if a write borrow is allowed, panic if not
    #[inline]
    pub fn signal_borrow_write_check(&mut self, node: NodeKey) {
        self.signal_ref(node).borrow_write_check();
    }

    /// Release a read borrow
    #[inline]
    pub fn signal_release_read(&mut self, node: NodeKey) {
        self.signal_ref(node).release_read();
    }

    /// Release a write borrow
    #[inline]
    pub fn signal_release_write(&mut self, node: NodeKey) {
        self.signal_ref(node).release_write();
    }
}

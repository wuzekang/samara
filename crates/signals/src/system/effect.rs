use crate::system::{DropBag, ReactiveSystemRef};
use crate::types::Location;
use crate::types::{EffectNode, Link, NodeIdx, NodeInner, NodeKey, ReactiveFlags};

impl super::ReactiveSystem {
    /// Create a new effect node
    pub fn new_effect<F: FnMut() + 'static>(
        this: &ReactiveSystemRef<Self>,
        effect: F,
        caller: Location,
    ) -> NodeKey {
        Self::new_effect_inner(this, effect, caller, ReactiveFlags::NONE)
    }

    /// Like [`new_effect`], but the effect re-runs until the graph settles
    /// when its body writes a signal it depends on.
    pub fn new_effect_cascade<F: FnMut() + 'static>(
        this: &ReactiveSystemRef<Self>,
        effect: F,
        caller: Location,
    ) -> NodeKey {
        Self::new_effect_inner(this, effect, caller, ReactiveFlags::CASCADE)
    }

    fn new_effect_inner<F: FnMut() + 'static>(
        this: &ReactiveSystemRef<Self>,
        effect: F,
        caller: Location,
        extra_flags: ReactiveFlags,
    ) -> NodeKey {
        let effect: Box<dyn FnMut()> = Box::new(effect);

        let (prev_scope, prev_sub, node_key) = {
            let mut sys = this.borrow_mut();
            let parent_scope = sys.current_scope.get();

            // Create ONE node that is both the effect AND its scope
            let (idx, key) = sys.nodes.insert(
                NodeInner::None,
                ReactiveFlags::WATCHING | ReactiveFlags::RECURSED_CHECK | extra_flags,
                Some(parent_scope),
                caller,
            );

            sys.link_child(idx);

            let prev_sub = sys.set_active_sub(Some(idx));
            if let Some(prev_sub) = prev_sub {
                sys.link(idx, prev_sub, 0);
            }

            let prev_scope = sys.current_scope.get();
            sys.current_scope.set(idx);
            sys.run_depth += 1;

            (prev_scope, prev_sub, key)
        };

        // RAII guard guarantees `run_depth`, `current_scope`, `active_sub`,
        // closure restoration, and `RECURSED_CHECK` cleanup even on unwind.
        struct InitRunGuard<'a> {
            this: &'a ReactiveSystemRef<super::ReactiveSystem>,
            node_key: NodeKey,
            prev_scope: NodeIdx,
            prev_sub: Option<NodeIdx>,
            effect: Option<Box<dyn FnMut()>>,
            needs_cascade: bool,
        }
        impl Drop for InitRunGuard<'_> {
            fn drop(&mut self) {
                let mut sys = self.this.borrow_mut();
                sys.run_depth -= 1;
                let restored_scope = if sys.nodes.is_alive(self.prev_scope) {
                    self.prev_scope
                } else {
                    sys.root
                };
                sys.current_scope.set(restored_scope);
                let restored_sub = self.prev_sub.filter(|&i| sys.nodes.is_alive(i));
                sys.active_sub.set(restored_sub);
                if let Some(idx) = sys.nodes.resolve(self.node_key) {
                    if let Some(effect) = self.effect.take() {
                        *sys.nodes.inner_mut(idx) = NodeInner::Effect(EffectNode { effect });
                    }
                    let hot = sys.nodes.hot_mut(idx);
                    hot.flags.remove(ReactiveFlags::RECURSED_CHECK);
                    if hot
                        .flags
                        .contains(ReactiveFlags::RECURSED | ReactiveFlags::CASCADE)
                    {
                        hot.flags = ReactiveFlags::PENDING
                            | ReactiveFlags::WATCHING
                            | ReactiveFlags::CASCADE
                            | (hot.flags & ReactiveFlags::DIRTY);
                        self.needs_cascade = true;
                    }
                }
            }
        }

        let needs_cascade = {
            let mut guard = InitRunGuard {
                this,
                node_key,
                prev_scope,
                prev_sub,
                effect: Some(effect),
                needs_cascade: false,
            };
            // Initial run: user code — no system borrow held.
            (guard.effect.as_mut().unwrap())();
            // Run restoration explicitly so we can read `needs_cascade`.
            let mut sys = this.borrow_mut();
            sys.run_depth -= 1;
            let restored_scope = if sys.nodes.is_alive(prev_scope) {
                prev_scope
            } else {
                sys.root
            };
            sys.current_scope.set(restored_scope);
            let restored_sub = prev_sub.filter(|&i| sys.nodes.is_alive(i));
            sys.active_sub.set(restored_sub);
            let cascade = if let Some(idx) = sys.nodes.resolve(node_key) {
                if let Some(effect) = guard.effect.take() {
                    *sys.nodes.inner_mut(idx) = NodeInner::Effect(EffectNode { effect });
                }
                let hot = sys.nodes.hot_mut(idx);
                hot.flags.remove(ReactiveFlags::RECURSED_CHECK);
                if hot
                    .flags
                    .contains(ReactiveFlags::RECURSED | ReactiveFlags::CASCADE)
                {
                    hot.flags = ReactiveFlags::PENDING
                        | ReactiveFlags::WATCHING
                        | ReactiveFlags::CASCADE
                        | (hot.flags & ReactiveFlags::DIRTY);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            std::mem::forget(guard);
            cascade
        };

        if needs_cascade {
            Self::run(this, node_key);
        }
        node_key
    }

    /// Create a new scope node (panic-safe).
    pub fn new_scope<F: FnOnce() + 'static>(
        this: &ReactiveSystemRef<Self>,
        f: F,
        caller: Location,
    ) -> NodeKey {
        let (prev_sub, prev_scope, scope_key) = {
            let mut sys = this.borrow_mut();
            let parent = sys.current_scope.get();
            let (idx, key) = sys.nodes.insert(
                NodeInner::None,
                ReactiveFlags::NONE,
                Some(parent),
                caller,
            );
            sys.link_child(idx);
            let prev_scope = sys.current_scope.get();
            sys.current_scope.set(idx);
            let prev_sub = sys.set_active_sub(Some(idx));
            (prev_sub, prev_scope, key)
        };

        struct ScopeRestore<'a> {
            this: &'a ReactiveSystemRef<super::ReactiveSystem>,
            prev_sub: Option<NodeIdx>,
            prev_scope: NodeIdx,
        }
        impl Drop for ScopeRestore<'_> {
            fn drop(&mut self) {
                let sys = self.this.borrow();
                let restored_sub = self.prev_sub.filter(|&i| sys.nodes.is_alive(i));
                let restored_scope = if sys.nodes.is_alive(self.prev_scope) {
                    self.prev_scope
                } else {
                    sys.root
                };
                sys.set_active_sub(restored_sub);
                sys.current_scope.set(restored_scope);
            }
        }

        let _guard = ScopeRestore {
            this,
            prev_sub,
            prev_scope,
        };
        f();

        scope_key
    }

    /// Create a new child scope node with an explicit parent scope
    pub fn new_child_scope(&mut self, parent: NodeKey, caller: Location) -> NodeKey {
        let parent_idx = self
            .nodes
            .resolve(parent)
            .expect("Scope accessed after cleanup");
        let (idx, key) = self.nodes.insert(
            NodeInner::None,
            ReactiveFlags::NONE,
            Some(parent_idx),
            caller,
        );
        self.link_child(idx);
        key
    }

    /// Run an effect (panic-safe).
    pub fn run(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        loop {
            let (idx, flags, deps) = {
                let sys = this.borrow();
                let Some(idx) = sys.nodes.resolve(node) else {
                    return;
                };
                let hot = *sys.nodes.hot(idx);
                (idx, hot.flags, hot.deps)
            };
            if flags.contains(ReactiveFlags::DIRTY)
                || (flags.contains(ReactiveFlags::PENDING)
                    && deps.is_some_and(|d| Self::check_dirty(this, d, idx)))
            {
                let (taken, prev_scope, prev_sub) = {
                    let mut sys = this.borrow_mut();
                    let Some(idx) = sys.nodes.resolve(node) else {
                        return;
                    };
                    // Grab the closure FIRST: a nested flush may re-enter this
                    // node while its body is in flight (inner == None).
                    let Some(effect) = sys.nodes.take_effect(idx) else {
                        return;
                    };
                    sys.cycle = sys.cycle.wrapping_add(1);
                    let hot = sys.nodes.hot_mut(idx);
                    hot.deps_tail = None;
                    hot.flags = ReactiveFlags::WATCHING
                        | ReactiveFlags::RECURSED_CHECK
                        | (hot.flags & ReactiveFlags::CASCADE);

                    let has_child = sys.nodes.cold(idx).child.is_some();
                    let maybe_has_cleanups =
                        !sys.cleanups.is_empty() || !sys.scoped_cancels.is_empty();
                    if !has_child && !maybe_has_cleanups {
                        let prev_sub = sys.set_active_sub(Some(idx));
                        let prev_scope = sys.current_scope.get();
                        sys.current_scope.set(idx);
                        sys.run_depth += 1;
                        (effect, prev_scope, prev_sub)
                    } else {
                        drop(sys);
                        // Protect `effect` closure if cleanup_scope panics!
                        struct CleanupUnwindGuard<'a> {
                            this: &'a ReactiveSystemRef<super::ReactiveSystem>,
                            node: NodeKey,
                            effect: Option<Box<dyn FnMut()>>,
                        }
                        impl Drop for CleanupUnwindGuard<'_> {
                            fn drop(&mut self) {
                                if let Some(effect) = self.effect.take() {
                                    let mut sys = self.this.borrow_mut();
                                    if let Some(idx) = sys.nodes.resolve(self.node) {
                                        *sys.nodes.inner_mut(idx) =
                                            NodeInner::Effect(EffectNode { effect });
                                        sys.nodes
                                            .hot_mut(idx)
                                            .flags
                                            .remove(ReactiveFlags::RECURSED_CHECK);
                                    }
                                }
                            }
                        }
                        let mut cguard = CleanupUnwindGuard {
                            this,
                            node,
                            effect: Some(effect),
                        };
                        Self::cleanup_scope(this, node);
                        let effect = cguard.effect.take().unwrap();
                        drop(cguard);

                        let (bag, state) = {
                            let mut sys = this.borrow_mut();
                            let mut bag = DropBag::default();
                            let Some(idx) = sys.nodes.resolve(node) else {
                                return;
                            };
                            if sys.nodes.cold(idx).child.is_some() {
                                sys.purge_child(idx, &mut bag);
                            }
                            let prev_sub = sys.set_active_sub(Some(idx));
                            let prev_scope = sys.current_scope.get();
                            sys.current_scope.set(idx);
                            sys.run_depth += 1;
                            (bag, (effect, prev_scope, prev_sub))
                        };
                        drop(bag);
                        state
                    }
                };

                // RAII guard ensures run_depth, current_scope, active_sub,
                // closure, and flags are restored even if the effect body panics.
                struct RunGuard<'a> {
                    this: &'a ReactiveSystemRef<super::ReactiveSystem>,
                    node: NodeKey,
                    prev_scope: NodeIdx,
                    prev_sub: Option<NodeIdx>,
                    taken: Option<Box<dyn FnMut()>>,
                    finished: bool,
                }
                impl Drop for RunGuard<'_> {
                    fn drop(&mut self) {
                        let mut sys = self.this.borrow_mut();
                        sys.run_depth -= 1;
                        let restored_scope = if sys.nodes.is_alive(self.prev_scope) {
                            self.prev_scope
                        } else {
                            sys.root
                        };
                        sys.current_scope.set(restored_scope);
                        let restored_sub = self.prev_sub.filter(|&i| sys.nodes.is_alive(i));
                        sys.active_sub.set(restored_sub);
                        if let Some(idx) = sys.nodes.resolve(self.node) {
                            if let Some(effect) = self.taken.take() {
                                *sys.nodes.inner_mut(idx) =
                                    NodeInner::Effect(EffectNode { effect });
                            }
                            sys.nodes
                                .hot_mut(idx)
                                .flags
                                .remove(ReactiveFlags::RECURSED_CHECK);
                            if self.finished {
                                sys.purge_deps(idx, false);
                            }
                        }
                    }
                }

                let recursed = {
                    let mut guard = RunGuard {
                        this,
                        node,
                        prev_scope,
                        prev_sub,
                        taken: Some(taken),
                        finished: false,
                    };
                    // Effect body runs here (user code) — no system borrow held.
                    (guard.taken.as_mut().unwrap())();

                    let mut sys = this.borrow_mut();
                    sys.run_depth -= 1;
                    let restored_scope = if sys.nodes.is_alive(prev_scope) {
                        prev_scope
                    } else {
                        sys.root
                    };
                    sys.current_scope.set(restored_scope);
                    let restored_sub = prev_sub.filter(|&i| sys.nodes.is_alive(i));
                    sys.active_sub.set(restored_sub);
                    let cascade = if let Some(idx) = sys.nodes.resolve(node) {
                        if let Some(effect) = guard.taken.take() {
                            *sys.nodes.inner_mut(idx) = NodeInner::Effect(EffectNode { effect });
                        }
                        let (deps, deps_tail, cascade) = {
                            let hot = sys.nodes.hot_mut(idx);
                            hot.flags.remove(ReactiveFlags::RECURSED_CHECK);
                            let cascade = hot
                                .flags
                                .contains(ReactiveFlags::RECURSED | ReactiveFlags::CASCADE);
                            if cascade {
                                hot.flags = ReactiveFlags::PENDING
                                    | ReactiveFlags::WATCHING
                                    | ReactiveFlags::CASCADE
                                    | (hot.flags & ReactiveFlags::DIRTY);
                            }
                            (hot.deps, hot.deps_tail, cascade)
                        };
                        let has_stale = match deps_tail {
                            Some(tail) => sys.links[tail].next_dep.is_some(),
                            None => deps.is_some(),
                        };
                        if has_stale {
                            sys.purge_deps(idx, false);
                        }
                        cascade
                    } else {
                        false
                    };
                    std::mem::forget(guard);
                    cascade
                };

                if recursed {
                    continue;
                }
                return;
            } else {
                let mut sys = this.borrow_mut();
                if let Some(idx) = sys.nodes.resolve(node) {
                    let hot = sys.nodes.hot_mut(idx);
                    hot.flags = ReactiveFlags::WATCHING | (hot.flags & ReactiveFlags::CASCADE);
                }
                return;
            }
        }
    }

    /// Trigger a reactive function (panic-safe).
    pub fn trigger<F: Fn() + 'static>(this: &ReactiveSystemRef<Self>, f: F, caller: Location) {
        let (sub_idx, prev_sub) = {
            let mut sys = this.borrow_mut();
            let parent = sys.current_scope.get();
            let (sub_idx, _) = sys.nodes.insert(
                NodeInner::None,
                ReactiveFlags::WATCHING | ReactiveFlags::RECURSED_CHECK,
                Some(parent),
                caller,
            );
            let prev_sub = sys.set_active_sub(Some(sub_idx));
            sys.batch_depth += 1;
            (sub_idx, prev_sub)
        };

        struct TriggerGuard<'a> {
            this: &'a ReactiveSystemRef<super::ReactiveSystem>,
            sub_idx: NodeIdx,
            prev_sub: Option<NodeIdx>,
            armed: bool,
        }
        impl Drop for TriggerGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let mut sys = self.this.borrow_mut();
                    let restored_sub = self.prev_sub.filter(|&i| sys.nodes.is_alive(i));
                    sys.active_sub.set(restored_sub);
                    sys.nodes.hot_mut(self.sub_idx).flags = ReactiveFlags::NONE;
                    sys.purge_deps(self.sub_idx, true);
                    sys.nodes.remove(self.sub_idx);
                    sys.abort_batch();
                }
            }
        }

        let mut guard = TriggerGuard {
            this,
            sub_idx,
            prev_sub,
            armed: true,
        };
        f();
        guard.armed = false;

        let should_flush = {
            let mut sys = this.borrow_mut();
            let restored_sub = prev_sub.filter(|&i| sys.nodes.is_alive(i));
            sys.active_sub.set(restored_sub);
            let inner_write = sys.run_depth > 0;

            sys.nodes.hot_mut(sub_idx).flags = ReactiveFlags::NONE;
            while let Some(link_key) = sys.nodes.hot(sub_idx).deps {
                let Link { dep, .. } = sys.links[link_key];
                let dep = dep.unwrap();
                sys.unlink(link_key);

                if sys.nodes.is_alive(dep) {
                    if let Some(subs) = sys.nodes.hot(dep).subs {
                        sys.propagate(subs, inner_write);
                        sys.shallow_propagate(subs);
                    }
                }
            }

            sys.nodes.remove(sub_idx);
            sys.batch_depth -= 1;
            sys.batch_depth == 0
        };

        if should_flush {
            Self::flush(this);
        }
    }

    /// Set the active subscriber
    #[inline]
    pub fn set_active_sub(&self, sub: Option<NodeIdx>) -> Option<NodeIdx> {
        let prev_sub = self.active_sub.get();
        self.active_sub.set(sub);
        prev_sub
    }
}

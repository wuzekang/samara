use crate::system::ReactiveSystemRef;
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
        // The closure stays local for the initial run; the node is created
        // with inner == None and receives it afterwards, so the initial run
        // needs no take/restore round-trip at all.
        let mut effect: Box<F> = Box::new(effect);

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

            // Link this effect/scope node to parent's children list
            sys.link_child(idx);

            let prev_sub = sys.set_active_sub(Some(idx));
            if let Some(prev_sub) = prev_sub {
                sys.link(idx, prev_sub, 0);
            }

            // Set this node as current scope during effect execution
            let prev_scope = sys.current_scope.get();
            sys.current_scope.set(idx);
            sys.run_depth += 1;

            (prev_scope, prev_sub, key)
        };

        // Initial run: user code — no system borrow held.
        (*effect)();

        let needs_cascade = {
            let mut sys = this.borrow_mut();
            sys.run_depth -= 1;
            sys.current_scope.set(prev_scope);
            sys.active_sub.set(prev_sub);
            if let Some(idx) = sys.nodes.resolve(node_key) {
                *sys.nodes.inner_mut(idx) = NodeInner::Effect(EffectNode { effect });
                let hot = sys.nodes.hot_mut(idx);
                hot.flags.remove(ReactiveFlags::RECURSED_CHECK);
                if hot
                    .flags
                    .contains(ReactiveFlags::RECURSED | ReactiveFlags::CASCADE)
                {
                    hot.flags = ReactiveFlags::DIRTY
                        | ReactiveFlags::WATCHING
                        | ReactiveFlags::RECURSED_CHECK
                        | ReactiveFlags::CASCADE;
                    true
                } else {
                    false
                }
            } else {
                // The effect disposed itself during the initial run;
                // `effect` frees the closure when dropped.
                false
            }
        };

        // Self-recursion (opt-in CASCADE): the initial body wrote a signal
        // this effect depends on — continue running until the graph settles.
        if needs_cascade {
            Self::run(this, node_key);
        }
        node_key
    }

    /// Create a new scope node
    pub fn new_scope<F: FnOnce() + 'static>(
        this: &ReactiveSystemRef<Self>,
        f: F,
        caller: Location,
    ) -> NodeKey {
        let (prev_sub, prev_scope, scope_key) = {
            let mut sys = this.borrow_mut();
            let parent = sys.current_scope.get();
            // Create scope node (effect without execution)
            let (idx, key) = sys.nodes.insert(
                NodeInner::None,
                ReactiveFlags::NONE,
                Some(parent),
                caller,
            );

            // Link to parent's children list
            sys.link_child(idx);

            // Set as current scope
            let prev_scope = sys.current_scope.get();
            sys.current_scope.set(idx);
            let prev_sub = sys.set_active_sub(Some(idx));

            (prev_sub, prev_scope, key)
        };

        f();

        let sys = this.borrow();
        sys.set_active_sub(prev_sub);
        sys.current_scope.set(prev_scope);

        scope_key
    }

    /// Create a new child scope node with an explicit parent scope
    pub fn new_child_scope(&mut self, parent: NodeKey, caller: Location) -> NodeKey {
        let parent_idx = self
            .nodes
            .resolve(parent)
            .expect("Scope accessed after cleanup");
        // Create scope node with explicit parent
        let (idx, key) = self.nodes.insert(
            NodeInner::None,
            ReactiveFlags::NONE,
            Some(parent_idx),
            caller,
        );

        // Link to parent's children list
        self.link_child(idx);

        key
    }

    /// Run an effect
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
                    && Self::check_dirty(this, deps.unwrap(), idx))
            {
                let (mut taken, prev_scope, prev_sub) = {
                    let mut sys = this.borrow_mut();
                    // The effect may have been disposed inside check_dirty's
                    // getters (user code) — bail out instead of touching a
                    // removed or reused slot.
                    let Some(idx) = sys.nodes.resolve(node) else {
                        return;
                    };
                    // Grab the closure FIRST: a nested flush may re-enter this
                    // node while its body is in flight (inner == None). Skip in
                    // that case — the in-flight run settles the pending state.
                    let Some(effect) = sys.nodes.take_effect(idx) else {
                        return;
                    };
                    sys.cycle = sys.cycle.wrapping_add(1);
                    let hot = sys.nodes.hot_mut(idx);
                    hot.deps_tail = None;
                    // Preserve opt-in flags (CASCADE) across re-runs.
                    hot.flags = ReactiveFlags::WATCHING
                        | ReactiveFlags::RECURSED_CHECK
                        | (hot.flags & ReactiveFlags::CASCADE);

                    // Fast path for leaf effects (no child nodes and no registered
                    // cleanups): skip cleanup_scope's HashMap probe, purge_child,
                    // and the extra borrow/resolve round-trip.
                    let has_child = sys.nodes.cold(idx).child.is_some();
                    let maybe_has_cleanups = !sys.cleanups.is_empty();
                    if !has_child && !maybe_has_cleanups {
                        let prev_sub = sys.set_active_sub(Some(idx));
                        let prev_scope = sys.current_scope.get();
                        sys.current_scope.set(idx);
                        sys.run_depth += 1;
                        (Some(effect), prev_scope, prev_sub)
                    } else {
                        drop(sys);
                        // cleanup_scope runs user cleanup callbacks — no borrow held inside.
                        Self::cleanup_scope(this, idx);

                        let mut sys = this.borrow_mut();
                        let Some(idx) = sys.nodes.resolve(node) else {
                            return;
                        };
                        if sys.nodes.cold(idx).child.is_some() {
                            sys.purge_child(idx);
                        }
                        let prev_sub = sys.set_active_sub(Some(idx));
                        let prev_scope = sys.current_scope.get();
                        sys.current_scope.set(idx);
                        sys.run_depth += 1;
                        (Some(effect), prev_scope, prev_sub)
                    }
                };

                // Effect body runs here (user code) — no system borrow held.
                if let Some(effect) = &mut taken {
                    effect();
                }

                // Restore previous scope & check self-recursion (opt-in CASCADE).
                let recursed = {
                    let mut sys = this.borrow_mut();
                    sys.run_depth -= 1;
                    sys.current_scope.set(prev_scope);
                    sys.active_sub.set(prev_sub);
                    if let Some(idx) = sys.nodes.resolve(node) {
                        if let Some(effect) = taken {
                            *sys.nodes.inner_mut(idx) = NodeInner::Effect(EffectNode { effect });
                        }
                        let (deps, deps_tail, cascade) = {
                            let hot = sys.nodes.hot_mut(idx);
                            hot.flags.remove(ReactiveFlags::RECURSED_CHECK);
                            let cascade = hot
                                .flags
                                .contains(ReactiveFlags::RECURSED | ReactiveFlags::CASCADE);
                            if cascade {
                                hot.flags = ReactiveFlags::DIRTY
                                    | ReactiveFlags::WATCHING
                                    | ReactiveFlags::RECURSED_CHECK
                                    | ReactiveFlags::CASCADE;
                            }
                            (hot.deps, hot.deps_tail, cascade)
                        };
                        let purge_start = if let Some(tail) = deps_tail {
                            sys.links[tail].next_dep
                        } else {
                            deps
                        };
                        if let Some(mut dep_key) = purge_start {
                            loop {
                                let next = sys.links[dep_key].next_dep;
                                sys.unlink(dep_key);
                                match next {
                                    Some(n) => dep_key = n,
                                    None => break,
                                }
                            }
                        }
                        cascade
                    } else {
                        // The effect disposed itself; `taken` frees the closure.
                        false
                    }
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

    /// Trigger a reactive function
    pub fn trigger<F: Fn() + 'static>(this: &ReactiveSystemRef<Self>, f: F, caller: Location) {
        // Create a temporary subscriber node. RECURSED_CHECK marks this sub as
        // mid-run (like an executing effect), so writes inside `f` to already-read
        // deps take the recursed-write path instead of notify-queueing this
        // non-effect node. Batching defers those writes' flush so `f`'s reads
        // and writes settle as one atomic change set.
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

        f();

        let should_flush = {
            let mut sys = this.borrow_mut();
            sys.active_sub.set(prev_sub);
            let inner_write = sys.run_depth > 0;

            // Unlink all dependencies
            let mut current = sys.nodes.hot(sub_idx).deps;
            while let Some(link_key) = current {
                let Link { dep, next_dep, .. } = sys.links[link_key];
                let dep = dep.unwrap();
                current = next_dep;
                sys.unlink(link_key);

                let subs = sys.nodes.hot(dep).subs;
                if let Some(subs) = subs {
                    sys.nodes.hot_mut(sub_idx).flags = ReactiveFlags::NONE;
                    sys.propagate(subs, inner_write);
                    sys.shallow_propagate(subs);
                }
            }

            // Remove the temporary node before flushing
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

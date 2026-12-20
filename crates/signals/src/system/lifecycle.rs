use crate::system::{DropBag, ReactiveSystemRef};
use crate::{
    flags::ReactiveFlags,
    types::{NodeIdx, NodeInner, NodeKey},
};

impl super::ReactiveSystem {
    /// Link a child node to its parent's children list
    pub fn link_child(&mut self, child: NodeIdx) {
        let parent = match self.nodes.cold(child).parent {
            Some(p) => p,
            None => return, // Root node has no parent to link to
        };

        // Add to parent's children linked list (insert at head)
        let head = self.nodes.cold(parent).child;
        if let Some(head) = head {
            self.nodes.cold_mut(head).prev = Some(child);
        }
        let child_cold = self.nodes.cold_mut(child);
        child_cold.next = head;
        child_cold.prev = None;
        self.nodes.cold_mut(parent).child = Some(child);
    }

    /// Unlink a child node from its parent's children list
    pub fn unlink_child(&mut self, child: NodeIdx) {
        let (parent, prev, next) = {
            let c = self.nodes.cold(child);
            (c.parent, c.prev, c.next)
        };

        if let Some(prev) = prev {
            self.nodes.cold_mut(prev).next = next;
        }
        if let Some(next) = next {
            self.nodes.cold_mut(next).prev = prev;
        }

        if let Some(parent) = parent {
            if self.nodes.cold(parent).child == Some(child) {
                self.nodes.cold_mut(parent).child = next;
            }
        }

        let c = self.nodes.cold_mut(child);
        c.prev = None;
        c.next = None;
    }

    /// Ensure `current_scope` and `active_sub` never point to a node being
    /// removed (prevents dangling `NodeIdx` and self-parenting cycles on slot reuse).
    fn detach_active_handles(&mut self, dying: NodeIdx) {
        if self.active_sub.get() == Some(dying) {
            self.active_sub.set(None);
        }
        if self.current_scope.get() == dying {
            let mut ancestor = self.nodes.cold(dying).parent;
            while let Some(p) = ancestor {
                if p != dying && self.nodes.is_alive(p) {
                    self.current_scope.set(p);
                    return;
                }
                ancestor = self.nodes.cold(p).parent;
            }
            self.current_scope.set(self.root);
        }
    }

    /// Remove a single node from `nodes`, deferring any `SignalNode` or
    /// `Computed` drops into `bag` (or `deferred_computed_drops` when read
    /// guards are active) so user `Drop` impls never run under system borrow.
    fn remove_node_into(&mut self, idx: NodeIdx, bag: &mut DropBag) {
        self.detach_active_handles(idx);
        if let Some(ctx) = self.contexts.remove(&idx) {
            bag.contexts.push(ctx);
        }
        if let Some(cl) = self.cleanups.remove(&idx) {
            bag.cleanups.push(cl);
        }
        self.scoped_cancels.remove(&idx);
        let read_borrows = self.nodes.hot(idx).read_borrows;
        let key = self.nodes.key_of(idx);
        match self.nodes.remove(idx) {
            NodeInner::Signal(sig_idx) => {
                if let Some(sig_node) = self.signals.remove(sig_idx) {
                    bag.signals.push(sig_node);
                }
            }
            NodeInner::Computed(inner) => {
                if read_borrows > 0 {
                    self.deferred_computed_drops
                        .insert(key, (read_borrows, inner));
                } else {
                    bag.inners.push(NodeInner::Computed(inner));
                }
            }
            other @ NodeInner::Effect(_) => {
                bag.inners.push(other);
            }
            NodeInner::None => {}
        }
    }

    /// Update a computed node and return whether it changed
    #[inline]
    pub fn update_computed(this: &ReactiveSystemRef<Self>, node: NodeIdx) -> bool {
        Self::update_computed_with_reset(this, node, true)
    }

    #[inline]
    pub fn update_computed_inner(this: &ReactiveSystemRef<Self>, node: NodeIdx) -> bool {
        Self::update_computed_with_reset(this, node, false)
    }

    fn update_computed_with_reset(
        this: &ReactiveSystemRef<Self>,
        node: NodeIdx,
        reset_tail: bool,
    ) -> bool {
        let (node_key, prev_sub, taken) = {
            let mut sys = this.borrow_mut();
            let node_key = sys.nodes.key_of(node);
            let hot = sys.nodes.hot(node);
            // RECURSED_CHECK at entry means an update of this node is
            // already in flight (its getter is on the stack): a cycle.
            if hot.flags.contains(ReactiveFlags::RECURSED_CHECK) {
                panic!("Computed re-entered recursively");
            }
            // Refuse to overwrite cached `T` while a `ComputedRef`, `with()`,
            // or `Clone` holds a `&T` reference into this node. Keep DIRTY set
            // so once the borrow is dropped, the next read recomputes even
            // though `check_dirty` already consumed upstream signals' DIRTY.
            if hot.read_borrows > 0 {
                let hot_mut = sys.nodes.hot_mut(node);
                hot_mut.flags = hot_mut.flags | ReactiveFlags::DIRTY;
                panic!("Cannot recompute Computed while it is borrowed");
            }
            let Some(taken) = sys.nodes.take_computed(node) else {
                panic!("Computed re-entered while borrowed");
            };
            sys.cycle = sys.cycle.wrapping_add(1);
            let prev_sub = sys.set_active_sub(Some(node));
            let hot = sys.nodes.hot_mut(node);
            if reset_tail {
                hot.deps_tail = None;
            }
            hot.flags = ReactiveFlags::MUTABLE | ReactiveFlags::RECURSED_CHECK;
            (node_key, prev_sub, taken)
        };

        // RAII guard handles unwinding only; the normal path restores directly
        // and forgets the guard so LLVM omits cold cleanup glue on the hot path.
        struct UpdateUnwindGuard<'a> {
            this: &'a ReactiveSystemRef<super::ReactiveSystem>,
            node_key: NodeKey,
            prev_sub: Option<NodeIdx>,
            taken: Option<Box<dyn crate::types::ComputedOps>>,
        }
        impl Drop for UpdateUnwindGuard<'_> {
            #[cold]
            fn drop(&mut self) {
                let mut sys = self.this.borrow_mut();
                sys.active_sub.set(self.prev_sub);
                if let Some(idx) = sys.nodes.resolve(self.node_key) {
                    if let Some(inner) = self.taken.take() {
                        *sys.nodes.inner_mut(idx) = NodeInner::Computed(inner);
                    }
                    let hot = sys.nodes.hot_mut(idx);
                    hot.flags.remove(ReactiveFlags::RECURSED_CHECK);
                    // Getter panicked: leave DIRTY so the next read retries.
                    hot.flags = hot.flags | ReactiveFlags::DIRTY;
                }
            }
        }

        let mut guard = UpdateUnwindGuard {
            this,
            node_key,
            prev_sub,
            taken: Some(taken),
        };

        let dirty = guard.taken.as_mut().unwrap().update();
        let taken = guard.taken.take();
        std::mem::forget(guard);

        let mut sys = this.borrow_mut();
        sys.active_sub.set(prev_sub);
        if let Some(idx) = sys.nodes.resolve(node_key) {
            if let Some(inner) = taken {
                *sys.nodes.inner_mut(idx) = NodeInner::Computed(inner);
            }
            let (deps, deps_tail) = {
                let hot = sys.nodes.hot_mut(idx);
                hot.flags.remove(ReactiveFlags::RECURSED_CHECK);
                (hot.deps, hot.deps_tail)
            };
            // Fast check: skip `purge_deps` when no trailing stale deps exist.
            let has_stale = match deps_tail {
                Some(tail) => sys.links[tail].next_dep.is_some(),
                None => deps.is_some(),
            };
            if has_stale {
                sys.purge_deps(idx, false);
            }
        }

        dirty
    }

    /// Mark a signal node as mutable
    #[inline]
    pub fn update_signal(&mut self, s: NodeIdx) {
        self.nodes.hot_mut(s).flags = ReactiveFlags::MUTABLE;
    }

    /// Update a node (computed or signal) and return whether it changed
    #[inline]
    pub fn update(this: &ReactiveSystemRef<Self>, node: NodeIdx) -> bool {
        let is_computed = {
            let sys = this.borrow();
            if !sys.nodes.is_alive(node) {
                return false;
            }
            matches!(sys.nodes.inner(node), NodeInner::Computed(_))
        };
        if is_computed {
            Self::update_computed(this, node)
        } else {
            let mut sys = this.borrow_mut();
            if !sys.nodes.is_alive(node) {
                return false;
            }
            sys.update_signal(node);
            true
        }
    }

    /// Run cleanup callbacks and cancel `ScopedFuture`s for `node` and all
    /// descendant scopes (children first). Uses `NodeKey` snapshots so a
    /// cleanup callback that disposes a sibling scope cannot cause stale reads.
    pub fn cleanup_scope(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        let child_keys: Vec<NodeKey> = {
            let sys = this.borrow();
            let Some(idx) = sys.nodes.resolve(node) else {
                return;
            };
            let mut keys = Vec::new();
            let mut current = sys.nodes.cold(idx).child;
            while let Some(child) = current {
                current = sys.nodes.cold(child).next;
                if matches!(
                    sys.nodes.inner(child),
                    NodeInner::Effect(_) | NodeInner::None
                ) {
                    keys.push(sys.nodes.key_of(child));
                }
            }
            keys
        };

        for child_key in child_keys {
            Self::cleanup_scope(this, child_key);
        }

        let (cancels, cleanups) = {
            let mut sys = this.borrow_mut();
            let Some(idx) = sys.nodes.resolve(node) else {
                return;
            };
            let cancels = sys.scoped_cancels.remove(&idx);
            let cleanups = sys.cleanups.remove(&idx);
            (cancels, cleanups)
        };

        if let Some(cancels) = cancels {
            for (_, state) in cancels {
                state.cancel();
            }
        }

        if let Some(cleanups) = cleanups {
            struct RestoreActiveSub<'a> {
                this: &'a ReactiveSystemRef<super::ReactiveSystem>,
                prev_sub: Option<NodeIdx>,
            }
            impl Drop for RestoreActiveSub<'_> {
                fn drop(&mut self) {
                    let sys = self.this.borrow();
                    let next = self.prev_sub.filter(|&i| sys.nodes.is_alive(i));
                    sys.active_sub.set(next);
                }
            }
            let prev_sub = this.borrow().set_active_sub(None);
            let _guard = RestoreActiveSub { this, prev_sub };
            for cleanup in cleanups.into_iter().rev() {
                cleanup();
            }
        }
    }

    /// Cleanup children of a node, collecting removed payloads into `bag` so
    /// user `Drop` impls execute after the system borrow ends.
    pub fn purge_child(&mut self, node: NodeIdx, bag: &mut DropBag) {
        let mut current = self.nodes.cold(node).child;
        while let Some(child) = current {
            current = self.nodes.cold(child).next;

            match self.nodes.inner(child) {
                NodeInner::Effect(_) | NodeInner::None => {
                    self.purge_scope(child, bag);
                }
                NodeInner::Computed(_) | NodeInner::Signal(_) => {
                    self.purge_node(child);
                }
            }

            self.remove_node_into(child, bag);
        }

        self.nodes.cold_mut(node).child = None;
    }

    /// Cleanup a scope node
    pub fn purge_scope(&mut self, node: NodeIdx, bag: &mut DropBag) {
        self.purge_child(node, bag);

        let hot = self.nodes.hot_mut(node);
        hot.deps_tail = None;
        hot.flags = ReactiveFlags::NONE;
        self.purge_deps(node, false);
        self.purge_subs(node);
    }

    /// Remove all links from a node (idempotent)
    pub fn purge_node(&mut self, node: NodeIdx) {
        self.purge_deps(node, true);
        self.purge_subs(node);
    }

    /// Fully dispose a node (cleanup and remove). Disposing the root scope
    /// cleans up all root children/state without destroying the root node itself.
    pub fn dispose_scope(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        let is_root = {
            let sys = this.borrow();
            let Some(idx) = sys.nodes.resolve(node) else {
                return;
            };
            idx == sys.root
        };
        if is_root {
            Self::cleanup(this);
            return;
        }

        Self::cleanup_scope(this, node);
        let bag = {
            let mut sys = this.borrow_mut();
            let mut bag = DropBag::default();
            // Re-check in case a cleanup callback already disposed this scope.
            if let Some(idx) = sys.nodes.resolve(node) {
                sys.purge_scope(idx, &mut bag);
                sys.unlink_child(idx);
                sys.remove_node_into(idx, &mut bag);
            }
            bag
        };
        drop(bag);
    }

    pub fn cleanup(this: &ReactiveSystemRef<Self>) {
        let root_key = {
            let sys = this.borrow();
            sys.nodes.key_of(sys.root)
        };
        Self::cleanup_scope(this, root_key);
        let bag = {
            let mut sys = this.borrow_mut();
            let mut bag = DropBag::default();
            let root = sys.root;
            sys.purge_scope(root, &mut bag);
            sys.unlink_child(root);
            if let Some(ctx) = sys.contexts.remove(&root) {
                bag.contexts.push(ctx);
            }
            if let Some(cl) = sys.cleanups.remove(&root) {
                bag.cleanups.push(cl);
            }
            sys.scoped_cancels.remove(&root);
            sys.current_scope.set(root);
            sys.active_sub.set(None);
            sys.notify_index = 0;
            sys.queued_length = 0;
            bag
        };
        drop(bag);
    }
}

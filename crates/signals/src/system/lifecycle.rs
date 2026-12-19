use crate::system::ReactiveSystemRef;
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
        let (node_key, prev_sub, mut taken) = {
            let mut sys = this.borrow_mut();
            sys.cycle = sys.cycle.wrapping_add(1);
            let prev_sub = sys.set_active_sub(Some(node));
            let node_key = sys.nodes.key_of(node);
            let hot = sys.nodes.hot_mut(node);
            // RECURSED_CHECK at entry means an update of this node is
            // already in flight (its getter is on the stack): a cycle.
            if hot.flags.contains(ReactiveFlags::RECURSED_CHECK) {
                panic!("Computed re-entered recursively");
            }
            if reset_tail {
                hot.deps_tail = None;
            }
            hot.flags = ReactiveFlags::MUTABLE | ReactiveFlags::RECURSED_CHECK;
            // Swap the getter storage out so the call below runs with no
            // system borrow held (user code may re-enter freely). While
            // the getter runs, inner is None: a recursive read of this
            // computed panics ("Node is not a Computed") instead of
            // aliasing the in-flight update.
            let taken = sys.nodes.take_computed(node);
            (node_key, prev_sub, taken)
        };

        let dirty = match &mut taken {
            Some(inner) => inner.update(),
            None => false,
        };

        {
            let mut sys = this.borrow_mut();
            sys.active_sub.set(prev_sub);
            let purge_start = if let Some(idx) = sys.nodes.resolve(node_key) {
                if let Some(inner) = taken {
                    *sys.nodes.inner_mut(idx) = NodeInner::Computed(inner);
                }
                let hot = sys.nodes.hot_mut(idx);
                hot.flags.remove(ReactiveFlags::RECURSED_CHECK);
                let deps = hot.deps;
                let deps_tail = hot.deps_tail;
                if let Some(tail) = deps_tail {
                    sys.links[tail].next_dep
                } else {
                    deps
                }
            } else {
                // The getter disposed this node's scope; `taken` still
                // owns the getter and frees it when dropped at block end.
                None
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
        if this.borrow().nodes.hot(node).deps_tail.is_some() {
            Self::update_computed(this, node)
        } else {
            this.borrow_mut().update_signal(node);
            true
        }
    }

    pub fn cleanup_scope(this: &ReactiveSystemRef<Self>, node: NodeIdx) {
        let mut current = this.borrow().nodes.cold(node).child;
        while let Some(child) = current {
            current = this.borrow().nodes.cold(child).next;
            let is_scope_like = matches!(
                this.borrow().nodes.inner(child),
                NodeInner::Effect(_) | NodeInner::None
            );
            if is_scope_like {
                Self::cleanup_scope(this, child)
            }
        }
        if let Some(cleanups) = { this.borrow_mut().cleanups.remove(&node) } {
            let prev_sub = this.borrow().set_active_sub(None);
            for cleanup in cleanups.into_iter().rev() {
                cleanup();
            }
            this.borrow().active_sub.set(prev_sub);
        }
    }

    /// Cleanup children of a node
    pub fn purge_child(&mut self, node: NodeIdx) {
        let mut current = self.nodes.cold(node).child;
        while let Some(child) = current {
            current = self.nodes.cold(child).next;

            match self.nodes.inner(child) {
                NodeInner::Effect(_) | NodeInner::None => {
                    self.purge_scope(child);
                }
                NodeInner::Computed(_) | NodeInner::Signal(_) => {
                    self.purge_node(child);
                }
            }

            self.contexts.remove(&child);
            self.cleanups.remove(&child);
            if let NodeInner::Signal(sig_idx) = self.nodes.remove(child) {
                self.signals.remove(sig_idx);
            }
        }

        self.nodes.cold_mut(node).child = None;
    }

    /// Cleanup a scope node
    pub fn purge_scope(&mut self, node: NodeIdx) {
        self.purge_child(node);

        let hot = self.nodes.hot_mut(node);
        hot.deps_tail = None;
        hot.flags = ReactiveFlags::NONE;
        self.purge_deps(node, false);

        let subs = self.nodes.hot(node).subs;
        if let Some(subs) = subs {
            self.unlink(subs);
        }
    }

    /// Remove all links from a node (idempotent)
    pub fn purge_node(&mut self, node: NodeIdx) {
        // Purge all dependency links (to avoid accessing removed child nodes later)
        self.purge_deps(node, true);

        // Purge all subscriber links (links FROM other nodes TO this node)
        // This is critical to prevent accessing already-deleted nodes during unlink()
        self.purge_subs(node);
    }

    /// Fully dispose a node (cleanup and remove)
    pub fn dispose_scope(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        let Some(idx) = this.borrow().nodes.resolve(node) else {
            return;
        };
        Self::cleanup_scope(this, idx);
        let mut sys = this.borrow_mut();
        // Re-check in case a cleanup callback already disposed this scope.
        let Some(idx) = sys.nodes.resolve(node) else {
            return;
        };
        sys.purge_scope(idx);
        sys.unlink_child(idx);
        sys.contexts.remove(&idx);
        sys.cleanups.remove(&idx);
        if let NodeInner::Signal(sig_idx) = sys.nodes.remove(idx) {
            sys.signals.remove(sig_idx);
        }
    }

    pub fn cleanup(this: &ReactiveSystemRef<Self>) {
        let node = this.borrow().root;
        Self::cleanup_scope(this, node);
        let mut sys = this.borrow_mut();
        sys.purge_scope(node);
        sys.unlink_child(node);
    }
}

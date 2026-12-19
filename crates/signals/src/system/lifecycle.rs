use crate::system::ReactiveSystemRef;
use crate::{
    flags::ReactiveFlags,
    types::{NodeInner, NodeKey},
};

impl super::ReactiveSystem {
    /// Link a child node to its parent's children list
    pub fn link_child(&mut self, child: NodeKey) {
        let parent = match self.nodes[child].parent {
            Some(p) => p,
            None => return, // Root node has no parent to link to
        };

        // Add to parent's children linked list (insert at head)
        let head = self.nodes[parent].child;
        if let Some(head) = head {
            self.nodes[head].prev = Some(child);
        }
        self.nodes[child].next = head;
        self.nodes[child].prev = None;
        self.nodes[parent].child = Some(child);
    }

    /// Unlink a child node from its parent's children list
    pub fn unlink_child(&mut self, child: NodeKey) {
        let parent = self.nodes[child].parent;
        let prev = self.nodes[child].prev;
        let next = self.nodes[child].next;

        if let Some(prev) = prev {
            self.nodes[prev].next = next;
        }
        if let Some(next) = next {
            self.nodes[next].prev = prev;
        }

        if let Some(parent) = parent {
            if self.nodes[parent].child == Some(child) {
                self.nodes[parent].child = next;
            }
        }

        self.nodes[child].prev = None;
        self.nodes[child].next = None;
    }

    /// Update a computed node and return whether it changed
    #[inline]
    pub fn update_computed(this: &ReactiveSystemRef<Self>, node: NodeKey) -> bool {
        Self::update_computed_with_reset(this, node, true)
    }

    #[inline]
    pub fn update_computed_inner(this: &ReactiveSystemRef<Self>, node: NodeKey) -> bool {
        Self::update_computed_with_reset(this, node, false)
    }

    fn update_computed_with_reset(
        this: &ReactiveSystemRef<Self>,
        node: NodeKey,
        reset_tail: bool,
    ) -> bool {
        let (prev_sub, mut taken) = {
            let mut sys = this.borrow_mut();
            sys.cycle += 1;
            let prev_sub = sys.set_active_sub(Some(node));
            let mut taken = None;
            if let Some(n) = sys.nodes.get_mut(node) {
                // RECURSED_CHECK at entry means an update of this node is
                // already in flight (its getter is on the stack): a cycle.
                if n.flags.contains(ReactiveFlags::RECURSED_CHECK) {
                    panic!("Computed re-entered recursively");
                }
                if reset_tail {
                    n.deps_tail = None;
                }
                n.flags = ReactiveFlags::MUTABLE | ReactiveFlags::RECURSED_CHECK;
                // Swap the getter storage out so the call below runs with no
                // system borrow held (user code may re-enter freely). While
                // the getter runs, inner is None: a recursive read of this
                // computed panics ("Node is not a Computed") instead of
                // aliasing the in-flight update.
                taken = n.take_computed();
            }
            (prev_sub, taken)
        };

        let dirty = match &mut taken {
            Some(inner) => inner.update(),
            None => false,
        };

        {
            let mut sys = this.borrow_mut();
            sys.active_sub.set(prev_sub);
            let purge_start = if let Some(n) = sys.nodes.get_mut(node) {
                if let Some(inner) = taken {
                    n.inner = NodeInner::Computed(inner);
                }
                n.flags.remove(ReactiveFlags::RECURSED_CHECK);
                let deps = n.deps;
                let deps_tail = n.deps_tail;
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
    pub fn update_signal(&mut self, s: NodeKey) {
        self.nodes[s].flags = ReactiveFlags::MUTABLE;
    }

    /// Update a node (computed or signal) and return whether it changed
    #[inline]
    pub fn update(this: &ReactiveSystemRef<Self>, node: NodeKey) -> bool {
        if this.borrow().nodes[node].deps_tail.is_some() {
            Self::update_computed(this, node)
        } else {
            this.borrow_mut().update_signal(node);
            true
        }
    }

    pub fn cleanup_scope(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        let mut current = this.borrow().nodes[node].child;
        while let Some(child) = current {
            current = this.borrow().nodes[child].next;
            if match this.borrow().nodes[child].inner {
                NodeInner::Effect(_) | NodeInner::None => true,
                _ => false,
            } {
                Self::cleanup_scope(this, child)
            }
        }
        if let Some(cleanups) = { this.borrow_mut().cleanups.remove(node) } {
            let prev_sub = this.borrow().set_active_sub(None);
            for cleanup in cleanups.into_iter().rev() {
                cleanup();
            }
            this.borrow().active_sub.set(prev_sub);
        }
    }

    /// Cleanup children of a node
    pub fn purge_child(&mut self, node: NodeKey) {
        let mut current = self.nodes[node].child;
        while let Some(child) = current {
            current = self.nodes[child].next;

            match self.nodes[child].inner {
                NodeInner::Effect(_) | NodeInner::None => {
                    self.purge_scope(child);
                }
                NodeInner::Computed(_) | NodeInner::Signal(_) => {
                    self.purge_node(child);
                }
            }

            self.nodes.remove(child);
        }

        self.nodes[node].child = None;
    }

    /// Cleanup an scope node
    pub fn purge_scope(&mut self, node: NodeKey) {
        self.purge_child(node);

        self.nodes[node].deps_tail = None;
        self.nodes[node].flags = ReactiveFlags::NONE;
        self.purge_deps(node, false);

        let subs = self.nodes[node].subs;
        if let Some(subs) = subs {
            let _ = self.unlink(subs);
        }
    }

    /// Remove all links from a node (idempotent)
    pub fn purge_node(&mut self, node: NodeKey) {
        // Purge all dependency links (to avoid accessing removed child nodes later)
        self.purge_deps(node, true);

        // Purge all subscriber links (links FROM other nodes TO this node)
        // This is critical to prevent accessing already-deleted nodes during unlink()
        self.purge_subs(node);
    }

    /// Fully dispose a node (cleanup and remove)
    pub fn dispose_scope(this: &ReactiveSystemRef<Self>, node: NodeKey) {
        if !this.borrow().nodes.contains_key(node) {
            return;
        }
        Self::cleanup_scope(this, node);
        this.borrow_mut().purge_scope(node);
        this.borrow_mut().unlink_child(node);
        this.borrow_mut().contexts.remove(node);
        this.borrow_mut().nodes.remove(node);
    }

    pub fn cleanup(this: &ReactiveSystemRef<Self>) {
        let node = this.borrow().root;
        Self::cleanup_scope(this, node);
        this.borrow_mut().purge_scope(node);
        this.borrow_mut().unlink_child(node);
    }
}

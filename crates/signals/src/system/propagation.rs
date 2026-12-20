use crate::{
    system::ReactiveSystemRef,
    types::{Link, LinkKey, NodeIdx, ReactiveFlags},
};

impl super::ReactiveSystem {
    /// Notify effects that need to run
    pub fn notify(&mut self, effect: NodeIdx) {
        let mut effect = effect;
        let mut insert_index = self.queued_length;
        let mut first_inserted_index = insert_index;

        loop {
            // Clear WATCHING while queued so duplicate notifications within the
            // same batch/flush cannot push the same effect a second time
            // (matches upstream `alien-signals`). `run()` and `flush()`'s unwind
            // guard restore WATCHING.
            self.nodes
                .hot_mut(effect)
                .flags
                .remove(ReactiveFlags::WATCHING);
            let effect_key = self.nodes.key_of(effect);
            if insert_index >= self.queued.len() {
                self.queued.push(effect_key);
            } else {
                self.queued[insert_index] = effect_key;
            }
            insert_index += 1;
            let subs = self.nodes.hot(effect).subs;
            let Some(subs) = subs else {
                break;
            };
            effect = self.links[subs].sub;
            if !(self.nodes.hot(effect).flags.contains(ReactiveFlags::WATCHING)) {
                break;
            }
        }

        self.queued_length = insert_index;
        while first_inserted_index < {
            insert_index -= 1;
            insert_index
        } {
            self.queued.swap(first_inserted_index, insert_index);
            first_inserted_index += 1;
        }
    }

    /// Handle node that is no longer watched
    pub fn unwatched(&mut self, node: NodeIdx) {
        let hot = *self.nodes.hot(node);
        if !(hot.flags.contains(ReactiveFlags::MUTABLE)) {
            let mut bag = crate::system::DropBag::default();
            self.purge_scope(node, &mut bag);
        } else if hot.deps_tail.is_some() {
            let hot_mut = self.nodes.hot_mut(node);
            hot_mut.deps_tail = None;
            hot_mut.flags = ReactiveFlags::MUTABLE | ReactiveFlags::DIRTY;
            self.purge_deps(node, false);
        }
    }

    /// Propagate changes through subscribers
    pub fn propagate(&mut self, link: LinkKey, inner_write: bool) {
        let mut link = link;
        let mut next = self.links[link].next_sub;
        self.stack.clear();
        'top: loop {
            let sub_idx = self.links[link].sub;
            let sub = self.nodes.hot_mut(sub_idx);
            let mut flags = sub.flags;

            if !(flags.intersects(
                ReactiveFlags::RECURSED_CHECK
                    | ReactiveFlags::RECURSED
                    | ReactiveFlags::DIRTY
                    | ReactiveFlags::PENDING,
            )) {
                sub.flags = if inner_write {
                    flags | ReactiveFlags::PENDING | ReactiveFlags::RECURSED
                } else {
                    flags | ReactiveFlags::PENDING
                };
            } else if !(flags.intersects(
                ReactiveFlags::RECURSED_CHECK | ReactiveFlags::RECURSED,
            )) {
                flags = ReactiveFlags::NONE;
            } else if !(flags.contains(ReactiveFlags::RECURSED_CHECK)) {
                sub.flags = (flags & (!ReactiveFlags::RECURSED)) | ReactiveFlags::PENDING;
            } else if !(flags.intersects(ReactiveFlags::DIRTY | ReactiveFlags::PENDING))
                && self.is_valid_link(link, sub_idx)
            {
                self.nodes.hot_mut(sub_idx).flags =
                    flags | (ReactiveFlags::RECURSED | ReactiveFlags::PENDING);
                flags &= ReactiveFlags::MUTABLE;
            } else {
                flags = ReactiveFlags::NONE;
            }

            if flags.contains(ReactiveFlags::WATCHING) {
                self.notify(sub_idx);
            }

            if flags.contains(ReactiveFlags::MUTABLE) {
                let subs = self.nodes.hot(sub_idx).subs;
                if let Some(subs) = subs {
                    let next_sub = self.links[subs].next_sub;
                    link = subs;
                    if let Some(next_sub_val) = next_sub {
                        if let Some(next) = next {
                            self.stack.push(next);
                        }
                        next = Some(next_sub_val);
                    }
                    continue 'top;
                }
            }

            if let Some(next_sub) = next {
                link = next_sub;
                next = self.links[link].next_sub;
                continue 'top;
            }

            if let Some(l) = self.stack.pop() {
                link = l;
                next = self.links[link].next_sub;
                continue 'top;
            }

            break;
        }
    }

    /// Check if a node is dirty and needs updating
    pub fn check_dirty(this: &ReactiveSystemRef<Self>, mut link: LinkKey, mut sub: NodeIdx) -> bool {
        // Take the reusable check_stack out of `ReactiveSystem` so re-entrant
        // `check_dirty` or `propagate` inside user getters can never clobber
        // our traversal frames, while keeping zero heap allocations on the
        // non-reentrant hot path.
        struct CheckStackGuard<'a> {
            this: &'a ReactiveSystemRef<super::ReactiveSystem>,
            stack: Vec<LinkKey>,
        }
        impl Drop for CheckStackGuard<'_> {
            #[inline(always)]
            fn drop(&mut self) {
                self.stack.clear();
                let mut sys = self.this.borrow_mut();
                if self.stack.capacity() > sys.check_stack.capacity() {
                    sys.check_stack = std::mem::take(&mut self.stack);
                }
            }
        }

        let mut stack_guard = CheckStackGuard {
            this,
            stack: {
                let mut sys = this.borrow_mut();
                let mut s = std::mem::take(&mut sys.check_stack);
                s.clear();
                s
            },
        };
        let stack = &mut stack_guard.stack;

        let mut check_depth = 0usize;
        let mut dirty = false;

        'top: loop {
            // Read phase: validate link and sub liveness on every step because
            // previous iterations may have executed user getters.
            let (dep, dep_flags, sub_dirty, mut next_dep) = {
                let sys = this.borrow();
                if !sys.nodes.is_alive(sub) {
                    return false;
                }
                let Some(l) = sys.links.get(link) else {
                    return dirty;
                };
                let dep = l.dep_idx();
                if !sys.nodes.is_alive(dep) {
                    return dirty;
                }
                (
                    dep,
                    sys.nodes.hot(dep).flags,
                    sys.nodes.hot(sub).flags.contains(ReactiveFlags::DIRTY),
                    l.next_dep,
                )
            };

            if sub_dirty {
                dirty = true;
            } else if dep_flags.contains(ReactiveFlags::MUTABLE | ReactiveFlags::DIRTY) {
                // update() runs the dep's getter (user code) — no borrow held.
                if Self::update(this, dep) {
                    let mut sys = this.borrow_mut();
                    if sys.nodes.is_alive(dep) {
                        if let Some(subs) = sys.nodes.hot(dep).subs {
                            if sys.links[subs].next_sub.is_some() {
                                sys.shallow_propagate(subs);
                            }
                        }
                    }
                    dirty = true;
                } else {
                    // The getter ran: the dep chain may have been re-linked or unlinked,
                    // so refresh next_dep safely.
                    next_dep = this.borrow().links.get(link).and_then(|l| l.next_dep);
                }
            } else if dep_flags.contains(ReactiveFlags::MUTABLE | ReactiveFlags::PENDING) {
                let child_deps = {
                    let mut sys = this.borrow_mut();
                    if let Some(d) = sys.nodes.hot(dep).deps {
                        stack.push(link);
                        Some(d)
                    } else {
                        // Dependency lost all its deps while PENDING (e.g. its
                        // only dep was disposed); clear PENDING cleanly.
                        sys.nodes.hot_mut(dep).flags.remove(ReactiveFlags::PENDING);
                        None
                    }
                };
                if let Some(d) = child_deps {
                    link = d;
                    sub = dep;
                    check_depth += 1;
                    continue 'top;
                }
            }

            if !dirty {
                if let Some(next_dep) = next_dep {
                    link = next_dep;
                    continue 'top;
                }
            }

            while check_depth > 0 {
                check_depth -= 1;
                link = stack.pop().unwrap();

                if dirty {
                    // update() runs the sub's getter (user code) — no borrow held.
                    if Self::update(this, sub) {
                        let mut sys = this.borrow_mut();
                        if sys.nodes.is_alive(sub) {
                            if let Some(first_sub) = sys.nodes.hot(sub).subs {
                                if sys.links[first_sub].next_sub.is_some() {
                                    sys.shallow_propagate(first_sub);
                                }
                            }
                        }
                        let Some(l) = sys.links.get(link) else {
                            return true;
                        };
                        sub = l.sub;
                        continue;
                    }
                    dirty = false;
                } else {
                    let mut sys = this.borrow_mut();
                    if sys.nodes.is_alive(sub) {
                        sys.nodes
                            .hot_mut(sub)
                            .flags
                            .remove(ReactiveFlags::PENDING);
                    }
                }

                let (next_sub, next_dep) = {
                    let sys = this.borrow();
                    let Some(l) = sys.links.get(link) else {
                        return dirty;
                    };
                    (l.sub, l.next_dep)
                };
                sub = next_sub;
                if let Some(next_dep) = next_dep {
                    link = next_dep;
                    continue 'top;
                }
            }

            return dirty;
        }
    }

    /// Shallow propagation (mark dirty without full update)
    pub fn shallow_propagate(&mut self, link: LinkKey) {
        let mut link = link;
        loop {
            let Link { sub, next_sub, .. } = self.links[link];
            let sub_hot = self.nodes.hot_mut(sub);
            let flags = sub_hot.flags;
            if (flags & (ReactiveFlags::PENDING | ReactiveFlags::DIRTY)) == ReactiveFlags::PENDING {
                sub_hot.flags = flags | ReactiveFlags::DIRTY;
                if (flags & (ReactiveFlags::WATCHING | ReactiveFlags::RECURSED_CHECK))
                    == ReactiveFlags::WATCHING
                {
                    self.notify(sub);
                }
            }
            if let Some(next_sub) = next_sub {
                link = next_sub;
            } else {
                break;
            }
        }
    }

    /// Check if a link is still valid
    pub fn is_valid_link(&self, check_link: LinkKey, sub: NodeIdx) -> bool {
        let mut link = self.nodes.hot(sub).deps_tail;
        while let Some(link_key) = link {
            if link_key == check_link {
                return true;
            }
            link = self.links[link_key].prev_dep;
        }
        false
    }
}

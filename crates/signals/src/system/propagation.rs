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
            self.purge_scope(node);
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
            } else if !(flags.contains(ReactiveFlags::DIRTY | ReactiveFlags::PENDING))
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
        let mut check_depth = 0;
        let mut dirty = false;
        this.borrow_mut().stack.clear();
        'top: loop {
            // Read phase: one guard covers this step's reads, including
            // next_dep. next_dep stays valid only while no getter has run
            // since it was read; the MUTABLE|DIRTY branch may run one and
            // must re-read it.
            let (dep, dep_flags, sub_dirty, mut next_dep) = {
                let sys = this.borrow();
                let l = &sys.links[link];
                let dep = l.dep_idx();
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
                    let subs = sys.nodes.hot(dep).subs.unwrap();
                    if sys.links[subs].next_sub.is_some() {
                        sys.shallow_propagate(subs);
                    }
                    dirty = true;
                } else {
                    // The getter ran: the dep chain may have been re-linked,
                    // so refresh next_dep instead of using the stale read.
                    next_dep = this.borrow().links[link].next_dep;
                }
            } else if dep_flags.contains(ReactiveFlags::MUTABLE | ReactiveFlags::PENDING) {
                link = {
                    let mut sys = this.borrow_mut();
                    let l = &sys.links[link];
                    if l.next_sub.is_some() || l.prev_sub.is_some() {
                        sys.stack.push(link);
                    }
                    sys.nodes.hot(dep).deps.unwrap()
                };
                sub = dep;
                check_depth += 1;
                continue 'top;
            }

            if !dirty {
                if let Some(next_dep) = next_dep {
                    link = next_dep;
                    continue 'top;
                }
            }

            while check_depth > 0 {
                check_depth -= 1;
                let (first_sub, has_multiple_subs, next_link) = {
                    let mut sys = this.borrow_mut();
                    let first_sub = sys.nodes.hot(sub).subs.unwrap();
                    let has_multiple_subs = sys.links[first_sub].next_sub.is_some();
                    let next_link = if has_multiple_subs {
                        sys.stack.pop().unwrap()
                    } else {
                        first_sub
                    };
                    (first_sub, has_multiple_subs, next_link)
                };
                link = next_link;

                if dirty {
                    // update() runs the sub's getter (user code) — no borrow held.
                    if Self::update(this, sub) {
                        if has_multiple_subs {
                            this.borrow_mut().shallow_propagate(first_sub);
                        }
                        sub = this.borrow().links[link].sub;
                        continue;
                    }
                    dirty = false;
                } else {
                    this.borrow_mut()
                        .nodes
                        .hot_mut(sub)
                        .flags
                        .remove(ReactiveFlags::PENDING);
                }

                let (next_sub, next_dep) = {
                    let sys = this.borrow();
                    let l = &sys.links[link];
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

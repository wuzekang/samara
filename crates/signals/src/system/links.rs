use crate::types::{Link, LinkKey, NodeIdx};

impl super::ReactiveSystem {
    /// Remove all dependency links from a subscriber
    pub fn purge_deps(&mut self, sub: NodeIdx, purge_tail: bool) {
        loop {
            if !self.nodes.is_alive(sub) {
                return;
            }
            let hot = *self.nodes.hot(sub);
            let next = if purge_tail {
                hot.deps
            } else {
                hot.deps_tail
                    .and_then(|tail| self.links.get(tail))
                    .map(|l| l.next_dep)
                    .unwrap_or(hot.deps)
            };
            let Some(dep_key) = next else {
                break;
            };
            self.unlink(dep_key);
        }
    }

    /// Remove all subscriber links from a dependency
    #[inline]
    pub fn purge_subs(&mut self, dep: NodeIdx) {
        while self.nodes.is_alive(dep) {
            let Some(sub_key) = self.nodes.hot(dep).subs else {
                break;
            };
            self.unlink(sub_key);
        }
    }

    /// Create a link between a dependency and a subscriber
    #[inline]
    pub fn link(&mut self, dep: NodeIdx, sub: NodeIdx, version: u32) {
        let prev_dep = self.nodes.hot(sub).deps_tail;
        if let Some(prev_dep) = prev_dep
            && self.links[prev_dep].dep_idx() == dep
        {
            return;
        }
        let next_dep = if let Some(prev_dep) = prev_dep {
            self.links[prev_dep].next_dep
        } else {
            self.nodes.hot(sub).deps
        };
        if let Some(next_dep) = next_dep
            && self.links[next_dep].dep_idx() == dep
        {
            self.links[next_dep].version = version;
            self.nodes.hot_mut(sub).deps_tail = Some(next_dep);
            return;
        }
        let prev_sub = self.nodes.hot(dep).subs_tail;
        if let Some(prev_sub) = prev_sub
            && self.links[prev_sub].version == version
            && self.links[prev_sub].sub == sub
        {
            return;
        }

        let new_link = self.links.insert(Link {
            version,
            dep: Some(dep),
            sub,
            prev_dep,
            next_dep,
            prev_sub,
            next_sub: None,
        });

        self.nodes.hot_mut(sub).deps_tail = Some(new_link);
        self.nodes.hot_mut(dep).subs_tail = Some(new_link);

        if let Some(next_dep) = next_dep {
            self.links[next_dep].prev_dep = Some(new_link);
        }
        if let Some(prev_dep) = prev_dep {
            self.links[prev_dep].next_dep = Some(new_link);
        } else {
            self.nodes.hot_mut(sub).deps = Some(new_link);
        }
        if let Some(prev_sub) = prev_sub {
            self.links[prev_sub].next_sub = Some(new_link);
        } else {
            self.nodes.hot_mut(dep).subs = Some(new_link);
        }
    }

    /// Core unlink logic: removes a link and updates all adjacent pointers
    pub fn unlink(&mut self, link: LinkKey) {
        let Self { nodes, links, .. } = self;
        let Some(Link {
            dep,
            sub,
            prev_sub,
            next_sub,
            prev_dep,
            next_dep,
            ..
        }) = links.remove(link)
        else {
            return;
        };
        let dep = dep.unwrap();

        // Update dep list in subscriber node.
        // Note: during an active effect/computed run, `deps_tail` may sit in
        // the middle of the dep list (`next_dep.is_some()`). Update `deps_tail`
        // if and only if it pointed to the link being removed — otherwise it
        // would either dangle (when `link == deps_tail` and `next_dep.is_some()`)
        // or skip unvisited intermediate links (when `next_dep.is_none()` and
        // `link != deps_tail`).
        if let Some(next_dep) = next_dep {
            links[next_dep].prev_dep = prev_dep;
        }
        if nodes.hot(sub).deps_tail == Some(link) {
            nodes.hot_mut(sub).deps_tail = prev_dep;
        }

        if let Some(prev_dep) = prev_dep {
            links[prev_dep].next_dep = next_dep;
        } else {
            nodes.hot_mut(sub).deps = next_dep;
        }

        // Update sub list in dependency node
        if let Some(next_sub) = next_sub {
            links[next_sub].prev_sub = prev_sub;
        } else {
            nodes.hot_mut(dep).subs_tail = prev_sub;
        }

        if let Some(prev_sub) = prev_sub {
            links[prev_sub].next_sub = next_sub;
        } else {
            nodes.hot_mut(dep).subs = next_sub;
            if next_sub.is_none() {
                self.unwatched(dep);
            }
        }
    }
}

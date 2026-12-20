use std::num::NonZeroU32;

#[cfg(feature = "serde")]
use serde::ser::SerializeSeq;
#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

use super::LinkKey;
use crate::flags::ReactiveFlags;
#[cfg(feature = "serde")]
use crate::types::serialize_location;
use crate::types::{ComputedOps, EffectNode, Location, NodeInner};

/// Compact 32-bit internal node index (1-based so `Option<NodeIdx>` is 4 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize))]
pub struct NodeIdx(NonZeroU32);

impl NodeIdx {
    #[inline(always)]
    fn from_index(idx: usize) -> Self {
        debug_assert!(idx < u32::MAX as usize);
        // SAFETY: idx + 1 is in 1..=u32::MAX
        Self(unsafe { NonZeroU32::new_unchecked((idx as u32) + 1) })
    }

    #[inline(always)]
    pub(crate) fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

/// Generational 64-bit handle identifying a node in the thread-local graph.
///
/// The `idx` gives O(1) array indexing while `gen` (always odd for live nodes,
/// 0 for null/default) catches use-after-dispose and slot reuse (ABA).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize))]
pub struct NodeKey {
    idx: NodeIdx,
    r#gen: u32,
}

impl Default for NodeKey {
    fn default() -> Self {
        Self {
            idx: NodeIdx::from_index(0),
            r#gen: 0,
        }
    }
}

/// Hot propagation & topology fields (20 bytes/node — 6x denser than the old
/// 120-byte monolithic `ReactiveNode`).
///
/// `read_borrows` fits in the 3 bytes of trailing alignment padding after `flags`
/// (`size_of::<NodeHot>() == 20`), giving `Computed` O(1) L1-hot borrow checking
/// with zero memory overhead.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(Serialize))]
#[repr(C)]
pub struct NodeHot {
    pub deps: Option<LinkKey>,
    pub deps_tail: Option<LinkKey>,
    pub subs: Option<LinkKey>,
    pub subs_tail: Option<LinkKey>,
    pub flags: ReactiveFlags,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub read_borrows: u16,
}

impl NodeHot {
    const EMPTY: Self = Self {
        deps: None,
        deps_tail: None,
        subs: None,
        subs_tail: None,
        flags: ReactiveFlags::NONE,
        read_borrows: 0,
    };
}

/// Cold scope-tree and debug-caller fields (untouched during propagation).
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(Serialize))]
pub struct NodeCold {
    pub parent: Option<NodeIdx>,
    pub child: Option<NodeIdx>,
    pub next: Option<NodeIdx>,
    pub prev: Option<NodeIdx>,
    #[cfg_attr(feature = "serde", serde(serialize_with = "serialize_location"))]
    pub caller: Location,
}

/// SoA node storage splitting hot topology (`NodeHot`), payloads (`NodeInner`),
/// cold ownership tree (`NodeCold`), and generational tags (`u32`).
#[derive(Default)]
pub struct NodeStore {
    pub hot: Vec<NodeHot>,
    pub inners: Vec<NodeInner>,
    pub cold: Vec<NodeCold>,
    gens: Vec<u32>,
    free: Vec<NodeIdx>,
    len: usize,
}

impl NodeStore {
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Insert a new node and return its internal index and external key.
    #[inline]
    pub fn insert(
        &mut self,
        inner: NodeInner,
        flags: ReactiveFlags,
        parent: Option<NodeIdx>,
        caller: Location,
    ) -> (NodeIdx, NodeKey) {
        self.len += 1;
        let hot = NodeHot {
            flags,
            ..NodeHot::EMPTY
        };
        let cold = NodeCold {
            parent,
            child: None,
            next: None,
            prev: None,
            caller,
        };

        if let Some(idx) = self.free.pop() {
            let i = idx.index();
            // Advance even (dead) generation to next odd (live) generation.
            let next_gen = self.gens[i].wrapping_add(1) | 1;
            self.gens[i] = next_gen;
            self.hot[i] = hot;
            self.inners[i] = inner;
            self.cold[i] = cold;
            (idx, NodeKey { idx, r#gen: next_gen })
        } else {
            let idx = NodeIdx::from_index(self.hot.len());
            self.hot.push(hot);
            self.inners.push(inner);
            self.cold.push(cold);
            self.gens.push(1);
            (idx, NodeKey { idx, r#gen: 1 })
        }
    }

    /// Validate an external `NodeKey` and resolve it to its internal `NodeIdx`.
    #[inline(always)]
    pub fn resolve(&self, key: NodeKey) -> Option<NodeIdx> {
        let i = key.idx.index();
        if i < self.gens.len() {
            let g = unsafe { *self.gens.get_unchecked(i) };
            if (g & 1 == 1) && g == key.r#gen {
                return Some(key.idx);
            }
        }
        None
    }

    #[inline(always)]
    pub fn contains_key(&self, key: NodeKey) -> bool {
        self.resolve(key).is_some()
    }

    /// Construct the external `NodeKey` for a known-live internal `NodeIdx`.
    #[inline(always)]
    pub fn key_of(&self, idx: NodeIdx) -> NodeKey {
        let i = idx.index();
        debug_assert!(self.gens[i] & 1 == 1, "key_of on dead NodeIdx");
        NodeKey {
            idx,
            r#gen: unsafe { *self.gens.get_unchecked(i) },
        }
    }

    #[inline(always)]
    pub fn is_alive(&self, idx: NodeIdx) -> bool {
        let i = idx.index();
        i < self.gens.len() && (unsafe { *self.gens.get_unchecked(i) } & 1 == 1)
    }

    #[inline]
    pub fn remove(&mut self, idx: NodeIdx) -> NodeInner {
        let i = idx.index();
        debug_assert!(self.gens[i] & 1 == 1, "double remove on NodeIdx");
        // Advance odd (live) generation to even (dead).
        self.gens[i] = self.gens[i].wrapping_add(1);
        self.hot[i] = NodeHot::EMPTY;
        let old_inner = std::mem::replace(&mut self.inners[i], NodeInner::None);
        self.cold[i].parent = None;
        self.cold[i].child = None;
        self.cold[i].next = None;
        self.cold[i].prev = None;
        self.free.push(idx);
        self.len -= 1;
        old_inner
    }

    #[inline(always)]
    pub fn hot(&self, idx: NodeIdx) -> &NodeHot {
        let i = idx.index();
        debug_assert!(self.gens[i] & 1 == 1, "stale NodeIdx in hot()");
        unsafe { self.hot.get_unchecked(i) }
    }

    #[inline(always)]
    pub fn hot_mut(&mut self, idx: NodeIdx) -> &mut NodeHot {
        let i = idx.index();
        debug_assert!(self.gens[i] & 1 == 1, "stale NodeIdx in hot_mut()");
        unsafe { self.hot.get_unchecked_mut(i) }
    }

    #[inline(always)]
    pub fn inner(&self, idx: NodeIdx) -> &NodeInner {
        let i = idx.index();
        debug_assert!(self.gens[i] & 1 == 1, "stale NodeIdx in inner()");
        unsafe { self.inners.get_unchecked(i) }
    }

    #[inline(always)]
    pub fn inner_mut(&mut self, idx: NodeIdx) -> &mut NodeInner {
        let i = idx.index();
        debug_assert!(self.gens[i] & 1 == 1, "stale NodeIdx in inner_mut()");
        unsafe { self.inners.get_unchecked_mut(i) }
    }

    #[inline(always)]
    pub fn cold(&self, idx: NodeIdx) -> &NodeCold {
        let i = idx.index();
        debug_assert!(self.gens[i] & 1 == 1, "stale NodeIdx in cold()");
        unsafe { self.cold.get_unchecked(i) }
    }

    #[inline(always)]
    pub fn cold_mut(&mut self, idx: NodeIdx) -> &mut NodeCold {
        let i = idx.index();
        debug_assert!(self.gens[i] & 1 == 1, "stale NodeIdx in cold_mut()");
        unsafe { self.cold.get_unchecked_mut(i) }
    }

    /// Swap the effect closure out, leaving `NodeInner::None` in its place.
    #[inline]
    pub fn take_effect(&mut self, idx: NodeIdx) -> Option<Box<dyn FnMut()>> {
        match std::mem::replace(self.inner_mut(idx), NodeInner::None) {
            NodeInner::Effect(EffectNode { effect }) => Some(effect),
            NodeInner::None => None,
            other => {
                *self.inner_mut(idx) = other;
                None
            }
        }
    }

    /// Swap the computed getter storage out, leaving `NodeInner::None`.
    #[inline]
    pub fn take_computed(&mut self, idx: NodeIdx) -> Option<Box<dyn ComputedOps>> {
        match std::mem::replace(self.inner_mut(idx), NodeInner::None) {
            NodeInner::Computed(inner) => Some(inner),
            other => {
                *self.inner_mut(idx) = other;
                None
            }
        }
    }
}

#[cfg(feature = "serde")]
#[derive(Serialize)]
struct SerializedNode<'a> {
    inner: &'a NodeInner,
    deps: Option<LinkKey>,
    deps_tail: Option<LinkKey>,
    subs: Option<LinkKey>,
    subs_tail: Option<LinkKey>,
    parent: Option<NodeIdx>,
    child: Option<NodeIdx>,
    next: Option<NodeIdx>,
    prev: Option<NodeIdx>,
    flags: ReactiveFlags,
    #[serde(serialize_with = "serialize_location")]
    caller: Location,
}

#[cfg(feature = "serde")]
impl Serialize for NodeStore {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut seq = serializer.serialize_seq(Some(self.len))?;
        for (i, &g) in self.gens.iter().enumerate() {
            if g & 1 == 1 {
                let idx = NodeIdx::from_index(i);
                let key = NodeKey { idx, r#gen: g };
                let hot = &self.hot[i];
                let cold = &self.cold[i];
                let snap = SerializedNode {
                    inner: &self.inners[i],
                    deps: hot.deps,
                    deps_tail: hot.deps_tail,
                    subs: hot.subs,
                    subs_tail: hot.subs_tail,
                    parent: cold.parent,
                    child: cold.child,
                    next: cold.next,
                    prev: cold.prev,
                    flags: hot.flags,
                    caller: cold.caller,
                };
                seq.serialize_element(&(key, snap))?;
            }
        }
        seq.end()
    }
}

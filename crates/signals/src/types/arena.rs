use std::cell::UnsafeCell;
use std::num::NonZeroU32;
use std::ops::{Index, IndexMut};

#[cfg(feature = "serde")]
use serde::ser::SerializeSeq;
#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

use crate::flags::ReactiveFlags;
#[cfg(feature = "serde")]
use crate::types::serialize_location;
use crate::types::{Location, NodeInner};

/// Compact 32-bit link index (1-based so `Option<LinkKey>` is 4 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(Serialize))]
pub struct LinkKey(NonZeroU32);

impl LinkKey {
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

/// Compact 32-bit signal payload index (4 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SignalIdx(NonZeroU32);

impl SignalIdx {
    #[inline(always)]
    fn from_index(idx: usize) -> Self {
        debug_assert!(idx < u32::MAX as usize);
        Self(unsafe { NonZeroU32::new_unchecked((idx as u32) + 1) })
    }

    #[inline(always)]
    pub(crate) fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }
}

const SIGNAL_CHUNK_SHIFT: usize = 6;
const SIGNAL_CHUNK_SIZE: usize = 1 << SIGNAL_CHUNK_SHIFT; // 64 signals per page
const SIGNAL_CHUNK_MASK: usize = SIGNAL_CHUNK_SIZE - 1;

/// Paged, address-stable arena for `SignalNode` payloads.
///
/// - Keeps `NodeInner` at 24 bytes so inline signal storage never bloats
///   `Memo`/`Effect` slots.
/// - Allocates in fixed-address 64-slot `Box` pages so creating new signals
///   never moves existing inline values (references returned by
///   `SignalReadGuard::deref` stay valid across arena growth).
/// - Wraps each slot in `UnsafeCell` so concurrent `SignalReadGuard` derefs
///   never create invalidating `&mut` borrows over sibling slots (Miri-clean).
#[derive(Default)]
pub struct SignalArena {
    chunks: Vec<Box<[UnsafeCell<Option<crate::types::SignalNode>>; SIGNAL_CHUNK_SIZE]>>,
    next_slot: usize,
    free: Vec<SignalIdx>,
}

impl SignalArena {
    #[inline]
    fn slot_ptr(&self, idx: SignalIdx) -> *mut Option<crate::types::SignalNode> {
        let i = idx.index();
        let chunk = i >> SIGNAL_CHUNK_SHIFT;
        let offset = i & SIGNAL_CHUNK_MASK;
        // SAFETY: `idx` was allocated by `insert` so `chunk < chunks.len()`.
        unsafe {
            self.chunks
                .get_unchecked(chunk)
                .get_unchecked(offset)
                .get()
        }
    }

    #[inline]
    pub fn insert(&mut self, node: crate::types::SignalNode) -> SignalIdx {
        if let Some(idx) = self.free.pop() {
            // SAFETY: slot is on the free list so no live handle/guard references it.
            unsafe {
                *self.slot_ptr(idx) = Some(node);
            }
            idx
        } else {
            let i = self.next_slot;
            let chunk = i >> SIGNAL_CHUNK_SHIFT;
            if chunk == self.chunks.len() {
                let page: Box<[UnsafeCell<Option<crate::types::SignalNode>>; SIGNAL_CHUNK_SIZE]> =
                    Box::new(std::array::from_fn(|_| UnsafeCell::new(None)));
                self.chunks.push(page);
            }
            self.next_slot = i + 1;
            let idx = SignalIdx::from_index(i);
            // SAFETY: fresh slot, no existing references.
            unsafe {
                *self.slot_ptr(idx) = Some(node);
            }
            idx
        }
    }

    #[inline]
    pub fn remove(&mut self, idx: SignalIdx) {
        let ptr = self.slot_ptr(idx);
        debug_assert!(unsafe { (*ptr).is_some() }, "double remove on SignalIdx");
        unsafe {
            *ptr = None;
        }
        self.free.push(idx);
    }

    /// Shared reference to a live signal slot (used by `SignalReadGuard` and
    /// read paths so multiple concurrent read guards never invalidate each other).
    #[inline(always)]
    pub fn get(&self, idx: SignalIdx) -> &crate::types::SignalNode {
        let ptr = self.slot_ptr(idx);
        debug_assert!(unsafe { (*ptr).is_some() }, "stale SignalIdx");
        unsafe { (*ptr).as_ref().unwrap_unchecked() }
    }

    /// Exclusive reference to a live signal slot. Callers must enforce
    /// single-writer discipline via `SignalNode::borrow_state`.
    #[inline(always)]
    pub fn get_mut(&self, idx: SignalIdx) -> &mut crate::types::SignalNode {
        let ptr = self.slot_ptr(idx);
        debug_assert!(unsafe { (*ptr).is_some() }, "stale SignalIdx");
        unsafe { (*ptr).as_mut().unwrap_unchecked() }
    }
}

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

/// Compact 28-byte dependency/subscriber edge.
///
/// `dep == None` marks a freed slot in `LinkArena`; every live link has
/// `dep == Some(NodeIdx)`.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(Serialize))]
#[repr(C)]
pub struct Link {
    pub version: u32,
    pub dep: Option<NodeIdx>,
    pub sub: NodeIdx,
    pub prev_sub: Option<LinkKey>,
    pub next_sub: Option<LinkKey>,
    pub prev_dep: Option<LinkKey>,
    pub next_dep: Option<LinkKey>,
}

impl Link {
    #[inline(always)]
    pub fn dep_idx(&self) -> NodeIdx {
        debug_assert!(self.dep.is_some(), "accessed freed link slot");
        // SAFETY: live links always have `dep == Some(_)`
        unsafe { self.dep.unwrap_unchecked() }
    }
}

/// Flat free-list arena for `Link`s (28-byte stride, no per-link generation).
#[derive(Default)]
pub struct LinkArena {
    slots: Vec<Link>,
    free: Vec<LinkKey>,
    len: usize,
}

impl LinkArena {
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn insert(&mut self, link: Link) -> LinkKey {
        debug_assert!(link.dep.is_some());
        self.len += 1;
        if let Some(key) = self.free.pop() {
            let idx = key.index();
            // SAFETY: keys in `free` were previously allocated in `slots`.
            unsafe {
                *self.slots.get_unchecked_mut(idx) = link;
            }
            key
        } else {
            let key = LinkKey::from_index(self.slots.len());
            self.slots.push(link);
            key
        }
    }

    #[inline]
    pub fn remove(&mut self, key: LinkKey) -> Option<Link> {
        let idx = key.index();
        let slot = self.slots.get_mut(idx)?;
        slot.dep?;
        let copy = *slot;
        slot.dep = None;
        self.free.push(key);
        self.len -= 1;
        Some(copy)
    }

    #[inline]
    pub fn get(&self, key: LinkKey) -> Option<&Link> {
        let slot = self.slots.get(key.index())?;
        if slot.dep.is_some() {
            Some(slot)
        } else {
            None
        }
    }
}

impl Index<LinkKey> for LinkArena {
    type Output = Link;

    #[inline(always)]
    fn index(&self, key: LinkKey) -> &Self::Output {
        let idx = key.index();
        debug_assert!(self.slots[idx].dep.is_some(), "stale LinkKey accessed");
        // SAFETY: internal graph links are kept valid by construction.
        unsafe { self.slots.get_unchecked(idx) }
    }
}

impl IndexMut<LinkKey> for LinkArena {
    #[inline(always)]
    fn index_mut(&mut self, key: LinkKey) -> &mut Self::Output {
        let idx = key.index();
        debug_assert!(self.slots[idx].dep.is_some(), "stale LinkKey accessed");
        // SAFETY: internal graph links are kept valid by construction.
        unsafe { self.slots.get_unchecked_mut(idx) }
    }
}

#[cfg(feature = "serde")]
impl Serialize for LinkArena {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut seq = serializer.serialize_seq(Some(self.len))?;
        for (i, link) in self.slots.iter().enumerate() {
            if link.dep.is_some() {
                seq.serialize_element(&(LinkKey::from_index(i), link))?;
            }
        }
        seq.end()
    }
}

/// Hot propagation & topology fields (20 bytes/node — 6x denser than the old
/// 120-byte monolithic `ReactiveNode`).
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "serde", derive(Serialize))]
#[repr(C)]
pub struct NodeHot {
    pub deps: Option<LinkKey>,
    pub deps_tail: Option<LinkKey>,
    pub subs: Option<LinkKey>,
    pub subs_tail: Option<LinkKey>,
    pub flags: ReactiveFlags,
}

impl NodeHot {
    const EMPTY: Self = Self {
        deps: None,
        deps_tail: None,
        subs: None,
        subs_tail: None,
        flags: ReactiveFlags::NONE,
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
pub struct NodeStore {
    pub hot: Vec<NodeHot>,
    pub inners: Vec<NodeInner>,
    pub cold: Vec<NodeCold>,
    gens: Vec<u32>,
    free: Vec<NodeIdx>,
    len: usize,
}

impl Default for NodeStore {
    fn default() -> Self {
        Self {
            hot: Vec::new(),
            inners: Vec::new(),
            cold: Vec::new(),
            gens: Vec::new(),
            free: Vec::new(),
            len: 0,
        }
    }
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
            deps: None,
            deps_tail: None,
            subs: None,
            subs_tail: None,
            flags,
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
        if i < self.gens.len() && unsafe { *self.gens.get_unchecked(i) } == key.r#gen {
            Some(key.idx)
        } else {
            None
        }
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
            NodeInner::Effect(crate::types::EffectNode { effect }) => Some(effect),
            NodeInner::None => None,
            other => {
                *self.inner_mut(idx) = other;
                None
            }
        }
    }

    /// Swap the computed getter storage out, leaving `NodeInner::None`.
    #[inline]
    pub fn take_computed(&mut self, idx: NodeIdx) -> Option<Box<dyn crate::types::ComputedOps>> {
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

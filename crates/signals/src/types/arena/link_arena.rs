use std::num::NonZeroU32;
use std::ops::{Index, IndexMut};

#[cfg(feature = "serde")]
use serde::ser::SerializeSeq;
#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};

use super::NodeIdx;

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

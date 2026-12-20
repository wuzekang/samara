use crate::Readable;
use crate::runtime::REACTIVE_SYSTEM;
use crate::types::{Local, Location, NodeKey, SignalIdx, caller};
use std::fmt::Debug;
use std::marker::PhantomData;
use std::ops::{AddAssign, Deref, DerefMut};

pub struct Signal<T> {
    node: NodeKey,
    _marker: PhantomData<T>,
    _local: Local,
}

impl<T> Debug for Signal<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Signal").field("node", &self.node).finish()
    }
}

impl<T> Clone for Signal<T> {
    fn clone(&self) -> Self {
        Self {
            node: self.node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }
}

impl<T> Copy for Signal<T> {}

impl AddAssign<i32> for Signal<i32> {
    #[inline]
    fn add_assign(&mut self, rhs: i32) {
        REACTIVE_SYSTEM.with(|ctx| ctx.signal_add_assign_i32(self.node, rhs));
    }
}

impl<T: 'static + Clone> Signal<T> {
    #[inline]
    pub fn get(&self) -> T {
        REACTIVE_SYSTEM.with(|ctx| ctx.signal_get_tracked::<T>(self.node))
    }

    #[inline]
    pub fn get_untracked(&self) -> T {
        REACTIVE_SYSTEM.with(|ctx| ctx.signal_get::<T>(self.node))
    }
}

impl<T: 'static> Signal<T> {
    #[track_caller]
    pub fn new(initial: T) -> Self {
        Self::new_at(initial, caller())
    }

    pub(crate) fn new_at(initial: T, caller: Location) -> Self {
        let node = REACTIVE_SYSTEM.with(move |ctx| ctx.signal_new(initial, caller));
        Self {
            node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }

    /// The raw node key identifying this signal.
    pub fn key(&self) -> NodeKey {
        self.node
    }

    /// Whether this signal's node is still alive (not disposed with its
    /// owning scope). Returns `false` if the thread-local runtime is already
    /// being torn down.
    pub fn exists(&self) -> bool {
        REACTIVE_SYSTEM
            .try_with(|ctx| ctx.node_exists(self.node))
            .unwrap_or(false)
    }

    #[inline]
    pub fn set(&self, value: T) {
        REACTIVE_SYSTEM.with(move |ctx| ctx.signal_set::<T>(self.node, value));
    }

    /// Overwrite the value WITHOUT notifying subscribers. Dependents keep
    /// stale results until something else invalidates them.
    #[inline]
    pub fn set_silent(&self, value: T) {
        REACTIVE_SYSTEM.with(move |ctx| ctx.signal_set_silent::<T>(self.node, value));
    }

    /// Location where this signal was created (`#[track_caller]` of
    /// [`signal`]).
    pub fn created_at(&self) -> Location {
        REACTIVE_SYSTEM.with(|ctx| ctx.node_caller(self.node))
    }

    pub fn track(&self) {
        REACTIVE_SYSTEM.with(|ctx| {
            // Track dependencies
            ctx.signal_track(self.node);
        });
    }

    pub fn peek(&self) -> SignalReadGuard<'_, T> {
        SignalReadGuard::new_untracked(self.node)
    }

    pub fn read(&self) -> SignalReadGuard<'_, T> {
        SignalReadGuard::new(self.node)
    }

    pub fn write(&self) -> SignalWriteGuard<'_, T> {
        SignalWriteGuard::new(self.node)
    }

    /// Run `f` with a shared reference to the current value, tracking this
    /// signal as a dependency of the active subscriber.
    pub fn with<O>(&self, f: impl FnOnce(&T) -> O) -> O {
        REACTIVE_SYSTEM.with(|ctx| ctx.signal_with(self.node, true, f))
    }

    /// Run `f` with a shared reference to the current value without tracking.
    pub fn with_untracked<O>(&self, f: impl FnOnce(&T) -> O) -> O {
        REACTIVE_SYSTEM.with(|ctx| ctx.signal_with(self.node, false, f))
    }

    pub fn update(&self, f: impl FnOnce(&mut T)) {
        REACTIVE_SYSTEM.with(|ctx| {
            ctx.signal_update(self.node, f);
        });
    }
}

impl<T: 'static> Readable for Signal<T> {
    type Value = T;

    #[inline]
    fn track(&self) {
        Signal::track(self);
    }

    #[inline]
    fn with<O>(&self, f: impl FnOnce(&Self::Value) -> O) -> O {
        Signal::with(self, f)
    }

    #[inline]
    fn with_untracked<O>(&self, f: impl FnOnce(&Self::Value) -> O) -> O {
        Signal::with_untracked(self, f)
    }

    #[inline]
    fn get(&self) -> Self::Value
    where
        Self::Value: Clone,
    {
        Signal::get(self)
    }

    #[inline]
    fn get_untracked(&self) -> Self::Value
    where
        Self::Value: Clone,
    {
        Signal::get_untracked(self)
    }
}

impl Signal<bool> {
    pub fn toggle(&self) {
        self.update(|value| *value = !*value);
    }
}

pub struct SignalWriteGuard<'a, T> {
    node: NodeKey,
    sig_idx: SignalIdx,
    _marker: PhantomData<&'a mut T>,
    _local: Local,
}

impl<T> SignalWriteGuard<'_, T> {
    pub fn new(node: NodeKey) -> Self {
        let sig_idx = REACTIVE_SYSTEM.with(|ctx| ctx.signal_borrow_write_check(node));
        Self {
            node,
            sig_idx,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }
}

impl<T> Drop for SignalWriteGuard<'_, T> {
    fn drop(&mut self) {
        let _ = REACTIVE_SYSTEM.try_with(move |ctx| {
            // Always release the write borrow (and drop any deferred SignalNode
            // if the owning scope was disposed while this guard was alive).
            ctx.signal_release_write_idx(self.sig_idx);
            if ctx.node_exists(self.node) {
                ctx.signal_notify(self.node);
            }
        });
    }
}

impl<T: 'static> Deref for SignalWriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        let value = REACTIVE_SYSTEM.with(|ctx| {
            if !ctx.node_exists(self.node) {
                panic!("Signal accessed after cleanup");
            }
            ctx.signal_value_ref_idx::<T>(self.sig_idx)
        });
        unsafe { &*value }
    }
}

impl<T: 'static> DerefMut for SignalWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let value = REACTIVE_SYSTEM.with(|ctx| {
            if !ctx.node_exists(self.node) {
                panic!("Signal accessed after cleanup");
            }
            ctx.signal_value_mut_idx::<T>(self.sig_idx)
        });
        unsafe { &mut *value }
    }
}

pub struct SignalReadGuard<'a, T> {
    node: NodeKey,
    sig_idx: SignalIdx,
    _marker: PhantomData<&'a T>,
    _local: Local,
}

impl<T> SignalReadGuard<'_, T> {
    pub fn new(node: NodeKey) -> Self {
        let sig_idx = REACTIVE_SYSTEM.with(|ctx| {
            let sig_idx = ctx.signal_borrow_read_check(node);
            ctx.signal_track(node);
            sig_idx
        });
        Self {
            node,
            sig_idx,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }

    /// Borrow-checks without registering a dependency: the guard form of
    /// [`Signal::peek`]. Reads through the returned guard do not subscribe
    /// the current effect to this signal.
    pub fn new_untracked(node: NodeKey) -> Self {
        let sig_idx = REACTIVE_SYSTEM.with(|ctx| ctx.signal_borrow_read_check(node));
        Self {
            node,
            sig_idx,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }
}

impl<T> Drop for SignalReadGuard<'_, T> {
    fn drop(&mut self) {
        let _ = REACTIVE_SYSTEM.try_with(move |ctx| {
            ctx.signal_release_read_idx(self.sig_idx);
        });
    }
}

impl<T: 'static> Deref for SignalReadGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        let value = REACTIVE_SYSTEM.with(|ctx| {
            if !ctx.node_exists(self.node) {
                panic!("Signal accessed after cleanup");
            }
            ctx.signal_value_ref_idx::<T>(self.sig_idx)
        });
        unsafe { &*value }
    }
}

#[track_caller]
pub fn signal<T: 'static>(initial: T) -> Signal<T> {
    Signal::new_at(initial, caller())
}

use crate::runtime::REACTIVE_SYSTEM;
use crate::types::{Local, Location, NodeKey, caller};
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
        f.debug_struct("Signal")
            .field("node", &self.node)
            .field("_marker", &self._marker)
            .field("_local", &self._local)
            .finish()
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
    fn add_assign(&mut self, rhs: i32) {
        self.update(|value| *value += rhs);
    }
}

impl<T: 'static + Clone> Signal<T> {
    pub fn get(&self) -> T {
        REACTIVE_SYSTEM.with(|ctx| ctx.signal_get_tracked::<T>(self.node))
    }

    pub fn get_untracked(&self) -> T {
        REACTIVE_SYSTEM.with(|ctx| ctx.signal_get::<T>(self.node))
    }
}

impl<T: 'static> Signal<T> {
    pub fn new(initial: T, caller: Location) -> Self {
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
    /// owning scope).
    pub fn exists(&self) -> bool {
        REACTIVE_SYSTEM.with(|ctx| ctx.node_exists(self.node))
    }

    pub fn set(&self, value: T) {
        REACTIVE_SYSTEM.with(move |ctx| ctx.signal_set::<T>(self.node, value));
    }

    /// Overwrite the value WITHOUT notifying subscribers. Dependents keep
    /// stale results until something else invalidates them.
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
        let node = self.node;
        REACTIVE_SYSTEM.with(|ctx| {
            // Check borrow but don't track dependencies
            ctx.signal_borrow_read_check(node);
        });
        SignalReadGuard {
            node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }

    pub fn read(&self) -> SignalReadGuard<'_, T> {
        SignalReadGuard::new(self.node)
    }

    pub fn write(&self) -> SignalWriteGuard<'_, T> {
        SignalWriteGuard::new(self.node)
    }

    pub fn with<O>(&self, f: impl FnOnce(&T) -> O) -> O {
        REACTIVE_SYSTEM.with(|ctx| ctx.signal_with(self.node, f))
    }

    pub fn update(&self, f: impl FnOnce(&mut T)) {
        REACTIVE_SYSTEM.with(|ctx| {
            ctx.signal_update(self.node, f);
        });
    }
}

impl Signal<bool> {
    pub fn toggle(&self) {
        self.update(|value| *value = !*value);
    }
}

pub struct SignalWriteGuard<'a, T> {
    node: NodeKey,
    _marker: PhantomData<&'a mut T>,
    _local: Local,
}

impl<T> SignalWriteGuard<'_, T> {
    pub fn new(node: NodeKey) -> Self {
        REACTIVE_SYSTEM.with(|ctx| {
            ctx.signal_borrow_write_check(node);
        });
        Self {
            node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }
}

impl<T> Drop for SignalWriteGuard<'_, T> {
    fn drop(&mut self) {
        REACTIVE_SYSTEM.with(move |ctx| {
            // The scope may have been disposed while this guard was alive;
            // the node and its borrow state are gone, nothing to release.
            if !ctx.node_exists(self.node) {
                return;
            }
            // Release borrow first, then notify subscribers
            ctx.signal_release_write(self.node);
            ctx.signal_notify(self.node);
        });
    }
}

impl<T: 'static> Deref for SignalWriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        let value = REACTIVE_SYSTEM.with(|ctx| ctx.signal_value_ref::<T>(self.node));
        unsafe { &*value }
    }
}

impl<T: 'static> DerefMut for SignalWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let value = REACTIVE_SYSTEM.with(|ctx| ctx.signal_value_mut::<T>(self.node));
        unsafe { &mut *value }
    }
}

pub struct SignalReadGuard<'a, T> {
    node: NodeKey,
    _marker: PhantomData<&'a T>,
    _local: Local,
}

impl<T> SignalReadGuard<'_, T> {
    pub fn new(node: NodeKey) -> Self {
        REACTIVE_SYSTEM.with(|ctx| {
            // Check borrow state
            ctx.signal_borrow_read_check(node);

            // Track dependencies
            ctx.signal_track(node);
        });
        Self {
            node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }

    /// Borrow-checks without registering a dependency: the guard form of
    /// [`Signal::peek`]. Reads through the returned guard do not subscribe
    /// the current effect to this signal.
    pub fn new_untracked(node: NodeKey) -> Self {
        REACTIVE_SYSTEM.with(|ctx| {
            ctx.signal_borrow_read_check(node);
        });
        Self {
            node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }
}

impl<T> Drop for SignalReadGuard<'_, T> {
    fn drop(&mut self) {
        REACTIVE_SYSTEM.with(move |ctx| {
            // The scope may have been disposed while this guard was alive.
            if !ctx.node_exists(self.node) {
                return;
            }
            ctx.signal_release_read(self.node);
        });
    }
}

impl<T: 'static> Deref for SignalReadGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        let value = REACTIVE_SYSTEM.with(|ctx| ctx.signal_value_ref::<T>(self.node));
        unsafe { &*value }
    }
}

#[track_caller]
pub fn signal<T: 'static>(initial: T) -> Signal<T> {
    Signal::new(initial, caller())
}

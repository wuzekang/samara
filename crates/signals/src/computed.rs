use crate::{
    NodeKey, Readable,
    runtime::REACTIVE_SYSTEM,
    types::{Local, Location, NodeInner, caller},
};
use std::{marker::PhantomData, ops::Deref};

pub struct Computed<T> {
    node: crate::types::NodeKey,
    _marker: std::marker::PhantomData<T>,
    _local: Local,
}

impl<T> std::fmt::Debug for Computed<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Computed").field("node", &self.node).finish()
    }
}

impl<T> Clone for Computed<T> {
    fn clone(&self) -> Self {
        Self {
            node: self.node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }
}

impl<T> Copy for Computed<T> {}

impl<T: 'static> Computed<T> {
    #[track_caller]
    pub fn new<F>(getter: F) -> Self
    where
        F: Fn(Option<T>) -> T + 'static,
    {
        Self::new_at(getter, caller())
    }

    pub(crate) fn new_at<F>(getter: F, caller: Location) -> Self
    where
        F: Fn(Option<T>) -> T + 'static,
    {
        let node = REACTIVE_SYSTEM.with(|ctx| ctx.computed_new(getter, caller));
        Self {
            node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }

    /// The raw node key identifying this computed.
    pub fn key(&self) -> NodeKey {
        self.node
    }

    /// Whether this computed's node is still alive (not disposed with its
    /// owning scope).
    pub fn exists(&self) -> bool {
        REACTIVE_SYSTEM.with(|ctx| ctx.node_exists(self.node))
    }

    /// Location where this computed was created (`#[track_caller]`).
    pub fn created_at(&self) -> Location {
        REACTIVE_SYSTEM.with(|ctx| ctx.node_caller(self.node))
    }

    pub fn track(&self) {
        REACTIVE_SYSTEM.with(|ctx| {
            ctx.computed_track(self.node);
        });
    }

    pub fn read(&self) -> ComputedRef<'_, T> {
        self.track();
        ComputedRef::new(self.node)
    }

    /// Read the current value without subscribing to it.
    ///
    /// Lazily evaluates the computed on first access and refreshes it if
    /// dirty; no dependency is recorded on the active subscriber.
    pub fn peek(&self) -> ComputedRef<'_, T> {
        REACTIVE_SYSTEM.with(|ctx| {
            ctx.computed_peek(self.node);
        });
        ComputedRef::new(self.node)
    }

    /// Run `f` with a shared reference to the current value, tracking this
    /// computed as a dependency of the active subscriber.
    pub fn with<O>(&self, f: impl FnOnce(&T) -> O) -> O {
        REACTIVE_SYSTEM.with(|ctx| ctx.computed_with(self.node, true, f))
    }

    /// Run `f` with a shared reference to the current value without tracking.
    pub fn with_untracked<O>(&self, f: impl FnOnce(&T) -> O) -> O {
        REACTIVE_SYSTEM.with(|ctx| ctx.computed_with(self.node, false, f))
    }
}

impl<T: 'static + Clone> Computed<T> {
    #[inline]
    pub fn get(&self) -> T {
        REACTIVE_SYSTEM.with(|ctx| ctx.computed_get(self.node))
    }

    /// Clone and return the current value without tracking.
    #[inline]
    pub fn get_untracked(&self) -> T {
        REACTIVE_SYSTEM.with(|ctx| ctx.computed_get_untracked(self.node))
    }
}

impl<T: PartialEq + 'static> Computed<T> {
    #[track_caller]
    pub fn memo<F>(getter: F) -> Self
    where
        F: Fn() -> T + 'static,
    {
        Self::memo_at(getter, caller())
    }

    pub(crate) fn memo_at<F>(getter: F, caller: Location) -> Self
    where
        F: Fn() -> T + 'static,
    {
        let node = REACTIVE_SYSTEM.with(move |ctx| ctx.computed_memo(getter, caller));
        Self {
            node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }
}

impl<T: 'static> Readable for Computed<T> {
    type Value = T;

    #[inline]
    fn track(&self) {
        Computed::track(self);
    }

    #[inline]
    fn with<O>(&self, f: impl FnOnce(&Self::Value) -> O) -> O {
        Computed::with(self, f)
    }

    #[inline]
    fn with_untracked<O>(&self, f: impl FnOnce(&Self::Value) -> O) -> O {
        Computed::with_untracked(self, f)
    }

    #[inline]
    fn get(&self) -> Self::Value
    where
        Self::Value: Clone,
    {
        Computed::get(self)
    }

    #[inline]
    fn get_untracked(&self) -> Self::Value
    where
        Self::Value: Clone,
    {
        Computed::get_untracked(self)
    }
}

#[track_caller]
pub fn memo<T, F>(getter: F) -> Computed<T>
where
    T: PartialEq + 'static,
    F: Fn() -> T + 'static,
{
    Computed::memo_at(getter, caller())
}

#[track_caller]
pub fn computed<T, F>(getter: F) -> Computed<T>
where
    T: 'static,
    F: Fn(Option<T>) -> T + 'static,
{
    Computed::new_at(getter, caller())
}

pub struct ComputedRef<'a, T> {
    node: NodeKey,
    _marker: PhantomData<&'a T>,
    _local: Local,
}

impl<T> ComputedRef<'_, T> {
    pub fn new(node: NodeKey) -> Self {
        Self {
            node,
            _marker: PhantomData,
            _local: PhantomData,
        }
    }
}

impl<T: 'static> Deref for ComputedRef<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        let value = REACTIVE_SYSTEM.with(|ctx| {
            let sys = ctx.inner.borrow();
            let idx = sys
                .nodes
                .resolve(self.node)
                .expect("Computed accessed after cleanup");
            if let NodeInner::Computed(inner) = sys.nodes.inner(idx) {
                let (ptr, ty) = inner.value_ptr();
                assert_eq!(ty, std::any::TypeId::of::<T>(), "Computed type mismatch");
                ptr as *const T
            } else {
                panic!("Node is not a Computed");
            }
        });
        unsafe { &*value }
    }
}

use crate::{
    NodeKey,
    runtime::REACTIVE_SYSTEM,
    types::{Local, Location, NodeInner, caller},
};
use std::{marker::PhantomData, ops::Deref};

pub struct Computed<T> {
    node: crate::types::NodeKey,
    _marker: std::marker::PhantomData<T>,
    _local: Local,
}

impl<T> Clone for Computed<T> {
    fn clone(&self) -> Self {
        Self {
            node: self.node.clone(),
            _marker: self._marker.clone(),
            _local: self._local.clone(),
        }
    }
}

impl<T> Copy for Computed<T> {}

impl<T: 'static> Computed<T> {
    pub fn new<F>(getter: F, caller: Location) -> Self
    where
        F: Fn(Option<T>) -> T + 'static,
    {
        let node = REACTIVE_SYSTEM.with(|ctx| ctx.computed_new(getter, caller));
        Self {
            node,
            _marker: std::marker::PhantomData,
            _local: PhantomData,
        }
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
}

impl<T: 'static + Clone> Computed<T> {
    pub fn get(&self) -> T {
        REACTIVE_SYSTEM.with(|ctx| ctx.computed_get(self.node))
    }
}

impl<T: PartialEq + 'static> Computed<T> {
    pub fn memo<F>(getter: F, caller: Location) -> Self
    where
        F: Fn() -> T + 'static,
    {
        let node = REACTIVE_SYSTEM.with(move |ctx| ctx.computed_memo(getter, caller));
        Self {
            node,
            _marker: std::marker::PhantomData,
            _local: PhantomData,
        }
    }
}

#[track_caller]
pub fn memo<T, F>(getter: F) -> Computed<T>
where
    T: PartialEq + 'static,
    F: Fn() -> T + 'static,
{
    Computed::memo(getter, caller())
}

#[track_caller]
pub fn computed<T, F>(getter: F) -> Computed<T>
where
    T: 'static,
    F: Fn(Option<T>) -> T + 'static,
{
    Computed::new(getter, caller())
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
            if let NodeInner::Computed(inner) = &ctx
                .inner
                .borrow()
                .nodes
                .get(self.node)
                .expect("Computed accessed after cleanup")
                .inner
            {
                let guard = inner.borrow();
                guard
                    .value_any()
                    .downcast_ref::<T>()
                    .map(|v| v as *const T)
                    .expect("Computed type mismatch")
            } else {
                panic!("Node is not a Computed");
            }
        });
        unsafe { &*value }
    }
}

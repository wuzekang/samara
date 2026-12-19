use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use crate::runtime::REACTIVE_SYSTEM;
use crate::types::NodeKey;
use crate::{Scope, Signal, batch, current_scope, effect, on_cleanup, signal};

struct CancelState {
    cancelled: Cell<bool>,
    waker: RefCell<Option<Waker>>,
}

impl CancelState {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            cancelled: Cell::new(false),
            waker: RefCell::new(None),
        })
    }

    fn cancel(&self) {
        self.cancelled.set(true);
        if let Some(waker) = self.waker.borrow_mut().take() {
            waker.wake();
        }
    }
}

/// Restores `(current_scope, active_sub)` on drop so panics inside a polled
/// future cannot leak reactive context onto the thread.
struct PollContextGuard {
    prev_scope: NodeKey,
    prev_sub: Option<NodeKey>,
}

impl PollContextGuard {
    fn enter(scope: NodeKey) -> Self {
        let (prev_scope, prev_sub) = REACTIVE_SYSTEM.with(|ctx| {
            let prev_scope = ctx.current_scope();
            let prev_sub = ctx.active_sub();
            ctx.set_current_scope(scope);
            // Tracking (`active_sub`) is intentionally cleared across `.await`:
            // dependencies must be tracked synchronously before spawning/awaiting,
            // while scope ownership (`use_context`, `on_cleanup`, child nodes)
            // stays bound to `scope`.
            ctx.set_active_sub(None);
            (prev_scope, prev_sub)
        });
        Self {
            prev_scope,
            prev_sub,
        }
    }
}

impl Drop for PollContextGuard {
    fn drop(&mut self) {
        REACTIVE_SYSTEM.with(|ctx| {
            ctx.set_current_scope(self.prev_scope);
            ctx.restore_acative_sub(self.prev_sub);
        });
    }
}

/// An executor-agnostic future bound to the [`Scope`] that created it.
///
/// - On every poll, `current_scope` is restored to the captured scope so
///   `use_context`, `on_cleanup`, and newly created reactive nodes belong to it
///   (while dependency tracking `active_sub` is cleared across `.await`).
/// - When the owning scope is disposed (or an enclosing `effect` re-runs), the
///   future is cancelled immediately: its waker is woken, the inner future is
///   dropped on the next poll, and [`ScopedFuture`] resolves to `None`.
///
/// `ScopedFuture` is `!Send + !Sync` and `Unpin`, and works with any
/// single-threaded async runtime (`tokio::task::spawn_local`,
/// `wasm_bindgen_futures::spawn_local`, custom event loops, etc.).
pub struct ScopedFuture<F> {
    scope: Scope,
    cancel: Rc<CancelState>,
    future: Option<Pin<Box<F>>>,
}

impl<F> ScopedFuture<F> {
    /// Wrap `future` so it runs inside the current reactive [`Scope`] and
    /// cancels automatically when that scope is disposed.
    pub fn new(future: F) -> Self
    where
        F: Future,
    {
        let scope = current_scope();
        let cancel = CancelState::new();
        let cancel_on_cleanup = cancel.clone();
        on_cleanup(move || {
            cancel_on_cleanup.cancel();
        });

        Self {
            scope,
            cancel,
            future: Some(Box::pin(future)),
        }
    }
}

impl<F: Future> Future for ScopedFuture<F> {
    type Output = Option<F::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.as_mut().get_mut();

        if this.cancel.cancelled.get() || !REACTIVE_SYSTEM.with(|ctx| ctx.node_exists(this.scope.key()))
        {
            this.future = None;
            this.cancel.waker.borrow_mut().take();
            return Poll::Ready(None);
        }

        // Store the current waker so scope disposal wakes the executor promptly
        // even if the inner future is parked on an idle timer or channel.
        *this.cancel.waker.borrow_mut() = Some(cx.waker().clone());

        let Some(fut) = this.future.as_mut() else {
            return Poll::Ready(None);
        };

        let _guard = PollContextGuard::enter(this.scope.key());
        match fut.as_mut().poll(cx) {
            Poll::Ready(output) => {
                this.future = None;
                this.cancel.waker.borrow_mut().take();
                Poll::Ready(Some(output))
            }
            Poll::Pending => {
                // Re-check in case polling the future disposed its own scope.
                if this.cancel.cancelled.get() {
                    this.future = None;
                    this.cancel.waker.borrow_mut().take();
                    Poll::Ready(None)
                } else {
                    Poll::Pending
                }
            }
        }
    }
}

/// Wrap `future` in a [`ScopedFuture`] bound to the current reactive [`Scope`].
///
/// The returned future preserves `current_scope` across `.await` points and
/// automatically cancels (resolving to `None`) when the scope is disposed or
/// an enclosing `effect` re-runs. Pass it to any local executor (e.g.
/// `tokio::task::spawn_local`, `wasm_bindgen_futures::spawn_local`, or a
/// custom event loop).
pub fn scoped_future<F: Future>(future: F) -> ScopedFuture<F> {
    ScopedFuture::new(future)
}

/// Type-erased unit future produced by [`resource`] and handed to a user-supplied
/// spawner (e.g. `|task| { tokio::task::spawn_local(task); }`).
pub struct ScopedTask {
    inner: ScopedFuture<Pin<Box<dyn Future<Output = ()> + 'static>>>,
}

impl Future for ScopedTask {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        match Pin::new(&mut self.inner).poll(cx) {
            Poll::Ready(_) => Poll::Ready(()),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Reactive async value handle returned by [`resource`].
pub struct Resource<T> {
    pub value: Signal<Option<T>>,
    pub loading: Signal<bool>,
}

impl<T> Clone for Resource<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Resource<T> {}

impl<T> std::fmt::Debug for Resource<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resource")
            .field("value", &self.value)
            .field("loading", &self.loading)
            .finish()
    }
}

/// A reactive async value driven by a caller-supplied local spawner.
///
/// `func` runs synchronously on every (re)fetch — signal reads inside `func`
/// are tracked and trigger a refetch whenever they change. The returned future
/// is wrapped in a [`ScopedTask`] and passed to `spawner`; if a dependency
/// changes (or the owning scope is disposed) while a fetch is in flight, the
/// previous task is cancelled automatically so stale results are never written.
///
/// While re-fetching, `value` keeps the previous result and `loading` is
/// `true`. Errors are not modeled — make `Output` a `Result` if needed.
///
/// # Example
///
/// ```rust
/// use samara_signals::prelude::*;
///
/// # async fn fetch_user(id: i32) -> String { format!("user{id}") }
/// # fn demo(spawn_local: impl Fn(ScopedTask) + 'static) {
/// let user_id = signal(1);
/// let r = resource(spawn_local, move || {
///     let id = user_id.get(); // tracked: refetch on change
///     async move { fetch_user(id).await }
/// });
/// assert!(r.loading.get());
/// # }
/// ```
pub fn resource<Spawn, Func, Fut, Output>(spawner: Spawn, func: Func) -> Resource<Output>
where
    Spawn: Fn(ScopedTask) + 'static,
    Func: Fn() -> Fut + 'static,
    Fut: Future<Output = Output> + 'static,
    Output: 'static,
{
    let value = signal(None);
    let loading = signal(true);

    effect(move || {
        // Call `func` synchronously here so signal reads inside it are tracked
        // by this effect and trigger refetches on change.
        let fut = func();
        loading.set(true);

        let task = ScopedTask {
            inner: scoped_future(Box::pin(async move {
                let output = fut.await;
                batch(|| {
                    value.set(Some(output));
                    loading.set(false);
                });
            }) as Pin<Box<dyn Future<Output = ()> + 'static>>),
        };
        spawner(task);
    });

    Resource { value, loading }
}

use samara_signals::prelude::*;
use std::cell::{Cell, RefCell};
use std::future::pending;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::task::LocalSet;

fn spawn_local_task(task: ScopedTask) {
    tokio::task::spawn_local(task);
}

#[tokio::test]
async fn test_scoped_future_preserves_scope_across_await() {
    let local = LocalSet::new();
    local
        .run_until(async {
            let cleaned = Arc::new(AtomicBool::new(false));
            let cleaned_clone = cleaned.clone();
            let observed = Rc::new(Cell::new(0i32));
            let observed_clone = observed.clone();

            let sc = scope(move || {
                provide_context(42i32);

                let fut = scoped_future(async move {
                    let first = use_context::<i32>().unwrap();
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    let second = use_context::<i32>().unwrap();
                    on_cleanup(move || {
                        cleaned_clone.store(true, Ordering::SeqCst);
                    });
                    observed_clone.set(first + second);
                    first + second
                });

                tokio::task::spawn_local(async move {
                    assert_eq!(fut.await, Some(84));
                });
            });

            tokio::time::sleep(Duration::from_millis(20)).await;
            assert_eq!(observed.get(), 84);
            assert!(!cleaned.load(Ordering::SeqCst));

            sc.dispose();
            assert!(cleaned.load(Ordering::SeqCst));
        })
        .await;
}

#[tokio::test]
async fn test_scoped_future_cancels_and_wakes_on_scope_dispose() {
    let local = LocalSet::new();
    local
        .run_until(async {
            let dropped = Arc::new(AtomicBool::new(false));
            let dropped_clone = dropped.clone();

            struct DropFlag(Arc<AtomicBool>);
            impl Drop for DropFlag {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }

            let handle_slot: Rc<RefCell<Option<tokio::task::JoinHandle<Option<()>>>>> =
                Rc::new(RefCell::new(None));
            let handle_slot_clone = handle_slot.clone();

            let sc = scope(move || {
                let guard = DropFlag(dropped_clone);
                let fut = scoped_future(async move {
                    let _keep = guard;
                    // Never resolves on its own; only scope disposal wakes it.
                    pending::<()>().await;
                });
                *handle_slot_clone.borrow_mut() = Some(tokio::task::spawn_local(fut));
            });

            // Yield so the spawned future gets polled once and parks on `pending()`.
            tokio::task::yield_now().await;
            assert!(!dropped.load(Ordering::SeqCst));

            sc.dispose();

            let handle = handle_slot.borrow_mut().take().unwrap();
            let outcome = tokio::time::timeout(Duration::from_millis(200), handle)
                .await
                .expect("disposing scope must wake parked ScopedFuture")
                .unwrap();

            assert_eq!(outcome, None);
            assert!(dropped.load(Ordering::SeqCst));
        })
        .await;
}

#[tokio::test]
async fn test_scoped_future_does_not_leak_tracking_across_await() {
    let local = LocalSet::new();
    local
        .run_until(async {
            let sync_dep = signal(0i32);
            let async_signal = signal(10i32);
            let effect_runs = Rc::new(Cell::new(0usize));
            let effect_runs_clone = effect_runs.clone();

            let _e = effect(move || {
                let _ = sync_dep.get();
                effect_runs_clone.set(effect_runs_clone.get() + 1);

                let fut = scoped_future(async move {
                    tokio::task::yield_now().await;
                    // Reading a signal after `.await` must NOT subscribe the enclosing effect.
                    let _ = async_signal.get();
                });
                tokio::task::spawn_local(async move {
                    let _ = fut.await;
                });
            });

            assert_eq!(effect_runs.get(), 1);
            tokio::time::sleep(Duration::from_millis(10)).await;

            // Updating `async_signal` must not cause a ghost re-run of `_e`.
            async_signal.set(20);
            assert_eq!(effect_runs.get(), 1);

            // Updating `sync_dep` still triggers `_e`.
            sync_dep.set(1);
            assert_eq!(effect_runs.get(), 2);
        })
        .await;
}

#[tokio::test]
async fn test_scoped_future_restores_context_on_panic() {
    let local = LocalSet::new();
    local
        .run_until(async {
            let outer = scope(|| {
                provide_context(99i32);
            });
            let inner = scope(|| {
                provide_context(1i32);
            });

            let fut_slot = Rc::new(RefCell::new(None));
            let fut_slot_clone = fut_slot.clone();
            let sc = scope(move || {
                provide_context(7i32);
                *fut_slot_clone.borrow_mut() = Some(scoped_future(async move {
                    assert_eq!(use_context::<i32>(), Some(7));
                    panic!("boom in polled future");
                }));
            });

            let before_scope = current_scope();
            let res = catch_unwind(AssertUnwindSafe(|| {
                let mut fut = fut_slot.borrow_mut().take().unwrap();
                let waker = std::task::Waker::noop();
                let mut cx = std::task::Context::from_waker(&waker);
                let _ = std::pin::Pin::new(&mut fut).poll(&mut cx);
            }));
            assert!(res.is_err());
            assert_eq!(current_scope(), before_scope);

            sc.dispose();
            inner.dispose();
            outer.dispose();
        })
        .await;
}

#[tokio::test]
async fn test_resource_fetches_refetches_and_prevents_stale_race() {
    let local = LocalSet::new();
    local
        .run_until(async {
            let user_id = signal(1i32);
            let r = resource(spawn_local_task, move || {
                let id = user_id.get(); // tracked synchronously
                async move {
                    // Request 1 is slow (120ms); request 2 is fast (10ms).
                    let delay = if id == 1 { 120 } else { 10 };
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                    id * 10
                }
            });

            assert_eq!(r.value.get(), None);
            assert!(r.loading.get());

            // Change dependency while request 1 is still in flight -> cancels request 1.
            tokio::time::sleep(Duration::from_millis(10)).await;
            user_id.set(2);
            assert!(r.loading.get());

            // Wait long enough for request 2 to finish, and even past request 1's old deadline.
            tokio::time::sleep(Duration::from_millis(160)).await;
            assert_eq!(r.value.get(), Some(20));
            assert!(!r.loading.get());
        })
        .await;
}

#[tokio::test]
async fn test_resource_notifies_value_readers() {
    let local = LocalSet::new();
    local
        .run_until(async {
            let src = signal(1i32);
            let r = resource(spawn_local_task, move || {
                let n = src.get();
                async move {
                    tokio::task::yield_now().await;
                    n * 2
                }
            });

            let seen = Rc::new(RefCell::new(Vec::<Option<i32>>::new()));
            let seen_clone = seen.clone();
            let _e = effect(move || {
                seen_clone.borrow_mut().push(r.value.get());
            });
            assert_eq!(*seen.borrow(), vec![None]);

            tokio::time::sleep(Duration::from_millis(10)).await;
            assert_eq!(*seen.borrow(), vec![None, Some(2)]);

            src.set(5);
            assert!(r.loading.get());
            assert_eq!(r.value.get(), Some(2)); // previous value retained while refetching

            tokio::time::sleep(Duration::from_millis(10)).await;
            assert!(!r.loading.get());
            assert_eq!(*seen.borrow(), vec![None, Some(2), Some(10)]);
        })
        .await;
}

#[tokio::test]
async fn test_resource_same_poll_reentrant_refetch_does_not_overwrite_newer() {
    let local = LocalSet::new();
    local
        .run_until(async {
            let id = signal(1i32);
            let r = resource(spawn_local_task, move || {
                let current = id.get();
                async move {
                    if current == 1 {
                        tokio::task::yield_now().await;
                        // Trigger a refetch in the SAME poll right before returning Ready(100).
                        // The generation guard must discard this stale result.
                        id.set(2);
                        100
                    } else {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        200
                    }
                }
            });

            // Wait for task 1's poll (which triggers task 2) to finish, before task 2 completes.
            tokio::time::sleep(Duration::from_millis(5)).await;
            assert_eq!(r.value.get(), None);
            assert!(r.loading.get());

            // Wait for task 2 to finish.
            tokio::time::sleep(Duration::from_millis(40)).await;
            assert_eq!(r.value.get(), Some(200));
            assert!(!r.loading.get());
        })
        .await;
}

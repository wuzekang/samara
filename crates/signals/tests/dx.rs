use samara_signals::prelude::*;
use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

#[test]
fn test_batch_coalesces_and_returns_value() {
    let a = signal(1);
    let b = signal(2);
    let runs = Rc::new(Cell::new(0));
    let runs_clone = runs.clone();

    let _e = effect(move || {
        let _ = a.get() + b.get();
        runs_clone.set(runs_clone.get() + 1);
    });
    assert_eq!(runs.get(), 1);

    let sum = batch(|| {
        a.set(10);
        b.set(20);
        batch(|| {
            a.set(100);
        });
        assert_eq!(runs.get(), 1);
        a.get_untracked() + b.get_untracked()
    });

    assert_eq!(sum, 120);
    assert_eq!(runs.get(), 2);
}

#[test]
fn test_batch_recovers_depth_on_panic() {
    let s = signal(0);
    let runs = Rc::new(Cell::new(0));
    let runs_clone = runs.clone();

    let _e = effect(move || {
        let _ = s.get();
        runs_clone.set(runs_clone.get() + 1);
    });
    assert_eq!(runs.get(), 1);

    let res = catch_unwind(AssertUnwindSafe(|| {
        batch(|| {
            s.set(1);
            panic!("boom inside batch");
        });
    }));
    assert!(res.is_err());

    // Subsequent writes must still flush normally (batch_depth did not leak).
    s.set(2);
    assert_eq!(runs.get(), 2);
}

#[test]
fn test_untrack_recovers_active_sub_on_panic() {
    let a = signal(0);
    let b = signal(0);
    let runs = Rc::new(Cell::new(0));
    let runs_clone = runs.clone();

    let _e = effect(move || {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            untrack(|| {
                let _ = a.get();
                panic!("boom inside untrack");
            });
        }));
        // active_sub must be restored so `b` is still tracked.
        let _ = b.get();
        runs_clone.set(runs_clone.get() + 1);
    });
    assert_eq!(runs.get(), 1);

    a.set(1);
    assert_eq!(runs.get(), 1); // `a` stayed untracked

    b.set(1);
    assert_eq!(runs.get(), 2); // `b` was tracked after panic recovery
}

#[test]
fn test_readable_unifies_signal_and_computed() {
    fn sum_and_len(src: impl Readable<Value = Vec<i32>>) -> (i32, usize) {
        let sum = src.with(|v| v.iter().sum());
        let len = src.with_untracked(|v| v.len());
        (sum, len)
    }

    let s = signal(vec![1, 2, 3]);
    let doubled = memo(move || s.with(|v| v.iter().map(|x| x * 2).collect::<Vec<_>>()));

    assert_eq!(sum_and_len(s), (6, 3));
    assert_eq!(sum_and_len(doubled), (12, 3));

    // Verify `Readable::with` tracks dependencies for both Signal and Computed.
    let log = Rc::new(RefCell::new(Vec::new()));
    let log_clone = log.clone();
    let _e = effect(move || {
        let (sum, _) = sum_and_len(doubled);
        log_clone.borrow_mut().push(sum);
    });
    assert_eq!(*log.borrow(), vec![12]);

    s.update(|v| v.push(4));
    assert_eq!(*log.borrow(), vec![12, 20]);
}

#[test]
fn test_signal_and_computed_with_tracking_and_untracked_symmetry() {
    let s = signal(10);
    let c = memo(move || s.get() * 2);

    // Signal::with tracks, Signal::with_untracked does not.
    let s_runs = Rc::new(Cell::new(0));
    let s_runs_clone = s_runs.clone();
    let _e1 = effect(move || {
        let _ = s.with_untracked(|v| *v);
        s_runs_clone.set(s_runs_clone.get() + 1);
    });
    assert_eq!(s_runs.get(), 1);
    s.set(11);
    assert_eq!(s_runs.get(), 1);

    // Computed::get_untracked and with_untracked do not subscribe.
    let c_runs = Rc::new(Cell::new(0));
    let c_runs_clone = c_runs.clone();
    let _e2 = effect(move || {
        let _ = c.get_untracked();
        let _ = c.with_untracked(|v| *v);
        c_runs_clone.set(c_runs_clone.get() + 1);
    });
    assert_eq!(c_runs.get(), 1);
    s.set(12);
    assert_eq!(c_runs.get(), 1);
    assert_eq!(c.get_untracked(), 24);

    // Computed::with tracks dependencies.
    let c_tracked_runs = Rc::new(Cell::new(0));
    let c_tracked_runs_clone = c_tracked_runs.clone();
    let _e3 = effect(move || {
        let _ = c.with(|v| *v);
        c_tracked_runs_clone.set(c_tracked_runs_clone.get() + 1);
    });
    assert_eq!(c_tracked_runs.get(), 1);
    s.set(13);
    assert_eq!(c_tracked_runs.get(), 2);
}

#[test]
fn test_with_restores_value_on_panic() {
    let s = signal(String::from("hello"));
    let c = memo(move || s.with(|v| format!("{v}!")));

    let _ = catch_unwind(AssertUnwindSafe(|| {
        s.with(|_| panic!("boom in signal with"));
    }));
    assert_eq!(s.get(), "hello");

    let _ = catch_unwind(AssertUnwindSafe(|| {
        c.with(|_| panic!("boom in computed with"));
    }));
    assert_eq!(c.get(), "hello!");
}

#[test]
fn test_clean_constructors_and_metadata_symmetry() {
    let sc = Scope::run(|| {
        let s = Signal::new(1);
        let m = Computed::memo(move || s.get() + 1);
        let c = Computed::new(move |_prev: Option<i32>| m.get() + 1);
        let e = Effect::new(move || {
            let _ = c.get();
        });

        assert!(s.exists());
        assert!(m.exists());
        assert!(c.exists());
        assert_ne!(s.key(), m.key());
        assert!(format!("{s:?}").starts_with("Signal"));
        assert!(format!("{m:?}").starts_with("Computed"));
        assert!(format!("{e:?}").starts_with("Effect"));
    });

    let c_in_scope = Rc::new(Cell::new(None));
    let c_slot = c_in_scope.clone();
    let sc2 = scope(move || {
        c_slot.set(Some(memo(|| 42)));
    });
    let m = c_in_scope.get().unwrap();
    assert!(m.exists());
    sc2.dispose();
    assert!(!m.exists());
    sc.dispose();
}

#[test]
fn test_resource_is_copy_clone_debug() {
    let r = resource(|_task| {}, || async { 42i32 });
    let r_copy = r;
    let r_clone = r.clone();
    assert_eq!(r_copy.loading.get_untracked(), r_clone.loading.get_untracked());
    assert!(format!("{r:?}").starts_with("Resource"));
}

#[test]
fn test_scoped_future_sync_poll_and_cancel_under_miri() {
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};

    let fut_slot = Rc::new(RefCell::new(None));
    let fut_slot_clone = fut_slot.clone();
    let sc = scope(move || {
        provide_context(123i32);
        *fut_slot_clone.borrow_mut() = Some(scoped_future(async {
            use_context::<i32>().unwrap()
        }));
    });

    let mut fut = fut_slot.borrow_mut().take().unwrap();
    let waker = Waker::noop();
    let mut cx = Context::from_waker(&waker);
    assert_eq!(Pin::new(&mut fut).poll(&mut cx), Poll::Ready(Some(123)));
    sc.dispose();

    // Verify immediate cancellation when disposed before polling.
    let cancelled_slot = Rc::new(RefCell::new(None));
    let cancelled_slot_clone = cancelled_slot.clone();
    let sc2 = scope(move || {
        *cancelled_slot_clone.borrow_mut() = Some(scoped_future(async { 999i32 }));
    });
    sc2.dispose();
    let mut fut2 = cancelled_slot.borrow_mut().take().unwrap();
    assert_eq!(Pin::new(&mut fut2).poll(&mut cx), Poll::Ready(None));
}

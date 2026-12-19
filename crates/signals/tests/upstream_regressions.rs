use samara_signals::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Upstream alien-signals #99: writing back to a signal inside an effect
/// through a computed chain must not block subsequent propagations.
#[test]
fn test_consecutive_inner_resets_through_computed_chain() {
    let s = signal(0i32);
    let c = memo(move || s.get());
    let runs = Rc::new(RefCell::new(0usize));
    let runs_clone = runs.clone();

    let _e = effect(move || {
        *runs_clone.borrow_mut() += 1;
        if c.get() > 0 {
            s.set(0);
        }
    });

    assert_eq!(*runs.borrow(), 1);

    s.set(1);
    assert_eq!(s.get(), 0);
    assert_eq!(*runs.borrow(), 2);

    s.set(2);
    assert_eq!(s.get(), 0);
    assert_eq!(*runs.borrow(), 3);

    s.set(3);
    assert_eq!(s.get(), 0);
    assert_eq!(*runs.borrow(), 4);
}

/// Upstream alien-signals 4b15362: cleanup callbacks must run outside the
/// active tracking context so reading a signal inside on_cleanup does not
/// leak a dependency onto an enclosing effect.
#[test]
fn test_cleanup_runs_outside_tracking_context() {
    let outer_trigger = signal(0i32);
    let leaked_dep = signal(0i32);
    let outer_runs = Rc::new(RefCell::new(0usize));
    let outer_runs_clone = outer_runs.clone();

    let inner_scope = scope(move || {
        on_cleanup(move || {
            let _ = leaked_dep.get();
        });
    });

    let disposed = Rc::new(RefCell::new(false));
    let disposed_clone = disposed.clone();

    let _outer = effect(move || {
        let _ = outer_trigger.get();
        *outer_runs_clone.borrow_mut() += 1;
        if !*disposed_clone.borrow() {
            *disposed_clone.borrow_mut() = true;
            inner_scope.dispose();
        }
    });

    assert_eq!(*outer_runs.borrow(), 1);

    // `leaked_dep` was only read inside `inner_scope`'s cleanup callback,
    // so changing it must NOT re-run `_outer`.
    leaked_dep.set(1);
    assert_eq!(*outer_runs.borrow(), 1);
}

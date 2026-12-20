//! Regression tests from adversarial audit: reactive algorithm & flag state machine.

use samara_signals::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Bug #1a: Re-entrant `check_dirty` inside a memo getter clobbered `sys.stack`.
#[test]
fn test_check_dirty_reentrant_memo_read_does_not_clobber_stack() {
    let a = signal(1);
    let b = signal(10);
    let b1 = memo(move || b.get() * 2);
    let b2 = memo(move || b1.get() + 1);
    let a0 = memo(move || a.get() + b2.get());
    let a1 = memo(move || a0.get() + 1);
    let a2 = memo(move || a1.get() + 1);
    let other = memo(move || a1.get() + 2);

    assert_eq!(a2.get(), 24);
    assert_eq!(other.get(), 25);

    a.set(2);
    b.set(20);
    assert_eq!(a2.get(), 45);
    assert_eq!(other.get(), 46);
}

/// Bug #1b: Writing an unrelated signal inside a memo getter ran `propagate`
/// which cleared `sys.stack` out from under the enclosing `check_dirty`.
#[test]
fn test_check_dirty_reentrant_signal_write_does_not_clobber_stack() {
    let a = signal(1);
    let side = signal(0);
    let side_sub = memo(move || side.get() + 100);
    assert_eq!(side_sub.get(), 100);

    let a0 = memo(move || {
        let v = a.get();
        side.set(v);
        v * 2
    });
    let a1 = memo(move || a0.get() + 1);
    let a2 = memo(move || a1.get() + 1);
    let other = memo(move || a1.get() + 2);

    assert_eq!(a2.get(), 4);
    assert_eq!(other.get(), 5);

    a.set(5);
    assert_eq!(a2.get(), 12);
    assert_eq!(other.get(), 13);
    assert_eq!(side_sub.get(), 105);
}

/// Bug #2: Adding a second subscriber to an ancestor memo inside an upstream
/// memo getter must not desync `check_dirty`'s push/pop stack.
#[test]
fn test_check_dirty_subscriber_added_in_getter() {
    let a = signal(1);
    let a1_holder: Rc<Cell<Option<Computed<i32>>>> = Rc::new(Cell::new(None));
    let a1_for_getter = a1_holder.clone();

    let a0 = memo(move || {
        let v = a.get();
        if v == 2 {
            if let Some(a1) = a1_for_getter.get() {
                // Attach a second subscriber to `a1` while `check_dirty` is
                // walking up through `a1` (which originally had only 1 sub).
                let extra = memo(move || a1.get_untracked() + 100);
                // Force a link on `a1` via a separate effect:
                let _e = effect(move || {
                    a1.track();
                });
                let _ = extra;
            }
        }
        v * 10
    });
    let a1 = memo(move || a0.get() + 1);
    a1_holder.set(Some(a1));
    let a2 = memo(move || a1.get() + 1);

    assert_eq!(a2.get(), 12);
    a.set(2);
    assert_eq!(a2.get(), 22);
}

/// Bug #3: Disposing a signal whose link is currently `sub.deps_tail` mid-run
/// must update `deps_tail` so subsequent reads / end-of-run purging never touch
/// a freed link.
#[test]
fn test_unlink_mid_run_dep_disposal_keeps_deps_tail_valid() {
    let trigger_sig = signal(0);
    let s2 = signal(100);

    let child_sig: Rc<Cell<Option<Signal<i32>>>> = Rc::new(Cell::new(None));
    let child_sig_set = child_sig.clone();
    let sc = scope(move || {
        child_sig_set.set(Some(signal(10)));
    });
    let sc_cell = Rc::new(Cell::new(Some(sc)));

    let observed = Rc::new(RefCell::new(Vec::new()));
    let observed_c = observed.clone();
    let child_sig_r = child_sig.clone();
    let sc_for_eff = sc_cell.clone();

    let _eff = effect(move || {
        let t = trigger_sig.get();
        let mut sum = t;
        if let Some(s1) = child_sig_r.get() {
            if s1.exists() {
                sum += s1.get();
                if t == 1 {
                    // Dispose s1 while its link is sub.deps_tail and s2's link follows it.
                    if let Some(sc) = sc_for_eff.take() {
                        sc.dispose();
                    }
                }
            }
        }
        sum += s2.get();
        observed_c.borrow_mut().push(sum);
    });

    assert_eq!(*observed.borrow(), vec![110]);
    trigger_sig.set(1);
    assert_eq!(*observed.borrow(), vec![110, 111]);
    s2.set(200);
    assert_eq!(*observed.borrow(), vec![110, 111, 201]);
}

/// Bug #8: `notify()` must clear `WATCHING` so effects queued in a batch
/// cannot be queued a second time by `shallow_propagate` and run twice when
/// an earlier effect writes back to the signal.
#[test]
fn test_notify_clears_watching_no_duplicate_effect_run() {
    let s = signal(0);
    let e1_runs = Rc::new(Cell::new(0));
    let e2_runs = Rc::new(Cell::new(0));
    let e1_c = e1_runs.clone();
    let e2_c = e2_runs.clone();

    let _e1 = effect(move || {
        let v = s.get();
        e1_c.set(e1_c.get() + 1);
        if v == 1 {
            s.set(2);
        }
    });
    let _e2 = effect(move || {
        let _ = s.get();
        e2_c.set(e2_c.get() + 1);
    });

    assert_eq!(e1_runs.get(), 1);
    assert_eq!(e2_runs.get(), 1);

    batch(|| {
        s.set(1);
        // Tracked read consumes DIRTY -> shallow_propagate would re-queue e1 & e2
        // if notify() did not clear WATCHING.
        assert_eq!(s.get(), 1);
    });
    assert_eq!(e1_runs.get(), 2, "e1 must run once for this batch");
    assert_eq!(e2_runs.get(), 2, "e2 must run once, not twice from duplicate queueing");
}

/// Bug #9: A DIRTY memo whose sole dependency was disposed (`deps_tail == None`)
/// must still be updated as a Computed, not mistaken for a Signal.
#[test]
fn test_zero_dep_dirty_computed_still_updates_after_dep_disposed() {
    let s_cell = Rc::new(Cell::new(None));
    let s_cell_c = s_cell.clone();
    let sc = scope(move || {
        s_cell_c.set(Some(signal(1)));
    });
    let s = s_cell.get().unwrap();

    let m1 = memo(move || if s.exists() { s.get() * 10 } else { -1 });
    let m2 = memo(move || m1.get() + 1);
    assert_eq!(m2.get(), 11);

    // Write marks s DIRTY and m1 PENDING; tracked read upgrades m1 to DIRTY.
    s.set(2);
    assert_eq!(s.get(), 2);
    // Disposing s removes m1's only dep (m1.deps_tail becomes None), while m1 is still DIRTY.
    sc.dispose();

    assert_eq!(m2.get(), 0, "m1 must recompute to -1 so m2 becomes 0");
}

/// Bug #13: Disposing a signal while a downstream memo or batched effect is
/// PENDING must not panic on `deps.unwrap()`.
#[test]
fn test_pending_memo_and_effect_survive_dep_disposal() {
    // Case A: memo
    let s_cell = Rc::new(Cell::new(None));
    let s_cell_c = s_cell.clone();
    let sc = scope(move || {
        s_cell_c.set(Some(signal(1)));
    });
    let s = s_cell.get().unwrap();

    let m = memo(move || if s.exists() { s.get() } else { 0 });
    assert_eq!(m.get(), 1);

    s.set(2);
    sc.dispose();
    // Should not panic; returns cached value (or recomputes cleanly).
    let _ = m.get();

    // Case B: batched effect
    let s2_cell = Rc::new(Cell::new(None));
    let s2_cell_c = s2_cell.clone();
    let sc2 = scope(move || {
        s2_cell_c.set(Some(signal(1)));
    });
    let s2 = s2_cell.get().unwrap();

    let runs = Rc::new(Cell::new(0));
    let runs_c = runs.clone();
    let _eff = effect(move || {
        if s2.exists() {
            let _ = s2.get();
        }
        runs_c.set(runs_c.get() + 1);
    });
    assert_eq!(runs.get(), 1);

    batch(|| {
        s2.set(2);
        sc2.dispose();
    });
}

/// Bug #12: Calling `s.set(...)` inside `c.with(...)` must not silently detach
/// `c` from all its dependencies.
#[test]
fn test_computed_with_mutating_upstream_does_not_silently_detach_deps() {
    let s = signal(1);
    let c = memo(move || s.get() * 10);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let seen_c = seen.clone();
    let _eff = effect(move || {
        seen_c.borrow_mut().push(c.get());
    });
    assert_eq!(*seen.borrow(), vec![10]);

    // If re-entering `c` during `c.with` panics, catch it; either way `c` must
    // NOT lose its dependency on `s` afterwards.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        c.with(|&v| {
            assert_eq!(v, 10);
            s.set(2);
        });
    }));

    s.set(3);
    assert_eq!(c.get(), 30);
}

/// Bug #17: `effect_recursive` (`CASCADE`) should respect memo equality
/// short-circuiting rather than unconditionally forcing `DIRTY`.
#[test]
fn test_effect_recursive_respects_memo_equality_short_circuit() {
    let s = signal(0);
    let is_even = memo(move || s.get() % 2 == 0);
    let runs = Rc::new(Cell::new(0));
    let runs_c = runs.clone();

    let _eff = effect_recursive(move || {
        let _ = is_even.get();
        let n = runs_c.get() + 1;
        runs_c.set(n);
        if n == 1 {
            // Change s from 0 -> 2: `is_even` stays `true`, so effect must NOT re-run!
            s.set(2);
        }
    });

    assert_eq!(runs.get(), 1, "memo stayed equal, effect_recursive must not spuriously re-run");
}

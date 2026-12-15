//! Regression tests for thread safety of reactive handles.
//!
//! Handles (`Signal`, `Computed`, `Effect`, `Scope`) reference nodes in a
//! thread-local graph, so they are deliberately `!Send + !Sync`: the compiler
//! rejects moving them across threads (e.g. `thread::spawn(move || s.get())`
//! no longer compiles). These tests pin down what remains true: each thread
//! has its own independent reactive system, and handles stay `Copy`.

use samara_signals::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Each freshly spawned thread builds its own graph from scratch. The same
/// creation order yields the same node keys, but the graphs are unrelated:
/// a signal in one thread is never visible — or aliased — in another.
#[test]
fn threads_have_independent_reactive_systems() {
    std::thread::spawn(|| {
        let a = signal(1);
        let doubled = memo(move || a.get() * 2);
        assert_eq!(doubled.get(), 2);
        a.set(5);
        assert_eq!(doubled.get(), 10);
    })
    .join()
    .unwrap();

    std::thread::spawn(|| {
        // Same node keys as the thread above, different graph entirely.
        let b = signal(100);
        let log = Rc::new(RefCell::new(Vec::new()));
        let log2 = log.clone();
        let _e = effect(move || {
            log2.borrow_mut().push(b.get());
        });
        assert_eq!(*log.borrow(), vec![100]);
        b.set(200);
        assert_eq!(*log.borrow(), vec![100, 200]);
    })
    .join()
    .unwrap();
}

/// Handles must stay `Copy`: they are thin references, cheap to duplicate.
#[test]
fn handles_remain_copy() {
    let s = signal(1);
    let s_copy = s; // Signal: Copy
    s.set(2);
    assert_eq!(s_copy.get(), 2);

    let src = signal(2);
    let c = computed(move |_prev: Option<i32>| src.get() + 1);
    let c_copy = c; // Computed: Copy
    assert_eq!(*c_copy.peek(), 3);

    let sc = scope(|| {});
    let sc_copy = sc; // Scope: Copy
    assert_eq!(sc, sc_copy);

    let e = effect(|| {});
    let e_copy = e; // Effect: Copy
    e_copy.dispose();
}

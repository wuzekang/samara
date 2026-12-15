//! These tests demonstrate the thread-safety problem with reactive handles.
//!
//! The reactive graph is thread-local (`REACTIVE_SYSTEM` is a `thread_local!`),
//! and `NodeKey`s are plain slot indices into that graph. Moving a handle to
//! another thread therefore does not carry the node with it — the key silently
//! aliases whatever node occupies the same slot in the destination thread's
//! graph, or hits a missing node and panics.
//!
//! Both tests below assert the behavior we actually want (the moved handle
//! keeps referring to its own value). They fail until handles are made
//! `!Send`/`!Sync`, at which point this code no longer compiles and is
//! replaced by regression tests covering per-thread independence.

use samara_signals::*;

/// A signal moved to another thread must not alias that thread's own signal.
///
/// Freshly spawned threads each start with a pristine reactive system, so
/// node allocation order — and therefore the keys — is fully deterministic:
/// `s` is the origin graph's first user node (slot 1), and `other` lands on
/// the very same key in the child graph.
#[test]
fn moved_signal_keeps_its_own_value() {
    std::thread::spawn(move || {
        let s = signal(42);

        std::thread::spawn(move || {
            let other = signal(99);
            assert_eq!(other.get(), 99);
            // The moved signal must still see the value it was created with.
            // Before the fix this reads `99`: `s` and `other` share a node key
            // inside the child thread's graph, so `s` aliases `other`.
            assert_eq!(
                s.get(),
                42,
                "moved signal aliased another thread's signal (read 99 instead of 42)"
            );
        })
        .join()
        .expect("child thread panicked");
    })
    .join()
    .expect("origin thread panicked");
}

/// A computed moved to another thread must not panic.
///
/// The child thread's graph contains only its root node, so the computed's
/// key resolves to nothing there: reading it panics with "Computed accessed
/// after cleanup" instead of returning the derived value. (If the keys
/// happened to collide with a live node of a different kind, it would panic
/// with "Node is not a Computed" or "Computed type mismatch" instead.)
#[test]
fn moved_computed_does_not_panic() {
    std::thread::spawn(move || {
        let src = signal(1);
        let c = computed(move |_prev: Option<i32>| src.get() + 1);

        std::thread::spawn(move || {
            assert_eq!(c.get(), 2);
        })
        .join()
        .expect("child thread panicked while reading the moved computed");
    })
    .join()
    .expect("origin thread panicked");
}

# samara-signals

A high-performance reactive signal library for Rust, porting the
[alien-signals](https://github.com/stackblitz/alien-signals) propagation algorithm:
link/version-based dependency tracking, glitch-free updates, and equality
short-circuiting for derived values — with no garbage collector and no
per-node reference counting.

```rust
use samara_signals::prelude::*;

let src = signal(1);

// Derived values recompute lazily and only propagate on change
let doubled = memo(move || src.get() * 2);

let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
let log2 = log.clone();
let _effect = effect(move || {
    log2.borrow_mut().push(doubled.get());
});

assert_eq!(*log.borrow(), vec![2]);

src.set(10); // effect re-runs once, memo recomputed once
assert_eq!(*log.borrow(), vec![2, 20]);
```

## What's inside

- **`signal`** — reactive state with guards (`read`/`write`/`peek`), `with`/`with_untracked`/`update` callbacks, and `Readable` trait
- **`computed` / `memo`** — lazily evaluated derived values with `get`/`get_untracked`/`with`/`with_untracked`; `memo` only propagates when the value actually changes (`PartialEq`)
- **`Readable`** — common read-only trait implemented by both `Signal<T>` and `Computed<T>` for generic functions/components
- **`batch` / `untrack`** — panic-safe RAII batching and untracked reads
- **`effect` / `scope`** — automatic dependency tracking and hierarchical cleanup; children created inside an effect are disposed and re-created on each run
- **context** — typed, scope-aware dependency injection (`provide_context` / `use_context`)
- **`resource` / `scoped_future`** — executor-agnostic, scope-bound async tasks and reactive resources that cancel automatically when dependencies change or scopes dispose

## Guarantees

- **Zero runtime dependencies** by default (optional `serde` feature for graph serialization)
- **Glitch-free**: diamond dependencies settle before effects run; effects observe consistent values
- **Misuse panics instead of corrupting memory**: use-after-dispose, signal borrow conflicts, and dependency cycles are detected with explicit panic messages in debug *and* release
- Debug builds additionally enforce the reactive system's borrow discipline with caller locations; the core test suites are clean under Miri

## Scopes and disposal

Everything created inside a `scope` (signals, memos, effects, nested scopes) is
cleaned up on `dispose` — links unlinked, callbacks freed. Handles are `Copy`,
`!Send + !Sync`, and not lifetime-branded; using one after disposal panics.

```rust
let scope = scope(|| {
    let s = signal(1);
    let _m = memo(move || s.get() + 1);
});
scope.dispose();
```

## Async (executor-agnostic)

`scoped_future` wraps any `Future` so it preserves `current_scope` across
`.await` points and cancels automatically when its owning `Scope` is disposed.
`resource` pairs reactive dependency tracking with your own local spawner
(`tokio::task::spawn_local`, `wasm_bindgen_futures::spawn_local`, or a custom
event loop):

```rust
use samara_signals::prelude::*;

let user_id = signal(1);
let r = resource(
    |task| { tokio::task::spawn_local(task); },
    move || {
        let id = user_id.get(); // tracked: refetch & cancel previous on change
        async move { fetch_user(id).await }
    },
);
```

To avoid passing the spawner repeatedly, wrap `resource` once for your runtime:

```rust
pub fn my_resource<F, Fut, T>(f: F) -> Resource<T>
where
    F: Fn() -> Fut + 'static,
    Fut: std::future::Future<Output = T> + 'static,
    T: 'static,
{
    // Swap `tokio::task::spawn_local` for `wasm_bindgen_futures::spawn_local`, etc.
    samara_signals::resource(|task| { tokio::task::spawn_local(task); }, f)
}
```

## Benchmarks

`cargo bench --bench propagate` measures wide/deep memo graphs (`1×1` up to
`1000×1000` = 1,000,000 nodes). Steady state scales linearly at ~20–28ns per
memo update all the way from L1-resident to DRAM-resident graphs.

Measured sequentially on the same machine (**Apple M2 Pro**, `samara-signals 0.3.1`
release via Criterion vs upstream `stackblitz/alien-signals` on **Node.js v22.23.2**):

| Graph (`w × h`) | `samara-signals` (Rust) | `alien-signals` (Node.js 22) | Speedup |
| --- | ---: | ---: | ---: |
| `1 × 1` | `51.53 ns` | `63.13 ns` | **`1.23×`** |
| `1 × 10` | `334.36 ns` | `314.93 ns` | `0.94×` |
| `1 × 100` | `2.73 µs` | `2.65 µs` | `0.97×` |
| `1 × 1000` | `19.84 µs` | `41.35 µs` | **`2.08×`** |
| `10 × 1` | `500.43 ns` | `585.07 ns` | `1.17×` |
| `10 × 10` | `2.82 µs` | `3.12 µs` | `1.11×` |
| `10 × 100` | `24.94 µs` | `53.67 µs` | **`2.15×`** |
| `10 × 1000` | `215.09 µs` | `688.38 µs` | **`3.20×`** |
| `100 × 1` | `4.95 µs` | `5.59 µs` | `1.13×` |
| `100 × 10` | `27.71 µs` | `45.07 µs` | `1.63×` |
| `100 × 100` | `276.93 µs` | `604.46 µs` | **`2.18×`** |
| `100 × 1000` | `2.25 ms` | `20.34 ms` | **`9.04×`** |
| `1000 × 1` | `43.18 µs` | `76.59 µs` | **`1.77×`** |
| `1000 × 10` | `284.20 µs` | `447.26 µs` | `1.57×` |
| `1000 × 100` | `2.87 ms` | `14.16 ms` | **`4.93×`** |
| `1000 × 1000` | `23.60 ms` | `390.68 ms` | **`16.56×`** |

## License

MIT

# samara-signals

[![Crates.io](https://img.shields.io/crates/v/samara-signals.svg)](https://crates.io/crates/samara-signals)
[![docs.rs](https://docs.rs/samara-signals/badge.svg)](https://docs.rs/samara-signals)
[![CI](https://github.com/wuzekang/samara/actions/workflows/ci.yml/badge.svg)](https://github.com/wuzekang/samara/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/wuzekang/samara/blob/main/LICENSE)

A high-performance reactive signal library for Rust, porting the
[alien-signals](https://github.com/stackblitz/alien-signals) propagation algorithm:
link/version-based dependency tracking, glitch-free updates, and equality
short-circuiting for derived values — with no garbage collector and no
per-node reference counting.

```sh
cargo add samara-signals
```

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

## Zero-clone reads, batching, and `Readable`

For non-`Copy` types (`String`, `Vec`, structs), use `with` / `update` to borrow
or mutate in place without cloning, `batch` to coalesce multiple writes into one
propagation pass, and `impl Readable<Value = T>` to accept either a `Signal<T>`
or a `Computed<T>`:

```rust
use samara_signals::prelude::*;

fn len_of(src: impl Readable<Value = Vec<String>>) -> usize {
    src.with(|v| v.len()) // tracked borrow, no clone
}

let items = signal(vec!["a".to_string()]);
let upper = memo(move || items.with(|v| v.iter().map(|s| s.to_uppercase()).collect::<Vec<_>>()));

batch(|| {
    items.update(|v| v.push("b".into()));
    items.update(|v| v.push("c".into()));
});

assert_eq!(len_of(items), 3);
assert_eq!(len_of(upper), 3);
```

## Scopes and disposal

Everything created inside a `scope` (signals, memos, effects, nested scopes) is
cleaned up on `dispose` — links unlinked, callbacks freed. Handles are `Copy`,
`!Send + !Sync`, and not lifetime-branded; using one after disposal panics.

```rust
use samara_signals::prelude::*;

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

```rust,no_run
use samara_signals::prelude::*;

let user_id = signal(1);
let user = resource(
    |task| { tokio::task::spawn_local(task); },
    move || {
        let id = user_id.get(); // tracked: refetch & cancel previous on change
        async move { format!("user #{id}") }
    },
);

// `user.loading` and `user.value` are ordinary reactive signals;
// `user.value` keeps the previous result while refetching (stale-while-revalidate).
let _is_loading: bool = user.loading.get();
let _current: Option<String> = user.value.get();
```

To avoid passing the spawner repeatedly, wrap `resource` once for your runtime:

```rust
pub fn my_resource<F, Fut, T>(f: F) -> samara_signals::Resource<T>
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

![samara-signals benchmark comparison](https://raw.githubusercontent.com/wuzekang/samara/main/assets/benchmark.svg)

`cargo bench --bench propagate` measures wide/deep memo graphs (`1×1` up to
`1000×1000` = 1,000,000 nodes). Steady state scales linearly at ~20–28ns per
memo update all the way from L1-resident to DRAM-resident graphs.

### vs Rust reactive libraries

Measured on **Apple M2 Pro** (`release` + thin LTO, isolated subprocess per
case, output correctness verified on every run):

| Graph (`w × h`) | `samara-signals 0.3.1` | `sycamore-reactive 0.9.3` | `floem_reactive 0.2.0` | `leptos` (`reactive_graph 0.2.16`)* |
| --- | ---: | ---: | ---: | ---: |
| `1 × 1` | **`50.82 ns`** | `105.71 ns` (`2.1×`) | `925.72 ns` (`18×`) | `781.36 ns` (`15×`) |
| `1 × 100` | **`2.73 µs`** | `5.09 µs` (`1.9×`) | `68.43 µs` (`25×`) | `895.53 µs` (`328×`) |
| `1 × 1000` | **`19.76 µs`** | `55.37 µs` (`2.8×`) | `637.83 µs` (`32×`) | `83.67 ms`† (`4,234×`) |
| `10 × 100` | **`25.07 µs`** | `55.71 µs` (`2.2×`) | `636.99 µs` (`25×`) | `9.02 ms` (`360×`) |
| `100 × 100` | **`279.57 µs`** | `553.54 µs` (`2.0×`) | `8.08 ms` (`29×`) | `89.06 ms` (`319×`) |
| `1000 × 1` | **`47.62 µs`** | `642.12 µs` (`13×`) | `1.16 ms` (`24×`) | `2.29 ms` (`48×`) |

> \* `reactive_graph` (Leptos 0.7+) is designed to be thread-safe (`Send + Sync` via `Arc<RwLock>`) for multi-threaded SSR and was benchmarked with `ImmediateEffect`; the other crates above are single-threaded (`!Send + !Sync`).
> † `reactive_graph` overflowed default (8 MB) and 64 MB thread stacks on `1 × 1000` due to recursive evaluation and was measured on a 512 MB stack.

### vs `alien-signals` (Node.js 22)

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

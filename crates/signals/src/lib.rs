mod computed;
mod context;
mod effect;
mod flags;
mod future;
mod readable;
mod runtime;
mod scope;
mod signal;
mod system;
mod types;

pub use computed::{Computed, ComputedRef, computed, memo};
pub use context::{has_context, has_local_context, provide_context, use_context};
pub use effect::{
    Effect, EffectContextGuard, batch, count, current_effect, effect, effect_recursive, end_batch,
    on_cleanup, serialize, start_batch, trigger, untrack,
};
pub use future::{Resource, join, poll, resource, spawn};
pub use readable::Readable;
pub use scope::{Scope, cleanup, current_scope, root_scope, scope, scoped};
pub use signal::{Signal, SignalReadGuard, SignalWriteGuard, signal};
pub use types::{LinkKey, NodeKey};

/// Curated everyday imports that avoid colliding with standard/async names
/// like `spawn`, `join`, `poll`, `count`, and internal key types.
pub mod prelude {
    pub use crate::computed::{Computed, computed, memo};
    pub use crate::context::{has_context, has_local_context, provide_context, use_context};
    pub use crate::effect::{
        Effect, batch, current_effect, effect, effect_recursive, on_cleanup, trigger, untrack,
    };
    pub use crate::future::{Resource, resource};
    pub use crate::readable::Readable;
    pub use crate::scope::{Scope, current_scope, root_scope, scope, scoped};
    pub use crate::signal::{Signal, signal};
}

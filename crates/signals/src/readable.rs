/// Common read-only reactive source interface implemented by [`Signal<T>`](crate::Signal)
/// and [`Computed<T>`](crate::Computed).
///
/// Use `impl Readable<Value = T>` in functions or UI components that accept
/// either a writable `Signal<T>` or a derived `Computed<T>` without caring
/// which one the caller passes.
///
/// # Example
///
/// ```rust
/// use samara_signals::prelude::*;
///
/// fn read_twice(src: impl Readable<Value = i32>) -> i32 {
///     src.get() + src.with(|v| *v)
/// }
///
/// let s = signal(3);
/// let c = memo(move || s.get() * 2);
/// assert_eq!(read_twice(s), 6);
/// assert_eq!(read_twice(c), 12);
/// ```
pub trait Readable {
    /// The underlying value type stored in this reactive source.
    type Value: 'static;

    /// Register this source as a dependency of the active subscriber without
    /// reading its value.
    fn track(&self);

    /// Run `f` with a shared reference to the current value, tracking this
    /// source as a dependency of the active subscriber.
    fn with<O>(&self, f: impl FnOnce(&Self::Value) -> O) -> O;

    /// Run `f` with a shared reference to the current value without tracking.
    fn with_untracked<O>(&self, f: impl FnOnce(&Self::Value) -> O) -> O;

    /// Clone and return the current value, tracking this source as a
    /// dependency of the active subscriber.
    fn get(&self) -> Self::Value
    where
        Self::Value: Clone,
    {
        self.with(Clone::clone)
    }

    /// Clone and return the current value without tracking.
    fn get_untracked(&self) -> Self::Value
    where
        Self::Value: Clone,
    {
        self.with_untracked(Clone::clone)
    }
}

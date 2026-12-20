use std::{
    any::{Any, TypeId},
    rc::Rc,
};

use super::ReactiveSystem;

impl ReactiveSystem {
    /// Provide a context value in the current scope.
    ///
    /// Returns any previously stored value for `T` in this scope so the caller
    /// can drop it *after* releasing the `ReactiveSystem` borrow.
    pub fn provide_context<T: 'static>(&mut self, value: T) -> Option<Rc<dyn Any>> {
        let current = self.current_scope.get();
        self.contexts
            .entry(current)
            .or_default()
            .insert(TypeId::of::<T>(), Rc::new(value) as Rc<dyn Any>)
    }

    /// Look up the `Rc<dyn Any>` for `T` in the current or any parent scope.
    /// Returns the `Rc` without calling `T::clone()` so the caller can downcast
    /// and clone *after* releasing the `ReactiveSystem` borrow.
    pub fn get_context_rc<T: 'static>(&self) -> Option<Rc<dyn Any>> {
        let type_id = TypeId::of::<T>();
        let mut current = self.current_scope.get();
        loop {
            if let Some(value) = self
                .contexts
                .get(&current)
                .and_then(|contexts| contexts.get(&type_id))
            {
                return Some(Rc::clone(value));
            }
            match self.nodes.cold(current).parent {
                Some(parent) => current = parent,
                None => return None,
            }
        }
    }

    /// Check if a context of the given type exists in the current or any parent scope.
    ///
    /// This is useful for conditional logic or providing default values.
    ///
    /// # Example
    /// ```rust
    /// # use samara_signals::{has_context, provide_context, scope};
    /// struct Theme(String);
    ///
    /// scope(|| {
    ///     assert!(!has_context::<Theme>());
    ///
    ///     provide_context(Theme(String::from("dark")));
    ///     assert!(has_context::<Theme>());
    /// });
    /// ```
    pub fn has_context<T: 'static>(&self) -> bool {
        let type_id = TypeId::of::<T>();

        // Walk parent chain to check for context existence
        let mut current = self.current_scope.get();
        loop {
            if let Some(contexts) = self.contexts.get(&current)
                && contexts.contains_key(&type_id)
            {
                return true;
            }
            match self.nodes.cold(current).parent {
                Some(parent) => current = parent,
                None => return false,
            }
        }
    }

    /// Check whether the CURRENT scope itself provides a context of this
    /// type — no parent lookup. Distinguishes "provided here" from
    /// "inherited".
    pub fn has_local_context<T: 'static>(&self) -> bool {
        self.contexts
            .get(&self.current_scope.get())
            .is_some_and(|contexts| contexts.contains_key(&TypeId::of::<T>()))
    }
}

//! Type-parameter scope: maps Erlang type-variable names to `ParamId`s.

use std::collections::HashMap;

use rizer_types::ParamId;

/// Scope for type variables introduced by a `-type Name(A, B, ...)`
/// declaration or a `bounded_fun` (`when`) constraint list.
///
/// Maps the Erlang variable name (e.g. `"A"`, `"B"`) to the [`ParamId`]
/// it desugars to inside the surrounding type body. A `-type` binds its
/// LHS parameters by position before the body is lowered, so a reference
/// `A` inside the body resolves to `Param(0)`. A `-spec`'s `when` clause
/// binds each constraint variable to a fresh id before the inner fun is
/// lowered, so references inside the fun's args / return resolve to the
/// same `Param`; the consumer materialising the signature substitutes
/// those params with the constraint bounds.
///
/// Empty when lowering a `-spec` whose only variables come from `when`
/// constraints and whose fun mentions no bound variable.
#[derive(Debug, Default, Clone)]
pub struct TypeParamScope {
    bindings: HashMap<String, ParamId>,
    next: u32,
}

impl TypeParamScope {
    /// An empty scope binding no variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind `name` to a fresh [`ParamId`], returning it. If `name` is
    /// already bound (a duplicate parameter -- malformed but accepted
    /// defensively), the existing id is reused rather than shadowed.
    pub fn bind(&mut self, name: &str) -> ParamId {
        if let Some(&id) = self.bindings.get(name) {
            return id;
        }
        let id = ParamId(self.next);
        self.next += 1;
        self.bindings.insert(name.to_string(), id);
        id
    }

    /// The [`ParamId`] bound to `name`, or `None` if unbound.
    pub fn lookup(&self, name: &str) -> Option<ParamId> {
        self.bindings.get(name).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_by_position_and_looks_up() {
        let mut scope = TypeParamScope::new();
        let a = scope.bind("A");
        let b = scope.bind("B");
        assert_eq!(a, ParamId(0));
        assert_eq!(b, ParamId(1));
        assert_eq!(scope.lookup("A"), Some(ParamId(0)));
        assert_eq!(scope.lookup("B"), Some(ParamId(1)));
        assert_eq!(scope.lookup("C"), None);
    }

    #[test]
    fn rebinding_a_name_reuses_its_id() {
        let mut scope = TypeParamScope::new();
        let first = scope.bind("A");
        let again = scope.bind("A");
        assert_eq!(first, again, "a duplicate name must reuse its id");
        // The next fresh name advances past the reused id, not over it.
        assert_eq!(scope.bind("B"), ParamId(1));
    }
}

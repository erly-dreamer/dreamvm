//! Type-parameter scope: maps Erlang type-variable names to `ParamId`s.

use crate::ParamId;
use erly_symbols::Atom;

/// Scope for type variables introduced by a `-type Name(A, B, ...)`
/// declaration or a `bounded_fun` (`when`) constraint list.
///
/// Maps the Erlang variable name (e.g. `"A"`, `"B"`) to the [`ParamId`]
/// it desugars to inside the surrounding type body. A `-type` binds its
/// LHS parameters by position before the body is lowered, so a reference
/// `A` inside the body resolves to `Param(0)`. A `-spec`'s `when` clause
/// binds each constraint variable to a fresh id before the inner fun is
/// lowered, so references inside the fun's args / return resolve to the
/// same `Param`; the caller materialising the signature substitutes
/// those params with the constraint bounds.
///
/// Starts empty: a `-type` binds its LHS parameters and a `-spec` binds
/// its `when` constraint variables into the scope before the body / fun
/// is lowered, so a scope in use is non-empty whenever those forms bind
/// variables.
#[derive(Debug, Default, Clone)]
pub struct TypeParamScope {
    bindings: Vec<(Atom, ParamId)>,
    next: u32,
}

impl TypeParamScope {
    /// An empty scope binding no variables.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bind `name` to a fresh [`ParamId`], returning it. If `name` is
    /// already bound (a duplicate parameter, malformed but accepted), the
    /// existing id is reused rather than shadowed.
    pub fn bind(&mut self, name: &Atom) -> ParamId {
        if let Some(id) = self.lookup(name) {
            return id;
        }
        let id = ParamId(self.next);
        self.next += 1;
        self.bindings.push((name.clone(), id));
        id
    }

    /// Bind `name` to the declaration position `id` when not already
    /// bound, keeping the body's `Param` ids aligned with declaration
    /// positions. A duplicate formal reuses its first binding (one
    /// variable written at several positions); `self.next` stays above
    /// every assigned id so a later fresh [`Self::bind`] cannot collide.
    pub(crate) fn bind_at(&mut self, name: &Atom, id: ParamId) {
        if self.lookup(name).is_some() {
            return;
        }
        self.bindings.push((name.clone(), id));
        self.next = self.next.max(id.0 + 1);
    }

    /// The [`ParamId`] bound to `name`, or `None` if unbound.
    pub fn lookup(&self, name: &Atom) -> Option<ParamId> {
        self.bindings
            .iter()
            .find_map(|(bound, id)| (bound == name).then_some(*id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binds_by_position_and_looks_up() {
        let mut scope = TypeParamScope::new();
        let a_name = Atom::known("A");
        let b_name = Atom::known("B");
        let c_name = Atom::known("C");
        let a = scope.bind(&a_name);
        let b = scope.bind(&b_name);
        assert_eq!(a, ParamId(0));
        assert_eq!(b, ParamId(1));
        assert_eq!(scope.lookup(&a_name), Some(ParamId(0)));
        assert_eq!(scope.lookup(&b_name), Some(ParamId(1)));
        assert_eq!(scope.lookup(&c_name), None);
    }

    #[test]
    fn rebinding_a_name_reuses_its_id() {
        let mut scope = TypeParamScope::new();
        let a_name = Atom::known("A");
        let b_name = Atom::known("B");
        let first = scope.bind(&a_name);
        let again = scope.bind(&a_name);
        assert_eq!(first, again, "a duplicate name must reuse its id");
        // The next fresh name advances past the reused id, not over it.
        assert_eq!(scope.bind(&b_name), ParamId(1));
    }
}

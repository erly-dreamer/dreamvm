//! Registered-name table for the local DREAM node.
//!
//! Maps atom names to local PIDs, satisfying REG_SEND routing.
//!
//! # OTP background
//!
//! In OTP, registered names are managed by `net_kernel` via `register/2` and
//! `unregister/1` BIFs (`erts/emulator/beam/bif.c`). The table maps an atom to
//! the pid currently holding that registration. DREAM inlines this at the Rust
//! level in `dreamvm-node` for v0.3 (no Erlang-side `net_kernel` process yet).
//!
//! OTP invariants upheld here:
//! - A name may be held by at most one live process at a time.
//! - Registration is rejected if the name is already taken.
//! - Unregistration is a no-op if the name is not present (rather than an error;
//!   callers that need the distinction should call `lookup` first).
//!
//! OTP citation: `lib/kernel/src/net_kernel.erl` `do_register_name/3` and
//! `do_unregister_name/1`.

use std::collections::HashMap;

use erly_symbols::{Atom, Pid as ErlPid};

use crate::error::NodeCoordError;

/// Per-node registered-name table.
///
/// A thin newtype over `HashMap<Atom, ErlPid>` with BEAM-faithful invariants
/// (no duplicate names; single PID per name).
#[derive(Debug, Default)]
pub struct RegisteredNames {
    table: HashMap<Atom, ErlPid>,
}

impl RegisteredNames {
    /// Create an empty registered-name table.
    pub fn new() -> Self {
        Self {
            table: HashMap::new(),
        }
    }

    /// Register `name -> pid`.
    ///
    /// Returns `Err(NameAlreadyRegistered)` if the name is already held by
    /// any process (including `pid` itself, matching OTP's behaviour).
    ///
    /// OTP citation: `net_kernel.erl::do_register_name/3` -- rejects with
    /// `{error, already_registered}` when the name is present in the table.
    pub fn register(&mut self, name: Atom, pid: ErlPid) -> Result<(), NodeCoordError> {
        if self.table.contains_key(&name) {
            return Err(NodeCoordError::NameAlreadyRegistered {
                name: name.as_str().to_owned(),
            });
        }
        self.table.insert(name, pid);
        Ok(())
    }

    /// Unregister `name`.
    ///
    /// Returns `true` if the name was present and removed; `false` if the name
    /// was not registered (callers that need to distinguish can check the
    /// return value; no error is raised for missing names).
    pub fn unregister(&mut self, name: &Atom) -> bool {
        self.table.remove(name).is_some()
    }

    /// Look up the pid registered under `name`.
    ///
    /// Returns `None` if the name is not registered.
    pub fn lookup(&self, name: &Atom) -> Option<&ErlPid> {
        self.table.get(name)
    }

    /// All currently-registered names, sorted alphabetically.
    ///
    /// OTP: `erlang:registered/0` returns a list of all registered atom names.
    pub fn all_names(&self) -> Vec<Atom> {
        let mut names: Vec<Atom> = self.table.keys().cloned().collect();
        names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        names
    }

    /// Number of registered names.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    /// True if no names are registered.
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        s.parse().expect("valid atom")
    }

    fn pid(node: &str, id: u32) -> ErlPid {
        ErlPid::new(atom(node), id, 0, 0)
    }

    #[test]
    fn new_table_is_empty() {
        let t = RegisteredNames::new();
        assert!(t.is_empty());
        assert_eq!(t.len(), 0);
    }

    #[test]
    fn register_and_lookup() {
        let mut t = RegisteredNames::new();
        let p = pid("nonode@nohost", 1);
        t.register(atom("shell"), p.clone())
            .expect("first register must succeed");
        assert_eq!(t.lookup(&atom("shell")), Some(&p));
    }

    #[test]
    fn register_duplicate_is_rejected() {
        let mut t = RegisteredNames::new();
        let p1 = pid("nonode@nohost", 1);
        let p2 = pid("nonode@nohost", 2);
        t.register(atom("shell"), p1)
            .expect("first register must succeed");
        let err = t.register(atom("shell"), p2);
        assert!(matches!(
            err,
            Err(NodeCoordError::NameAlreadyRegistered { .. })
        ));
    }

    #[test]
    fn unregister_returns_true_when_present() {
        let mut t = RegisteredNames::new();
        t.register(atom("kernel"), pid("nonode@nohost", 5))
            .expect("register");
        assert!(t.unregister(&atom("kernel")));
        assert!(t.lookup(&atom("kernel")).is_none());
    }

    #[test]
    fn unregister_returns_false_when_absent() {
        let mut t = RegisteredNames::new();
        assert!(!t.unregister(&atom("nobody")));
    }

    #[test]
    fn all_names_sorted() {
        let mut t = RegisteredNames::new();
        t.register(atom("zoo"), pid("n@h", 1)).expect("r1");
        t.register(atom("alpha"), pid("n@h", 2)).expect("r2");
        t.register(atom("mid"), pid("n@h", 3)).expect("r3");
        let names = t.all_names();
        assert_eq!(names[0].as_str(), "alpha");
        assert_eq!(names[1].as_str(), "mid");
        assert_eq!(names[2].as_str(), "zoo");
    }

    #[test]
    fn lookup_missing_returns_none() {
        let t = RegisteredNames::new();
        assert!(t.lookup(&atom("undefined")).is_none());
    }

    #[test]
    fn register_after_unregister_succeeds() {
        let mut t = RegisteredNames::new();
        let p1 = pid("nonode@nohost", 1);
        let p2 = pid("nonode@nohost", 2);
        t.register(atom("shell"), p1).expect("first register");
        t.unregister(&atom("shell"));
        t.register(atom("shell"), p2.clone())
            .expect("re-register after unregister must succeed");
        assert_eq!(t.lookup(&atom("shell")), Some(&p2));
    }
}

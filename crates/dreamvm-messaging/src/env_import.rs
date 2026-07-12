//! [`EnvImportHost`] -- the IN-SCHEDULER host for typed BEAM imports
//! (`docs/rust-interop/06-imports.md`, ADR 0029; substrate delta R6).
//!
//! `06-imports.md` names two call CONTEXTS that can run an `#[import]`'s MFA:
//! the off-VM `Node` (which always evals -- Rung 0), and "later, an in-scheduler
//! `Env` host". This is that host, and it is the one that can honour
//! `#[import(inline)]` (Rung 1): it runs the callee on the CALLER's own process,
//! reductions, and fate, through [`Env::apply`].
//!
//! # Why this lives in `dreamvm-messaging`
//!
//! Its natural home is next to [`Env`](dreamvm_bif_traits::Env), in
//! `dreamvm-bif-traits` -- but that crate does not depend on `dreamvm-nif`, and
//! adding the edge perturbs error-type inference in BIF crates two hops
//! downstream (`dreamvm-bif-crypto` stops compiling). `dreamvm-messaging` is the
//! one crate that ALREADY bridges both worlds -- `EnvOps` from `dreamvm-bif-traits`
//! and the codec from `dreamvm-nif` -- which is exactly the bridge an import host
//! is, so it lands here at zero new edges.
//!
//! # Why `RefCell`
//!
//! [`ImportHost::invoke_import`] takes `&self` (the generated import wrapper
//! holds the host by shared reference), while [`Env::apply`] needs `&mut`. The
//! borrow is uncontended by construction -- an import call is not re-entrant into
//! this host from the same thread while the `apply` is running, because the
//! applied code runs on the interpreter's own dispatch loop, not through this
//! type -- so a `RefCell` is the honest, checked way to bridge the two. A
//! double-borrow would be a real invariant violation, and it would panic loudly
//! rather than silently aliasing.
//!
//! # The R6 fault contract
//!
//! `Env::apply` runs the callee INLINE, on the caller's stack. A callee that
//! tries to suspend (a `receive`, a trap) has nowhere to park, so the
//! interpreter raises the catchable `error:{inline_apply_suspended, {M, F, A}}`.
//! This host recognises that reason STRUCTURALLY and surfaces it as
//! [`ImportInfraError::InlineSuspended`], so the Rust caller gets a typed
//! "demote this import off `inline`" rather than an opaque crash. Likewise an
//! `undef` (the target is not exported -- a stale reload dropped it) surfaces as
//! [`ImportInfraError::Undef`], matched on the reason's SHAPE naming this
//! import's own target, never on a rendered string.

use std::cell::RefCell;

use dreamvm_error::Exception;
use dreamvm_nif::imports::{BeamImportRegistration, ImportHost, ImportInfraError};
use dreamvm_nif::{BeamException, OwnedTerm};
use dreamvm_term::{AtomIndex, FunClosure, FunKind, ReprView, Term};

use dreamvm_bif_traits::EnvOps;

/// The in-scheduler [`ImportHost`]: runs an `#[import]`'s MFA through
/// [`Env::apply`] on the calling process.
///
/// Built from the `&mut dyn EnvOps` a `#[bif(wants_env = true)]` body holds:
///
/// ```ignore
/// let host = EnvImportHost::new(env);
/// let w = rules::weight(&host, token)?;   // #[import(inline)] -- Rung 1
/// ```
///
/// Every import runs INLINE here, whatever `reg.inline` says: an in-scheduler
/// BIF body cannot suspend (the `NoSuspend` pole), so it cannot wait for an
/// eval-backed helper process to answer. An import declared WITHOUT `inline`
/// (Rung 0, eval-backed) therefore still executes on the caller's reductions in
/// this context -- which is a stricter contract than the author asked for, not a
/// looser one, and a callee that suspends says so loudly via the R6 fault rather
/// than silently misbehaving.
pub struct EnvImportHost<'e> {
    env: RefCell<&'e mut dyn EnvOps>,
}

impl<'e> EnvImportHost<'e> {
    /// Wrap the `Env` a BIF body holds as an import host.
    pub fn new(env: &'e mut dyn EnvOps) -> Self {
        Self {
            env: RefCell::new(env),
        }
    }
}

impl ImportHost for EnvImportHost<'_> {
    fn invoke_import(
        &self,
        reg: &BeamImportRegistration,
        args: &[Term],
    ) -> Result<Term, ImportInfraError> {
        let fun = external_fun(reg);
        let outcome = self.env.borrow_mut().apply(&fun, args);
        match outcome {
            Ok(term) => Ok(term),
            Err(exc) => Err(classify(&exc, reg)),
        }
    }
}

/// The `fun M:F/A` term [`Env::apply`] applies. An EXTERNAL fun carries no
/// label (the interpreter resolves the MFA at call time), so a target that is
/// not exported raises `undef` there rather than being mis-detected here.
fn external_fun(reg: &BeamImportRegistration) -> Term {
    Term::fun(FunClosure {
        module: AtomIndex::pack(atom(reg.module), 0, 0),
        function: AtomIndex::pack(atom(reg.function), 0, 0),
        arity: reg.arity,
        fun_label: u32::MAX,
        env: Vec::new(),
        index: 0,
        old_uniq: 0,
        new_uniq: None,
        kind: FunKind::External,
        creator: None,
    })
}

/// Map the raised exception onto the import boundary's typed error.
///
/// Both special shapes are recognised STRUCTURALLY -- from the reason term, and
/// only when it names THIS import's own target. A callee that itself hit an
/// `undef` deeper in its call chain is the callee's raised exception, not a
/// stale import target, which is the same discipline `Node`'s import host
/// applies.
fn classify(exc: &Exception, reg: &BeamImportRegistration) -> ImportInfraError {
    if let Some(err) = inline_suspended(&exc.value, reg) {
        return err;
    }
    if undef_names_target(&exc.value, reg) {
        return ImportInfraError::Undef {
            module: reg.module.to_string(),
            function: reg.function.to_string(),
            arity: reg.arity,
        };
    }
    ImportInfraError::Raised(beam_exception(exc))
}

fn beam_exception(exc: &Exception) -> BeamException {
    let stacktrace = exc
        .captured_stack
        .as_deref()
        .cloned()
        .unwrap_or_else(Term::nil);
    BeamException {
        class: exc.class,
        reason: OwnedTerm::from_raw(&exc.value),
        stacktrace: OwnedTerm::from_raw(&stacktrace),
    }
}

/// `{inline_apply_suspended, {M, F, A}}` naming this import's target -- the R6
/// fault: the callee tried to park while running on the caller's own stack.
fn inline_suspended(reason: &Term, reg: &BeamImportRegistration) -> Option<ImportInfraError> {
    let ReprView::Tuple(elems) = reason.view() else {
        return None;
    };
    if elems.len() != 2 || !is_atom(&elems[0], "inline_apply_suspended") {
        return None;
    }
    let ReprView::Tuple(mfa) = elems[1].view() else {
        return None;
    };
    if mfa.len() != 3 || !is_atom(&mfa[0], reg.module) || !is_atom(&mfa[1], reg.function) {
        return None;
    }
    Some(ImportInfraError::InlineSuspended {
        module: reg.module.to_string(),
        function: reg.function.to_string(),
        arity: reg.arity,
    })
}

/// `{undef, [{M, F, _, _} | _]}` whose HEAD stacktrace frame names this import's
/// own target -- i.e. the callee is missing, not something the callee called.
fn undef_names_target(reason: &Term, reg: &BeamImportRegistration) -> bool {
    let ReprView::Tuple(elems) = reason.view() else {
        return false;
    };
    if elems.len() != 2 || !is_atom(&elems[0], "undef") {
        return false;
    }
    let ReprView::Cons(head, _tail) = elems[1].view() else {
        return false;
    };
    let ReprView::Tuple(frame) = head.view() else {
        return false;
    };
    frame.len() >= 2 && is_atom(&frame[0], reg.module) && is_atom(&frame[1], reg.function)
}

fn is_atom(term: &Term, name: &str) -> bool {
    matches!(term.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

/// Intern an MFA atom. Content-addressed, so no VM atom table is needed.
fn atom(name: &str) -> erly_symbols::Atom {
    erly_symbols::Atom::from_utf8(name.as_bytes()).expect("an MFA name is a valid atom")
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEIGHT: BeamImportRegistration = BeamImportRegistration {
        module: "Elixir.Tokenboard.Rules",
        function: "weight",
        arity: 1,
        inline: true,
    };

    fn atom_term(s: &str) -> Term {
        Term::atom(atom(s))
    }

    /// The applied term is an EXTERNAL `fun M:F/A` -- the shape `Env::apply`
    /// resolves by MFA at call time (a local fun would need a label this host
    /// has no way to know).
    #[test]
    fn the_applied_term_is_an_external_fun_naming_the_target() {
        let fun = external_fun(&WEIGHT);
        let ReprView::Fun(c) = fun.view() else {
            panic!("an import must apply a FUN term");
        };
        assert_eq!(c.kind, FunKind::External);
        assert_eq!(c.module.atom().as_str(), "Elixir.Tokenboard.Rules");
        assert_eq!(c.function.atom().as_str(), "weight");
        assert_eq!(c.arity, 1);
    }

    /// The R6 fault: a callee that suspended on the caller's stack becomes the
    /// typed `InlineSuspended`, which is the caller's cue to demote the import
    /// off `inline` -- not an opaque crash.
    #[test]
    fn an_inline_apply_suspended_reason_becomes_the_typed_r6_fault() {
        let mfa = Term::tuple(vec![
            atom_term("Elixir.Tokenboard.Rules"),
            atom_term("weight"),
            Term::int(1),
        ]);
        let reason = Term::tuple(vec![atom_term("inline_apply_suspended"), mfa]);
        let exc = Exception::error(reason);

        match classify(&exc, &WEIGHT) {
            ImportInfraError::InlineSuspended { function, .. } => assert_eq!(function, "weight"),
            other => panic!("R6 fault must be typed, got {other:?}"),
        }
    }

    /// An `undef` naming the target is a STALE IMPORT, matched on the reason's
    /// shape.
    #[test]
    fn an_undef_naming_the_target_becomes_undef() {
        let frame = Term::tuple(vec![
            atom_term("Elixir.Tokenboard.Rules"),
            atom_term("weight"),
            Term::int(1),
            Term::nil(),
        ]);
        let reason = Term::tuple(vec![atom_term("undef"), Term::cons(frame, Term::nil())]);
        match classify(&Exception::error(reason), &WEIGHT) {
            ImportInfraError::Undef { function, .. } => assert_eq!(function, "weight"),
            other => panic!("a missing target must be Undef, got {other:?}"),
        }
    }

    /// ...but an `undef` raised DEEPER (the callee called something missing) is
    /// the callee's own crash, not a stale import target. Getting this wrong
    /// would tell an author to fix an import that is perfectly fine.
    #[test]
    fn an_undef_from_deeper_in_the_callee_is_a_crash_not_a_stale_target() {
        let frame = Term::tuple(vec![
            atom_term("some_other_module"),
            atom_term("helper"),
            Term::int(0),
            Term::nil(),
        ]);
        let reason = Term::tuple(vec![atom_term("undef"), Term::cons(frame, Term::nil())]);
        match classify(&Exception::error(reason), &WEIGHT) {
            ImportInfraError::Raised(_) => {}
            other => panic!("a deeper undef is the CALLEE's crash, got {other:?}"),
        }
    }

    /// An ordinary raise is an ordinary crash.
    #[test]
    fn any_other_reason_is_a_crash() {
        match classify(&Exception::error(atom_term("badarith")), &WEIGHT) {
            ImportInfraError::Raised(exception) => {
                assert!(format!("{:?}", exception.reason).contains("badarith"));
            }
            other => panic!("expected Raised, got {other:?}"),
        }
    }
}

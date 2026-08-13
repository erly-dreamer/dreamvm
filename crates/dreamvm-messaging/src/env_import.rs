//! The in-scheduler host for typed BEAM imports.
//!
//! [`EnvImportHost`] lets an `#[import(inline)]` wrapper apply its target on the
//! calling BEAM process through [`EnvOps::apply`]. The callee shares that
//! process's reductions and failure boundary.
//!
//! # Borrowing
//!
//! [`InlineImportHost::invoke_import_inline`] takes `&self` (the generated
//! wrapper holds the host by shared reference), while [`EnvOps::apply`] needs
//! `&mut`. A `RefCell` performs that checked borrow. Calls are not re-entrant
//! through this host while the interpreter applies the target, so a double
//! borrow indicates an internal invariant violation.
//!
//! # Suspension
//!
//! `EnvOps::apply` runs the callee inline on the caller's stack. A callee that
//! tries to suspend (a `receive`, a trap) has nowhere to park, so the
//! interpreter raises the catchable `error:{inline_apply_suspended, {M, F, A}}`.
//! This host recognises that reason structurally and surfaces it as
//! [`ImportError::InlineSuspended`], so the Rust caller gets a typed
//! instruction to remove `inline` rather than an opaque crash. Likewise an
//! `undef` (the target is not exported, e.g. a stale reload dropped it) surfaces
//! as [`ImportError::Undef`], matched from the `undef` reason atom and the first
//! captured stack frame naming this import's target, never from rendered text.

use std::cell::RefCell;

use dreamvm_error::{Class, Exception};
use dreamvm_nif::imports::{BeamImportRegistration, ImportError, InlineImportHost};
use dreamvm_nif::{BeamException, OwnedTerm};
use dreamvm_term::{AtomIndex, FunClosure, FunKind, ReprView, Term};

use dreamvm_bif_traits::EnvOps;

/// The in-scheduler [`InlineImportHost`]: runs an `#[import(inline)]` MFA through
/// [`EnvOps::apply`] on the calling process.
///
/// Built from the `&mut dyn EnvOps` a `#[bif(wants_env = true)]` body holds:
///
/// ```ignore
/// let host = EnvImportHost::new(env);
/// let w = rules::weight(&host, token)?;
/// ```
///
/// Plain `#[import]` wrappers do not accept this host. They require `Node` and
/// run on an isolated BEAM process instead. The trait split makes the execution
/// choice part of the generated Rust signature rather than a convention.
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

impl InlineImportHost for EnvImportHost<'_> {
    fn invoke_import_inline(
        &self,
        reg: &BeamImportRegistration,
        args: &[Term],
    ) -> Result<Term, ImportError> {
        let fun = external_fun(reg);
        let outcome = self.env.borrow_mut().apply(&fun, args);
        match outcome {
            Ok(term) => Ok(term),
            Err(exc) => Err(classify(&exc, reg)),
        }
    }
}

/// The `fun M:F/A` term [`Env::apply`] applies. An external fun carries no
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
        old_index: 0,
        old_uniq: 0,
        new_uniq: None,
        kind: FunKind::External,
        creator: None,
    })
}

/// Map the raised exception onto the import boundary's typed error.
///
/// Inline suspension is recognized from its reason term. An `undef` is typed
/// only when its first captured stack frame names this import's exact MFA. A
/// failure deeper in the callee remains the callee's raised exception, matching
/// the isolated import hosts.
fn classify(exc: &Exception, reg: &BeamImportRegistration) -> ImportError {
    if exc.class == Class::Error
        && let Some(err) = inline_suspended(&exc.value, reg)
    {
        return err;
    }
    if undef_names_target(exc, reg) {
        return ImportError::Undef {
            module: reg.module.to_string(),
            function: reg.function.to_string(),
            arity: reg.arity,
        };
    }
    ImportError::Raised(beam_exception(exc))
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

/// Recognize `{inline_apply_suspended, {M, F, A}}` for this import target.
fn inline_suspended(reason: &Term, reg: &BeamImportRegistration) -> Option<ImportError> {
    let ReprView::Tuple(elems) = reason.view() else {
        return None;
    };
    if elems.len() != 2 || !is_atom(&elems[0], "inline_apply_suspended") {
        return None;
    }
    let ReprView::Tuple(mfa) = elems[1].view() else {
        return None;
    };
    if mfa.len() != 3
        || !is_atom(&mfa[0], reg.module)
        || !is_atom(&mfa[1], reg.function)
        || mfa[2].as_int() != Some(i64::from(reg.arity))
    {
        return None;
    }
    Some(ImportError::InlineSuspended {
        module: reg.module.to_string(),
        function: reg.function.to_string(),
        arity: reg.arity,
    })
}

/// `error:undef` whose first captured stack frame names this import's own
/// target, rather than a missing function called deeper in the callee.
fn undef_names_target(exc: &Exception, reg: &BeamImportRegistration) -> bool {
    if exc.class != Class::Error || !is_atom(&exc.value, "undef") {
        return false;
    }
    let Some(stacktrace) = exc.captured_stack.as_deref() else {
        return false;
    };
    let ReprView::Cons(head, _) = stacktrace.view() else {
        return false;
    };
    let ReprView::Tuple(frame) = head.view() else {
        return false;
    };
    frame.len() >= 3
        && is_atom(&frame[0], reg.module)
        && is_atom(&frame[1], reg.function)
        && frame_arity_matches(&frame[2], reg.arity)
}

/// Stacktrace frames carry either the arity or the argument list in position
/// three. Both forms identify the missing MFA exactly.
fn frame_arity_matches(term: &Term, expected: u32) -> bool {
    if term.as_int() == Some(i64::from(expected)) {
        return true;
    }

    let mut len = 0_u32;
    let mut cur = term;
    loop {
        match cur.view() {
            ReprView::Nil => return len == expected,
            ReprView::Cons(_, tail) => {
                let Some(next) = len.checked_add(1) else {
                    return false;
                };
                len = next;
                cur = tail;
            }
            _ => return false,
        }
    }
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

    const OTP_TRANSCRIPT: &[u8] = include_bytes!("../tests/fixtures/messaging_oracle.etf");

    const WEIGHT: BeamImportRegistration = BeamImportRegistration {
        module: "Elixir.Tokenboard.Rules",
        function: "weight",
        arity: 1,
        inline: true,
    };

    fn atom_term(s: &str) -> Term {
        Term::atom(atom(s))
    }

    fn undef_with_top_frame(module: &str, function: &str, args_or_arity: Term) -> Exception {
        let frame = Term::tuple(vec![
            atom_term(module),
            atom_term(function),
            args_or_arity,
            Term::nil(),
        ]);
        let mut exception = Exception::undef_no_interner();
        exception.captured_stack = Some(Box::new(Term::cons(frame, Term::nil())));
        exception
    }

    fn otp_undef_exception() -> Exception {
        let transcript = dreamvm_etf::binary_to_term(OTP_TRANSCRIPT)
            .expect("decode the committed OTP messaging transcript");
        let mut cursor = &transcript;
        let undef = loop {
            let ReprView::Cons(entry, tail) = cursor.view() else {
                panic!("OTP messaging transcript must contain an undef entry");
            };
            let ReprView::Tuple(fields) = entry.view() else {
                panic!("OTP messaging transcript entries must be tuples");
            };
            if fields[0].as_atom().map(|atom| atom.atom().as_str()) == Some("undef") {
                break &fields[1];
            }
            cursor = tail;
        };
        let ReprView::Tuple(fields) = undef.view() else {
            panic!("OTP undef capture must be {{Class, Reason, Stacktrace}}");
        };
        assert!(is_atom(&fields[0], "error"));
        let mut exception = Exception::error(fields[1].clone());
        exception.captured_stack = Some(Box::new(fields[2].clone()));
        exception
    }

    /// The applied term is an external `fun M:F/A`, the shape `Env::apply`
    /// resolves by MFA at call time (a local fun would need a label this host
    /// has no way to know).
    #[test]
    fn the_applied_term_is_an_external_fun_naming_the_target() {
        let fun = external_fun(&WEIGHT);
        let ReprView::Fun(c) = fun.view() else {
            panic!("an import must apply a fun term");
        };
        assert_eq!(c.kind, FunKind::External);
        assert_eq!(c.module.atom().as_str(), "Elixir.Tokenboard.Rules");
        assert_eq!(c.function.atom().as_str(), "weight");
        assert_eq!(c.arity, 1);
    }

    /// A callee that suspends on the caller's stack becomes the typed
    /// `InlineSuspended` error, which tells the caller to remove `inline`.
    #[test]
    fn an_inline_apply_suspended_reason_becomes_a_typed_error() {
        let mfa = Term::tuple(vec![
            atom_term("Elixir.Tokenboard.Rules"),
            atom_term("weight"),
            Term::int(1),
        ]);
        let reason = Term::tuple(vec![atom_term("inline_apply_suspended"), mfa]);
        let exc = Exception::error(reason);

        match classify(&exc, &WEIGHT) {
            ImportError::InlineSuspended { function, .. } => assert_eq!(function, "weight"),
            other => panic!("inline suspension must be typed, got {other:?}"),
        }
    }

    #[test]
    fn inline_suspension_for_another_arity_remains_a_raise() {
        let mfa = Term::tuple(vec![
            atom_term("Elixir.Tokenboard.Rules"),
            atom_term("weight"),
            Term::int(2),
        ]);
        let reason = Term::tuple(vec![atom_term("inline_apply_suspended"), mfa]);

        assert!(matches!(
            classify(&Exception::error(reason), &WEIGHT),
            ImportError::Raised(_)
        ));
    }

    #[test]
    fn a_thrown_inline_suspension_tuple_remains_a_raise() {
        let mfa = Term::tuple(vec![
            atom_term("Elixir.Tokenboard.Rules"),
            atom_term("weight"),
            Term::int(1),
        ]);
        let reason = Term::tuple(vec![atom_term("inline_apply_suspended"), mfa]);

        assert!(matches!(
            classify(&Exception::throw(reason), &WEIGHT),
            ImportError::Raised(_)
        ));
    }

    /// An `undef` whose captured top frame names the target is a stale import.
    #[test]
    fn an_undef_naming_the_target_becomes_undef() {
        let exception = undef_with_top_frame("Elixir.Tokenboard.Rules", "weight", Term::int(1));
        match classify(&exception, &WEIGHT) {
            ImportError::Undef { function, .. } => assert_eq!(function, "weight"),
            other => panic!("a missing target must be Undef, got {other:?}"),
        }
    }

    #[test]
    fn an_undef_frame_with_arguments_names_the_target_arity() {
        let args = Term::cons(atom_term("token"), Term::nil());
        let exception = undef_with_top_frame("Elixir.Tokenboard.Rules", "weight", args);

        assert!(matches!(
            classify(&exception, &WEIGHT),
            ImportError::Undef { .. }
        ));
    }

    /// OTP reports the missing target as the first stack frame, with the
    /// argument list in position three. The import boundary uses that exact
    /// frame to distinguish a stale target from an undef raised deeper inside
    /// a valid callee.
    #[test]
    fn otp_undef_stack_names_the_missing_import_target() {
        match classify(&otp_undef_exception(), &WEIGHT) {
            ImportError::Undef {
                module,
                function,
                arity,
            } => {
                assert_eq!(module, WEIGHT.module);
                assert_eq!(function, WEIGHT.function);
                assert_eq!(arity, WEIGHT.arity);
            }
            other => panic!("OTP's missing-MFA stack must classify as Undef, got {other:?}"),
        }
    }

    #[test]
    fn an_undef_for_another_arity_remains_a_raise() {
        let exception = undef_with_top_frame("Elixir.Tokenboard.Rules", "weight", Term::int(2));

        assert!(matches!(
            classify(&exception, &WEIGHT),
            ImportError::Raised(_)
        ));
    }

    /// An `undef` raised by something the callee called is
    /// the callee's own crash, not a stale import target. Getting this wrong
    /// would tell an author to fix an import that is perfectly fine.
    #[test]
    fn an_undef_from_deeper_in_the_callee_is_a_crash_not_a_stale_target() {
        let exception = undef_with_top_frame("some_other_module", "helper", Term::int(0));
        match classify(&exception, &WEIGHT) {
            ImportError::Raised(_) => {}
            other => panic!("a deeper undef is the callee's crash, got {other:?}"),
        }
    }

    /// An ordinary raise is an ordinary crash.
    #[test]
    fn any_other_reason_is_a_crash() {
        match classify(&Exception::error(atom_term("badarith")), &WEIGHT) {
            ImportError::Raised(exception) => {
                assert!(format!("{:?}", exception.reason).contains("badarith"));
            }
            other => panic!("expected Raised, got {other:?}"),
        }
    }
}

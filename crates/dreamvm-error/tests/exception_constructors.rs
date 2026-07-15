//! Public-contract tests for BEAM exception construction.

use dreamvm_error::{Class, Exception};
use dreamvm_term::{ReprView, Term};

type AtomExceptionCase = (&'static str, u8, fn() -> Exception);

fn atom_name(term: &Term) -> Option<&str> {
    match term.view() {
        ReprView::Atom(atom) => Some(atom.atom().as_str()),
        _ => None,
    }
}

fn assert_atom_exception(exception: Exception, atom: &str, code: u8) {
    assert_eq!(exception.class, Class::Error);
    assert_eq!(atom_name(&exception.value), Some(atom));
    assert_eq!(exception.flags.reason_code_index(), code);
    assert!(exception.flags.is_savetrace());
    assert!(exception.flags.is_log());
}

fn assert_tagged_exception(exception: Exception, tag: &str, value: &Term, code: u8) {
    assert_eq!(exception.class, Class::Error);
    assert_eq!(exception.flags.reason_code_index(), code);
    match exception.value.view() {
        ReprView::Tuple(elements) if elements.len() == 2 => {
            assert_eq!(atom_name(&elements[0]), Some(tag));
            assert_eq!(&elements[1], value);
        }
        other => panic!("expected {{{tag}, Value}}, got {other:?}"),
    }
}

#[test]
fn atom_reason_constructors_preserve_otp_codes() {
    let cases: [AtomExceptionCase; 9] = [
        ("badarg", 3, Exception::badarg),
        ("badarith", 4, Exception::badarith),
        ("function_clause", 6, Exception::function_clause),
        ("if_clause", 8, Exception::if_clause),
        ("undef", 9, Exception::undef),
        ("timeout_value", 12, Exception::timeout_value),
        ("noproc", 13, Exception::noproc),
        ("notalive", 14, Exception::notalive),
        ("system_limit", 15, Exception::system_limit),
    ];

    for (atom, code, constructor) in cases {
        assert_atom_exception(constructor(), atom, code);
    }
    assert_atom_exception(Exception::notsup(), "notsup", 17);
}

#[test]
fn tagged_reason_constructors_preserve_otp_codes() {
    let value = Term::int(42);
    let cases: [(&str, u8, Exception); 7] = [
        ("badmatch", 5, Exception::badmatch(value.clone())),
        ("case_clause", 7, Exception::case_clause(value.clone())),
        ("try_clause", 16, Exception::try_clause(value.clone())),
        ("badmap", 18, Exception::badmap(value.clone())),
        ("badkey", 19, Exception::badkey(value.clone())),
        ("badrecord", 20, Exception::badrecord(value.clone())),
        ("badfield", 21, Exception::badfield(value.clone())),
    ];

    for (tag, code, exception) in cases {
        assert_tagged_exception(exception, tag, &value, code);
    }
    assert_tagged_exception(Exception::novalue(value.clone()), "novalue", &value, 22);
    assert_tagged_exception(Exception::badfun(value.clone()), "badfun", &value, 10);
}

#[test]
fn badarity_keeps_the_fun_and_argument_list() {
    let fun = Term::int(7);
    let args = Term::cons(Term::int(1), Term::nil());
    let exception = Exception::badarity(fun.clone(), args.clone());

    assert_eq!(exception.flags.reason_code_index(), 11);
    let ReprView::Tuple(outer) = exception.value.view() else {
        panic!("badarity reason must be a tuple");
    };
    assert_eq!(atom_name(&outer[0]), Some("badarity"));
    let ReprView::Tuple(inner) = outer[1].view() else {
        panic!("badarity payload must be {{Fun, Args}}");
    };
    assert_eq!(inner, &[fun, args]);
}

#[test]
fn nocatch_is_a_generic_error_reason() {
    let value = Term::int(42);
    let exception = Exception::nocatch(value.clone());

    assert_tagged_exception(exception, "nocatch", &value, 0);
}

#[test]
fn generic_classes_keep_their_reason_and_primary_flags() {
    let reason = Term::int(42);

    let error = Exception::error(reason.clone());
    assert_eq!(error.class, Class::Error);
    assert_eq!(error.value, reason);
    assert!(error.flags.is_savetrace());
    assert!(error.flags.is_log());

    let exit = Exception::exit(reason.clone());
    assert_eq!(exit.class, Class::Exit);
    assert_eq!(exit.value, reason);
    assert!(exit.flags.is_savetrace());
    assert!(!exit.flags.is_log());

    let thrown = Exception::throw(reason.clone());
    assert_eq!(thrown.class, Class::Throw);
    assert_eq!(thrown.value, reason);
    assert!(thrown.flags.is_savetrace());
    assert!(thrown.flags.is_thrown());
}

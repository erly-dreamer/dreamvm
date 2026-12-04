//! Unit tests: per-error-variant coverage and per-property happy-path tests.

use erly_etf::{EtfFloat, Term};
use erly_release::app_resource::{
    AppResourceError, MaxLimit, TermDescription, Vsn, from_source_bytes, from_term, render,
};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_utf8(s.as_bytes()).unwrap())
}

fn charlist(s: &str) -> Term {
    let elements: Vec<Term> = s.bytes().map(Term::SmallInteger).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn atom_list(names: &[&str]) -> Term {
    let elements: Vec<Term> = names.iter().map(|s| atom(s)).collect();
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

fn nil() -> Term {
    Term::Nil
}

/// Build a minimal well-formed `{application, Name, []}` 3-tuple.
fn minimal_app_tuple(name: &str) -> Term {
    tuple(vec![atom("application"), atom(name), nil()])
}

/// Build a `{application, Name, Properties}` 3-tuple with specific properties.
fn app_tuple(name: &str, props: Vec<Term>) -> Term {
    let prop_list = if props.is_empty() {
        nil()
    } else {
        Term::List {
            elements: props,
            tail: Box::new(Term::Nil),
        }
    };
    tuple(vec![atom("application"), atom(name), prop_list])
}

fn kv(key: &str, val: Term) -> Term {
    tuple(vec![atom(key), val])
}

// ---------------------------------------------------------------------------
// Error variant: NotApplicationTuple
// ---------------------------------------------------------------------------

#[test]
fn err_not_application_tuple_bare_atom() {
    let term = atom("whatever");
    match from_term(term) {
        Err(AppResourceError::NotApplicationTuple { got }) => {
            assert_eq!(got, TermDescription::Atom("whatever".to_string()));
        }
        other => panic!("expected NotApplicationTuple, got {other:?}"),
    }
}

#[test]
fn err_not_application_tuple_wrong_arity() {
    let term = tuple(vec![atom("application"), atom("foo")]);
    match from_term(term) {
        Err(AppResourceError::NotApplicationTuple { got }) => {
            assert_eq!(got, TermDescription::Tuple(2));
        }
        other => panic!("expected NotApplicationTuple, got {other:?}"),
    }
}

#[test]
fn err_not_application_tuple_wrong_tag() {
    // First element is not the atom `application`; the diagnostic
    // describes the whole 3-tuple that was rejected.
    let term = tuple(vec![atom("release"), atom("foo"), nil()]);
    match from_term(term) {
        Err(AppResourceError::NotApplicationTuple { got }) => {
            assert_eq!(got, TermDescription::Tuple(3));
        }
        other => panic!("expected NotApplicationTuple, got {other:?}"),
    }
}

#[test]
fn err_not_application_tuple_integer_tag() {
    let term = tuple(vec![Term::SmallInteger(1), atom("foo"), nil()]);
    match from_term(term) {
        Err(AppResourceError::NotApplicationTuple { got }) => {
            assert_eq!(got, TermDescription::Tuple(3));
        }
        other => panic!("expected NotApplicationTuple, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Error variant: NameNotAtom
// ---------------------------------------------------------------------------

#[test]
fn err_name_not_atom_string() {
    let term = tuple(vec![atom("application"), charlist("foo"), nil()]);
    assert!(matches!(
        from_term(term),
        Err(AppResourceError::NameNotAtom { .. })
    ));
}

#[test]
fn err_name_not_atom_integer() {
    let term = tuple(vec![atom("application"), Term::SmallInteger(42), nil()]);
    assert!(matches!(
        from_term(term),
        Err(AppResourceError::NameNotAtom { .. })
    ));
}

// ---------------------------------------------------------------------------
// Error variant: PropertiesNotList
// ---------------------------------------------------------------------------

#[test]
fn err_properties_not_list_atom() {
    let term = tuple(vec![atom("application"), atom("foo"), atom("bad")]);
    assert!(matches!(
        from_term(term),
        Err(AppResourceError::PropertiesNotList { .. })
    ));
}

#[test]
fn err_properties_not_list_improper() {
    let term = tuple(vec![
        atom("application"),
        atom("foo"),
        Term::List {
            elements: vec![kv("vsn", charlist("1.0"))],
            tail: Box::new(atom("improper_tail")),
        },
    ]);
    assert!(matches!(
        from_term(term),
        Err(AppResourceError::PropertiesNotList { .. })
    ));
}

// ---------------------------------------------------------------------------
// Error variant: PropertyNotKeyValue
// ---------------------------------------------------------------------------

#[test]
fn err_property_not_key_value_bare_atom() {
    let term = app_tuple("foo", vec![atom("not_a_kv")]);
    assert!(matches!(
        from_term(term),
        Err(AppResourceError::PropertyNotKeyValue { .. })
    ));
}

#[test]
fn err_property_not_key_value_triple() {
    let term = app_tuple(
        "foo",
        vec![tuple(vec![atom("k"), atom("v"), atom("extra")])],
    );
    assert!(matches!(
        from_term(term),
        Err(AppResourceError::PropertyNotKeyValue { .. })
    ));
}

#[test]
fn err_property_not_key_value_key_not_atom() {
    // Key is an integer, not an atom. The diagnostic must carry the typed
    // variant AND name the actual problem (a non-atom key), not the tuple
    // shape: reverting the wording fix makes the text assertion fail.
    let term = app_tuple("foo", vec![tuple(vec![Term::SmallInteger(1), nil()])]);
    let err = from_term(term).unwrap_err();
    assert!(
        matches!(err, AppResourceError::PropertyNotKeyValue { .. }),
        "expected PropertyNotKeyValue, got {err:?}"
    );
    assert!(
        err.to_string().contains("atom key"),
        "diagnostic must name the non-atom key problem: {err}"
    );
}

/// OTP's application_controller rejects a duplicate environment parameter
/// name when the application is loaded (`check_para/2` -> "duplicate
/// parameter"), so an `.app` carrying one never loads; the typed parse
/// must reject it at the same admission boundary rather than silently
/// keep one of the two values.
#[test]
fn err_env_duplicate_parameter_rejected() {
    let term = app_tuple(
        "foo",
        vec![kv(
            "env",
            Term::List {
                elements: vec![
                    tuple(vec![atom("a"), Term::SmallInteger(1)]),
                    tuple(vec![atom("b"), Term::SmallInteger(2)]),
                    tuple(vec![atom("a"), Term::SmallInteger(3)]),
                ],
                tail: Box::new(nil()),
            },
        )],
    );
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape {
            property, detail, ..
        }) => {
            assert_eq!(property, "env");
            assert_eq!(detail, "duplicate environment parameter");
        }
        other => panic!("expected PropertyValueShape for duplicate env key, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Error variant: PropertyValueShape
// ---------------------------------------------------------------------------

#[test]
fn err_modules_not_list() {
    // The outer container is an atom, not a list: the value-shape error
    // must reject the container itself.
    let term = app_tuple("foo", vec![kv("modules", atom("not_a_list"))]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape {
            property,
            detail,
            got,
        }) => {
            assert_eq!(property, "modules");
            assert_eq!(detail, "expected a proper list");
            assert_eq!(got, TermDescription::Atom("not_a_list".to_string()));
        }
        other => panic!("expected PropertyValueShape for modules, got {other:?}"),
    }
}

#[test]
fn err_modules_non_atom_element() {
    // A proper list whose element is not an atom.
    let bad_list = Term::List {
        elements: vec![Term::SmallInteger(99)],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("modules", bad_list)]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape { property, .. }) => {
            assert_eq!(property, "modules");
        }
        other => panic!("expected PropertyValueShape for modules, got {other:?}"),
    }
}

#[test]
fn err_description_not_charlist() {
    let term = app_tuple("foo", vec![kv("description", atom("not_a_string"))]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape {
            property, detail, ..
        }) => {
            assert_eq!(property, "description");
            // Both accepted shapes are named: the helper also accepts a
            // UTF-8 binary.
            assert_eq!(
                detail,
                "expected a charlist (list of integer codepoints) or a UTF-8 binary"
            );
        }
        other => panic!("expected PropertyValueShape for description, got {other:?}"),
    }
}

#[test]
fn happy_description_utf8_binary() {
    // The string decoder accepts a UTF-8 binary alongside a charlist;
    // pin that accepted representation.
    let term = app_tuple(
        "foo",
        vec![kv("description", Term::Binary(b"a test app".to_vec()))],
    );
    let app = from_term(term).expect("binary description parses");
    assert_eq!(app.description, Some("a test app".to_string()));
}

#[test]
fn err_description_bad_charlist_element_names_the_element() {
    // A charlist holding a non-codepoint element is rejected, and the
    // error's `got` names the offending element, not the outer list.
    let bad_list = Term::List {
        elements: vec![Term::SmallInteger(104), Term::Integer(-1)],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("description", bad_list)]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape {
            property,
            detail,
            got,
        }) => {
            assert_eq!(property, "description");
            assert_eq!(
                detail,
                "expected a charlist (list of integer codepoints) or a UTF-8 binary"
            );
            assert_eq!(got, TermDescription::Integer(-1));
        }
        other => panic!("expected PropertyValueShape, got {other:?}"),
    }
}

#[test]
fn err_vsn_not_charlist() {
    // A vsn slot that is neither string shape, atom, nor tuple describes
    // itself, and the diagnostic names both accepted string shapes.
    let term = app_tuple("foo", vec![kv("vsn", Term::SmallInteger(1))]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape {
            property,
            detail,
            got,
        }) => {
            assert_eq!(property, "vsn");
            assert!(
                detail.contains("UTF-8 binary"),
                "expected the binary shape in the diagnostic, got: {detail}"
            );
            assert_eq!(got, TermDescription::Integer(1));
        }
        other => panic!("expected PropertyValueShape for vsn, got {other:?}"),
    }
}

#[test]
fn err_vsn_bad_charlist_element_names_the_element() {
    // A vsn charlist with an invalid codepoint reports the offending
    // element, not the outer list.
    let bad_list = Term::List {
        elements: vec![Term::SmallInteger(65), Term::Integer(-1)],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("vsn", bad_list)]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape { property, got, .. }) => {
            assert_eq!(property, "vsn");
            assert_eq!(got, TermDescription::Integer(-1));
        }
        other => panic!("expected PropertyValueShape for vsn, got {other:?}"),
    }
}

#[test]
fn err_mod_callback_not_tuple() {
    let term = app_tuple("foo", vec![kv("mod", charlist("not_a_tuple"))]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape { property, .. }) => {
            assert_eq!(property, "mod");
        }
        other => panic!("expected PropertyValueShape for mod, got {other:?}"),
    }
}

#[test]
fn err_start_phases_not_list() {
    let term = app_tuple("foo", vec![kv("start_phases", atom("not_a_list"))]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape { property, .. }) => {
            assert_eq!(property, "start_phases");
        }
        other => panic!("expected PropertyValueShape for start_phases, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Error variant: SourceParse
// ---------------------------------------------------------------------------

#[test]
fn err_source_parse_garbage() {
    let result = from_source_bytes(b"this is not valid erlang !@#$");
    match result {
        Err(AppResourceError::SourceParse { source }) => {
            // The typed ParseError stays inspectable rather than being
            // flattened to a string: the position (1-indexed) and the
            // failure kind are preserved.
            assert_eq!(source.line, 1, "garbage is rejected on its first line");
            assert!(
                matches!(
                    source.kind,
                    erly_etf::consult::ParseErrorKind::UnexpectedToken { ref found, .. }
                        if found == "!"
                ),
                "expected UnexpectedToken for the `!` character, got {source:?}"
            );
            assert!(
                !source.to_string().is_empty(),
                "SourceParse source must render a non-empty diagnostic"
            );
        }
        other => panic!("expected SourceParse, got {other:?}"),
    }
}

#[test]
fn err_source_parse_empty() {
    let result = from_source_bytes(b"");
    assert!(
        matches!(result, Err(AppResourceError::SourceParse { .. })),
        "empty input should fail with SourceParse"
    );
}

#[test]
fn duplicate_recognised_properties_keep_the_first_value() {
    let term = app_tuple(
        "foo",
        vec![
            kv("description", charlist("first")),
            kv("description", atom("ignored_bad_shape")),
            kv("modules", atom_list(&["first_module"])),
            kv("modules", atom("ignored_bad_shape")),
            kv("maxP", Term::SmallInteger(7)),
            kv("maxP", atom("ignored_bad_shape")),
            kv("vendor", Term::SmallInteger(1)),
            kv("vendor", Term::SmallInteger(2)),
        ],
    );

    let app = from_term(term).expect("later recognised duplicates are ignored");
    assert_eq!(app.description.as_deref(), Some("first"));
    assert_eq!(
        app.modules.iter().map(Atom::as_str).collect::<Vec<_>>(),
        ["first_module"]
    );
    assert_eq!(app.max_p, Some(MaxLimit::Limit(7)));
    assert_eq!(
        app.other,
        vec![
            (Atom::from_utf8(b"vendor").unwrap(), Term::SmallInteger(1)),
            (Atom::from_utf8(b"vendor").unwrap(), Term::SmallInteger(2)),
        ]
    );
}

#[test]
fn err_recognised_duplicate_bad_first_value_rejected() {
    // First-value wins applies to accepted values only: a repeated
    // recognised property whose first value has the wrong shape still
    // fails the parse. The parser does not scan ahead for a well-shaped
    // later duplicate.
    let term = app_tuple(
        "foo",
        vec![
            kv("description", atom("bad_shape")),
            kv("description", charlist("good")),
        ],
    );
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape { property, .. }) => {
            assert_eq!(property, "description");
        }
        other => panic!("expected PropertyValueShape for bad first description, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Happy-path: minimal app with empty property list
// ---------------------------------------------------------------------------

#[test]
fn happy_minimal_empty_props() {
    let term = minimal_app_tuple("myapp");
    let app = from_term(term).expect("minimal empty app parses");
    assert_eq!(app.name.as_str(), "myapp");
    assert!(app.description.is_none());
    assert!(app.id.is_none());
    assert!(app.vsn.is_none());
    assert!(app.modules.is_empty());
    assert!(app.registered.is_empty());
    assert!(app.applications.is_empty());
    assert!(app.optional_applications.is_empty());
    assert!(app.env.is_empty());
    assert!(app.mod_callback.is_none());
    assert!(app.start_phases.is_none());
    assert!(app.included_applications.is_empty());
    assert!(app.max_p.is_none());
    assert!(app.max_t.is_none());
    assert!(app.runtime_dependencies.is_empty());
    assert!(app.other.is_empty());
}

// ---------------------------------------------------------------------------
// Happy-path: each typed property
// ---------------------------------------------------------------------------

#[test]
fn happy_description() {
    let term = app_tuple("foo", vec![kv("description", charlist("a test app"))]);
    let app = from_term(term).expect("description parses");
    assert_eq!(app.description, Some("a test app".to_string()));
}

#[test]
fn happy_vsn_placeholder() {
    let term = app_tuple("foo", vec![kv("vsn", charlist("%VSN%"))]);
    let app = from_term(term).expect("vsn placeholder parses");
    assert_eq!(app.vsn, Some(Vsn::Literal("%VSN%".to_string())));
}

#[test]
fn happy_vsn_charlist_form_routes_to_literal() {
    // rebar3 accepts `{vsn, "git"}` (charlist form) and resolves
    // it as the atom `git` via list_to_existing_atom/1. The parser
    // cannot disambiguate from "literal version string" without the
    // atom table; both shapes surface as Vsn::Literal. This test
    // pins the deliberate behaviour so a future change has to
    // confront the design choice.
    let term = app_tuple("foo", vec![kv("vsn", charlist("git"))]);
    let app = from_term(term).expect("charlist-form vsn parses as Literal");
    assert_eq!(app.vsn, Some(Vsn::Literal("git".to_string())));
}

#[test]
fn happy_vsn_vcs_atom() {
    // rebar3 `{vsn, git}` -- bare VCS directive atom.
    let term = app_tuple(
        "foo",
        vec![kv(
            "vsn",
            Term::Atom(erly_symbols::Atom::from_utf8(b"git").unwrap()),
        )],
    );
    let app = from_term(term).expect("bare VCS atom vsn parses");
    match app.vsn {
        Some(Vsn::Vcs(a)) => assert_eq!(a.as_str(), "git"),
        other => panic!("expected Vcs, got {other:?}"),
    }
}

#[test]
fn happy_vsn_cmd_directive() {
    // rebar3 `{vsn, {cmd, "git describe --tags"}}` directive.
    let inner = Term::Tuple(vec![
        Term::Atom(erly_symbols::Atom::from_utf8(b"cmd").unwrap()),
        charlist("git describe --tags"),
    ]);
    let term = app_tuple("foo", vec![kv("vsn", inner)]);
    let app = from_term(term).expect("cmd directive vsn parses");
    match app.vsn {
        Some(Vsn::Cmd(s)) => assert_eq!(s, "git describe --tags"),
        other => panic!("expected Cmd, got {other:?}"),
    }
}

#[test]
fn happy_vsn_file_directive() {
    let inner = Term::Tuple(vec![
        Term::Atom(erly_symbols::Atom::from_utf8(b"file").unwrap()),
        charlist("VSN"),
    ]);
    let term = app_tuple("foo", vec![kv("vsn", inner)]);
    let app = from_term(term).expect("file directive vsn parses");
    match app.vsn {
        Some(Vsn::File(s)) => assert_eq!(s, "VSN"),
        other => panic!("expected File, got {other:?}"),
    }
}

#[test]
fn happy_vsn_vcs_tagged() {
    // rebar3 `{vsn, {git, short}}` -- VCS resource directive.
    let inner = Term::Tuple(vec![
        Term::Atom(erly_symbols::Atom::from_utf8(b"git").unwrap()),
        Term::Atom(erly_symbols::Atom::from_utf8(b"short").unwrap()),
    ]);
    let term = app_tuple("foo", vec![kv("vsn", inner)]);
    let app = from_term(term).expect("VCS-tagged vsn parses");
    match app.vsn {
        Some(Vsn::VcsTagged { vcs, args }) => {
            assert_eq!(vcs.as_str(), "git");
            match &args {
                Term::Atom(a) => assert_eq!(a.as_str(), "short"),
                other => panic!("expected Atom args, got {other:?}"),
            }
        }
        other => panic!("expected VcsTagged, got {other:?}"),
    }
}

#[test]
fn err_vsn_cmd_with_non_charlist_payload() {
    // `{cmd, 42}` is malformed; second slot must be a charlist.
    let inner = Term::Tuple(vec![
        Term::Atom(erly_symbols::Atom::from_utf8(b"cmd").unwrap()),
        Term::SmallInteger(42),
    ]);
    let term = app_tuple("foo", vec![kv("vsn", inner)]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape { property, .. }) => {
            assert_eq!(property, "vsn");
        }
        other => panic!("expected PropertyValueShape, got {other:?}"),
    }
}

#[test]
fn happy_modules_list() {
    let term = app_tuple(
        "foo",
        vec![kv("modules", atom_list(&["foo_core", "foo_api"]))],
    );
    let app = from_term(term).expect("modules list parses");
    assert_eq!(app.modules.len(), 2);
    assert_eq!(app.modules[0].as_str(), "foo_core");
    assert_eq!(app.modules[1].as_str(), "foo_api");
}

#[test]
fn happy_registered() {
    let term = app_tuple("foo", vec![kv("registered", atom_list(&["foo_server"]))]);
    let app = from_term(term).expect("registered parses");
    assert_eq!(app.registered.len(), 1);
    assert_eq!(app.registered[0].as_str(), "foo_server");
}

#[test]
fn happy_applications() {
    let term = app_tuple(
        "foo",
        vec![kv("applications", atom_list(&["kernel", "stdlib"]))],
    );
    let app = from_term(term).expect("applications parses");
    assert_eq!(app.applications.len(), 2);
    assert_eq!(
        app.applications
            .iter()
            .map(Atom::as_str)
            .collect::<Vec<_>>(),
        ["kernel", "stdlib"],
        "dependency identities and source order must be preserved"
    );
}

#[test]
fn external_fun_in_env_round_trips_through_source() {
    let source = b"{application, foo, [{vsn, \"1\"}, {modules, []}, \
                   {env, [{callback, fun erlang:length/1}]}]}.";
    let app = from_source_bytes(source).expect("an external fun is a consult term");
    let rendered = render(&app);
    assert!(
        rendered.contains("fun erlang:length/1"),
        "rendered: {rendered}"
    );
    assert_eq!(
        from_source_bytes(rendered.as_bytes()).expect("rendered source parses"),
        app
    );
}

#[test]
fn float_round_trips_with_decimal_point() {
    // Rust's `f64::to_string` renders `1.0_f64` as `"1"`, which Erlang
    // would lex as an integer rather than a float. The renderer must
    // append `.0` so the term shape survives a parse round-trip.
    let f1 = EtfFloat::try_from(1.0_f64).expect("1.0 is finite");
    let f_neg = EtfFloat::try_from(-42.0_f64).expect("-42.0 is finite");
    let env_list = Term::List {
        elements: vec![
            tuple(vec![atom("ratio"), Term::Float(f1)]),
            tuple(vec![atom("offset"), Term::Float(f_neg)]),
        ],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("env", env_list)]);
    let app = from_term(term).expect("env with floats parses");

    let rendered = render(&app);
    assert!(
        rendered.contains("1.0") && rendered.contains("-42.0"),
        "rendered float must carry a decimal point: {rendered}"
    );

    let reparsed = from_source_bytes(rendered.as_bytes()).expect("re-parse must succeed");
    // Compare complete environment pairs: keys and float values, with any
    // non-float entry rejected instead of silently filtered away.
    let pairs: Vec<(&str, f64)> = reparsed
        .env
        .iter()
        .map(|(k, t)| match t {
            Term::Float(ef) => (k.as_str(), ef.value()),
            other => panic!("expected a float env value, got {other:?}"),
        })
        .collect();
    assert_eq!(pairs, vec![("ratio", 1.0), ("offset", -42.0)]);
}

#[test]
fn improper_list_with_no_elements_renders_valid_syntax() {
    // ETF allows `LIST_EXT` with zero elements and a non-nil tail. The
    // naive rendering `[ | foo]` does not lex, so a printed `.app` with
    // such a value in `env` would not re-parse at all. An empty list
    // prepended to X is X, so printing the tail alone is exact.
    let env_list = Term::List {
        elements: vec![tuple(vec![
            atom("weird"),
            Term::List {
                elements: vec![],
                tail: Box::new(atom("foo")),
            },
        ])],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("env", env_list)]);
    let app = from_term(term).expect("env with an improper list parses");

    let rendered = render(&app);
    assert!(
        !rendered.contains("[ |"),
        "empty improper list rendered as invalid syntax: {rendered}"
    );

    let reparsed = from_source_bytes(rendered.as_bytes()).expect("re-parse must succeed");
    assert_eq!(
        reparsed.env,
        vec![(Atom::from_utf8(b"weird").unwrap(), atom("foo"))],
        "tail term lost across the round trip"
    );
}

#[test]
fn happy_env_proplist() {
    let kv_entry = tuple(vec![atom("log_level"), atom("info")]);
    let env_list = Term::List {
        elements: vec![kv_entry],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("env", env_list)]);
    let app = from_term(term).expect("env proplist parses");
    assert_eq!(app.env.len(), 1);
    assert_eq!(app.env[0].0.as_str(), "log_level");
    assert_eq!(app.env[0].1, atom("info"), "env value must be preserved");
}

#[test]
fn happy_mod_callback() {
    let mod_val = tuple(vec![atom("foo_app"), nil()]);
    let term = app_tuple("foo", vec![kv("mod", mod_val)]);
    let app = from_term(term).expect("mod callback parses");
    let cb = app.mod_callback.expect("mod_callback should be Some");
    assert_eq!(cb.module.as_str(), "foo_app");
    assert_eq!(cb.args, Term::Nil);
}

#[test]
fn happy_mod_empty_list_is_none() {
    // {mod, []} is the degenerate library shape -> mod_callback: None
    let term = app_tuple("foo", vec![kv("mod", nil())]);
    let app = from_term(term).expect("{mod, []} parses");
    assert!(
        app.mod_callback.is_none(),
        "{{mod, []}} should yield mod_callback: None"
    );
}

#[test]
fn happy_start_phases_undefined() {
    let term = app_tuple("foo", vec![kv("start_phases", atom("undefined"))]);
    let app = from_term(term).expect("start_phases undefined parses");
    assert!(app.start_phases.is_none());
}

#[test]
fn happy_start_phases_list() {
    let phase_entry = tuple(vec![atom("crypto"), nil()]);
    let phases_list = Term::List {
        elements: vec![phase_entry],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("start_phases", phases_list)]);
    let app = from_term(term).expect("start_phases list parses");
    let phases = app.start_phases.expect("start_phases should be Some");
    assert_eq!(phases.len(), 1);
    assert_eq!(phases[0].phase.as_str(), "crypto");
    assert_eq!(phases[0].args, Term::Nil);
}

#[test]
fn happy_included_applications() {
    let term = app_tuple(
        "foo",
        vec![kv("included_applications", atom_list(&["bar"]))],
    );
    let app = from_term(term).expect("included_applications parses");
    assert_eq!(app.included_applications.len(), 1);
    assert_eq!(app.included_applications[0].as_str(), "bar");
}

#[test]
fn happy_runtime_dependencies() {
    let dep_list = Term::List {
        elements: vec![charlist("stdlib-4.0")],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("runtime_dependencies", dep_list)]);
    let app = from_term(term).expect("runtime_dependencies parses");
    assert_eq!(app.runtime_dependencies, vec!["stdlib-4.0".to_string()]);
}

#[test]
fn happy_other_property() {
    let term = app_tuple("foo", vec![kv("licenses", atom_list(&["apache2"]))]);
    let app = from_term(term).expect("other property parses");
    assert_eq!(app.other.len(), 1);
    assert_eq!(app.other[0].0.as_str(), "licenses");
    assert_eq!(
        app.other[0].1,
        atom_list(&["apache2"]),
        "unknown property value must be preserved"
    );
}

// ---------------------------------------------------------------------------
// Hand-crafted invalid fixture exercises PropertyValueShape
// ---------------------------------------------------------------------------

#[test]
fn minimal_invalid_fixture_triggers_property_value_shape() {
    let bytes = include_bytes!("../fixtures/minimal_invalid.app.src");
    let err = from_source_bytes(bytes).expect_err("invalid fixture must fail");
    match err {
        AppResourceError::PropertyValueShape {
            property,
            detail,
            got,
        } => {
            assert_eq!(
                property, "modules",
                "expected modules to be the bad property"
            );
            // The fixture's `modules` slot is a charlist: a proper list of
            // integers, so the element check is what fires, naming the
            // first offending element (`n` = 110).
            assert_eq!(detail, "expected atom in list");
            assert_eq!(got, TermDescription::Integer(110));
        }
        other => panic!("expected PropertyValueShape, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// source_bytes happy-path: parses a well-formed in-memory .app source
// ---------------------------------------------------------------------------

#[test]
fn from_source_bytes_minimal() {
    let src = b"{application, myapp, [{vsn, \"1.0\"}]}.";
    let app = from_source_bytes(src).expect("minimal source parses");
    assert_eq!(app.name.as_str(), "myapp");
    assert_eq!(app.vsn, Some(Vsn::Literal("1.0".to_string())));
}

// ---------------------------------------------------------------------------
// Renderer regression: runtime-only payloads must not re-parse cleanly
// ---------------------------------------------------------------------------

#[test]
fn render_runtime_only_payload_does_not_silently_change_value() {
    let key = Atom::from_utf8(b"weird").unwrap();
    let payload = Term::Map(vec![(
        atom("k"),
        Term::Pid(erly_symbols::Pid::new(Atom::known("node"), 1, 0, 0)),
    )]);
    let app = erly_release::app_resource::App {
        name: Atom::from_utf8(b"foo").unwrap(),
        description: None,
        id: None,
        vsn: None,
        modules: vec![],
        registered: vec![],
        applications: vec![],
        optional_applications: vec![],
        env: vec![],
        mod_callback: None,
        start_phases: None,
        included_applications: vec![],
        max_p: None,
        max_t: None,
        runtime_dependencies: vec![],
        other: vec![(key, payload)],
    };
    let rendered = render(&app);
    assert!(
        from_source_bytes(rendered.as_bytes()).is_err(),
        "render of non-printable term must not round-trip; got:\n{rendered}"
    );
}

// ---------------------------------------------------------------------------
// Renderer regression: BigInt overflow guard
// ---------------------------------------------------------------------------

fn app_with_other_bigint(big: erly_etf::BigInt) -> erly_release::app_resource::App {
    erly_release::app_resource::App {
        name: Atom::from_utf8(b"foo").unwrap(),
        description: None,
        id: None,
        vsn: None,
        modules: vec![],
        registered: vec![],
        applications: vec![],
        optional_applications: vec![],
        env: vec![],
        mod_callback: None,
        start_phases: None,
        included_applications: vec![],
        max_p: None,
        max_t: None,
        runtime_dependencies: vec![],
        other: vec![(Atom::from_utf8(b"big").unwrap(), Term::BigInt(big))],
    }
}

#[test]
fn render_bignum_larger_than_u128_does_not_silently_truncate() {
    // Seventeen base-256 digits exceed the width of a u128.
    let big_digits = vec![0xFFu8; 17];
    let big = erly_etf::BigInt {
        sign: erly_etf::Sign::Positive,
        digits: big_digits,
    };
    let app = app_with_other_bigint(big);
    let rendered = render(&app);
    assert_eq!(from_source_bytes(rendered.as_bytes()).unwrap(), app);
}

#[test]
fn rewrite_preserves_maps_and_bitstrings() {
    let mut app =
        from_source_bytes(b"{application,foo,[{env,[{k,#{answer=>{42,<<5:3>>}}}]}]}.").unwrap();
    app.modules.push(Atom::known("new_module"));
    assert_eq!(from_source_bytes(render(&app).as_bytes()).unwrap(), app);
}

#[test]
fn limits_round_trip_through_text_and_packed_terms() {
    for limit in [u64::MAX, 0] {
        let mut app = from_source_bytes(b"{application,foo,[]}.").unwrap();
        app.max_p = Some(MaxLimit::Limit(limit));
        app.max_t = Some(MaxLimit::Limit(limit));
        for parsed in [
            from_source_bytes(render(&app).as_bytes()).unwrap(),
            from_term(app.to_packed_term()).unwrap(),
        ] {
            assert_eq!(parsed.max_p, app.max_p);
            assert_eq!(parsed.max_t, app.max_t);
        }
    }
}

#[test]
fn packed_reserved_key_cannot_supply_absent_typed_field() {
    let mut app = from_source_bytes(b"{application,foo,[]}.").unwrap();
    app.other
        .push((Atom::known("mod"), tuple(vec![atom("wrong"), nil()])));
    assert_eq!(from_term(app.to_packed_term()).unwrap().mod_callback, None);
}

#[test]
fn render_source_unrepresentable_bignum_does_not_silently_change_variant() {
    let mut noncanonical_digits = u64::from(i32::MAX as u32 + 1).to_le_bytes().to_vec();
    noncanonical_digits.push(0);

    let cases = vec![
        erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![0],
        },
        erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: 300u32.to_le_bytes().to_vec(),
        },
        erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: 300u32.to_le_bytes().to_vec(),
        },
        erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: (i32::MAX as u32 + 1).to_le_bytes().to_vec(),
        },
        erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: noncanonical_digits,
        },
        // Canonical digit shape (no trailing zero, top bit clear) whose
        // magnitude still fits an `i32`: re-parses as `Integer`, not
        // `BigInt`. This case isolates the numeric narrowing guard from
        // the trailing-zero detection the cases above also exercise.
        erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: i32::MAX.to_le_bytes().to_vec(),
        },
    ];

    for big in cases {
        let app = app_with_other_bigint(big);
        let rendered = render(&app);
        assert!(
            from_source_bytes(rendered.as_bytes()).is_err(),
            "render of source-unrepresentable bignum must not round-trip through a changed integer variant; got:\n{rendered}"
        );
    }
}

// ---------------------------------------------------------------------------
// Renderer regression: reserved keys in `App.other` must not duplicate
// ---------------------------------------------------------------------------

#[test]
fn render_reserved_key_in_other_is_dropped() {
    // Consumer error: a typed-field key placed into `App.other` would
    // otherwise produce a rendered output with two `applications`
    // entries, and the round-trip would surface the wrong list. The
    // typed field is the source of truth; the `other` duplicate is
    // dropped at render time.
    let applications_key = Atom::from_utf8(b"applications").unwrap();
    let bogus = Term::List {
        elements: vec![atom("from_other_unused")],
        tail: Box::new(Term::Nil),
    };
    let app = erly_release::app_resource::App {
        name: Atom::from_utf8(b"foo").unwrap(),
        description: None,
        id: None,
        vsn: None,
        modules: vec![],
        registered: vec![],
        applications: vec![Atom::from_utf8(b"kernel").unwrap()],
        optional_applications: vec![],
        env: vec![],
        mod_callback: None,
        start_phases: None,
        included_applications: vec![],
        max_p: None,
        max_t: None,
        runtime_dependencies: vec![],
        other: vec![(applications_key, bogus)],
    };
    let rendered = render(&app);
    let n_apps_entries = rendered.matches("{applications,").count();
    assert_eq!(
        n_apps_entries, 1,
        "rendered output must carry exactly one `applications` entry; got:\n{rendered}"
    );
    // Count the raw consult properties by key atom, before any typed
    // parse deduplicates repeated keys: an extra `{'applications', ...}`
    // entry after the canonical one would still type-parse to the right
    // field, so only the raw count witnesses render-level uniqueness.
    let raw = erly_etf::consult::parse_term(rendered.as_bytes())
        .expect("rendered output must be a single consult term");
    let Term::Tuple(top) = &raw else {
        panic!("rendered output is not a 3-tuple: {rendered}");
    };
    let Term::List { elements, tail: _ } = &top[2] else {
        panic!("properties slot is not a list: {rendered}");
    };
    let raw_apps = elements
        .iter()
        .filter(|p| {
            matches!(
                p,
                Term::Tuple(kv) if matches!(&kv[0], Term::Atom(a) if a.as_str() == "applications")
            )
        })
        .count();
    assert_eq!(
        raw_apps, 1,
        "raw rendered properties must carry exactly one applications entry; got:\n{rendered}"
    );
    let reparsed =
        from_source_bytes(rendered.as_bytes()).expect("rendered output must re-parse cleanly");
    assert_eq!(
        reparsed.applications,
        vec![Atom::from_utf8(b"kernel").unwrap()],
        "typed field must be the source of truth"
    );
}

// ---------------------------------------------------------------------------
// Regression guard: api_funs in source routes through App.other
// ---------------------------------------------------------------------------

/// An `api_funs` property must round-trip through `App.other` now that
/// typed `ApiSurface` support is removed. This pins the routing decision
/// at term ingress: the parse loop's wildcard arm pushes unrecognised
/// `(key, val)` pairs into `other`, and the renderer emits them verbatim
/// (the key is no longer in the reserved-key filter). The fixture builds
/// the term directly with `from_term`; the source readback is pinned
/// separately below via `render` -> `from_source_bytes`.
#[test]
fn api_funs_routes_through_other() {
    // Build a term with {api_funs, [{foo, 1}]} and verify it lands in other.
    let entry = tuple(vec![atom("foo"), Term::SmallInteger(1)]);
    let api_list = Term::List {
        elements: vec![entry],
        tail: Box::new(nil()),
    };
    let term = app_tuple("bar", vec![kv("api_funs", api_list)]);
    let app = from_term(term).expect("app_tuple with api_funs parses");

    // The api_funs key must land in other, not a typed field.
    assert_eq!(app.other.len(), 1, "api_funs must route to other");
    assert_eq!(app.other[0].0.as_str(), "api_funs");

    // Round-trip: render -> from_source_bytes must preserve the api_funs entry
    // in other with the raw list value intact.
    let rendered = render(&app);
    assert!(
        rendered.contains("api_funs"),
        "rendered output must carry api_funs; got:\n{rendered}"
    );
    let reparsed =
        from_source_bytes(rendered.as_bytes()).expect("rendered output must re-parse cleanly");
    assert_eq!(reparsed.other.len(), 1);
    assert_eq!(reparsed.other[0].0.as_str(), "api_funs");
    assert_eq!(reparsed, app, "full round-trip must be identical");
}

// ---------------------------------------------------------------------------
// Fix 1: id, optional_applications, maxP, maxT typed fields
// ---------------------------------------------------------------------------

#[test]
fn happy_id_charlist() {
    let term = app_tuple("foo", vec![kv("id", charlist("foo-1.0"))]);
    let app = from_term(term).expect("id charlist parses");
    assert_eq!(app.id, Some("foo-1.0".to_string()));
}

#[test]
fn err_id_not_charlist() {
    let term = app_tuple("foo", vec![kv("id", atom("not_a_string"))]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape { property, .. }) => {
            assert_eq!(property, "id");
        }
        other => panic!("expected PropertyValueShape for id, got {other:?}"),
    }
}

#[test]
fn happy_optional_applications_preserves_order() {
    let term = app_tuple(
        "foo",
        vec![kv(
            "optional_applications",
            atom_list(&["mnesia", "observer", "wx"]),
        )],
    );
    let app = from_term(term).expect("optional_applications parses");
    let names: Vec<&str> = app
        .optional_applications
        .iter()
        .map(|a| a.as_str())
        .collect();
    assert_eq!(names, vec!["mnesia", "observer", "wx"]);
}

#[test]
fn happy_max_p_infinity() {
    let term = app_tuple("foo", vec![kv("maxP", atom("infinity"))]);
    let app = from_term(term).expect("maxP infinity parses");
    assert_eq!(app.max_p, Some(MaxLimit::Infinity));
}

#[test]
fn happy_max_p_positive_integer() {
    let term = app_tuple("foo", vec![kv("maxP", Term::SmallInteger(100))]);
    let app = from_term(term).expect("maxP positive integer parses");
    assert_eq!(app.max_p, Some(MaxLimit::Limit(100)));
}

#[test]
fn err_max_p_negative() {
    let term = app_tuple("foo", vec![kv("maxP", Term::Integer(-1))]);
    match from_term(term) {
        Err(AppResourceError::PropertyValueShape { property, .. }) => {
            assert_eq!(property, "maxP");
        }
        other => panic!("expected PropertyValueShape for maxP=-1, got {other:?}"),
    }
}

#[test]
fn happy_max_t_integer() {
    let term = app_tuple("foo", vec![kv("maxT", Term::Integer(5000))]);
    let app = from_term(term).expect("maxT positive integer parses");
    assert_eq!(app.max_t, Some(MaxLimit::Limit(5000)));
}

// ---------------------------------------------------------------------------
// Fix 2: start_phases args relaxed to Term
// ---------------------------------------------------------------------------

#[test]
fn start_phases_bare_atom_args() {
    // Regression: {start_phases, [{init, some_atom}]} was previously rejected
    // because the parser required args to be a proper list.
    let phase_entry = tuple(vec![atom("init"), atom("some_atom")]);
    let phases_list = Term::List {
        elements: vec![phase_entry],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("start_phases", phases_list)]);
    let app = from_term(term).expect("start_phases with bare atom args must parse");
    let phases = app.start_phases.expect("start_phases should be Some");
    assert_eq!(phases.len(), 1);
    assert_eq!(phases[0].phase.as_str(), "init");
    match &phases[0].args {
        Term::Atom(a) => assert_eq!(a.as_str(), "some_atom"),
        other => panic!("expected Atom args, got {other:?}"),
    }
}

#[test]
fn start_phases_integer_args() {
    let phase_entry = tuple(vec![atom("init"), Term::SmallInteger(42)]);
    let phases_list = Term::List {
        elements: vec![phase_entry],
        tail: Box::new(nil()),
    };
    let term = app_tuple("foo", vec![kv("start_phases", phases_list)]);
    let app = from_term(term).expect("start_phases with integer args must parse");
    let phases = app.start_phases.expect("start_phases should be Some");
    assert_eq!(phases.len(), 1);
    assert_eq!(phases[0].phase.as_str(), "init");
    assert_eq!(phases[0].args, Term::SmallInteger(42));
}

// ---------------------------------------------------------------------------
// Fix 3: mod callback args relaxed to Term
// ---------------------------------------------------------------------------

#[test]
fn mod_callback_bare_atom_args() {
    let mod_val = tuple(vec![atom("my_app"), atom("my_atom_arg")]);
    let term = app_tuple("foo", vec![kv("mod", mod_val)]);
    let app = from_term(term).expect("mod callback with bare atom args must parse");
    let cb = app.mod_callback.expect("mod_callback should be Some");
    assert_eq!(cb.module.as_str(), "my_app");
    match &cb.args {
        Term::Atom(a) => assert_eq!(a.as_str(), "my_atom_arg"),
        other => panic!("expected Atom args, got {other:?}"),
    }
}

#[test]
fn mod_callback_empty_list_args() {
    // {mod, {my_app, []}} -- args is Nil (empty list term), not the
    // top-level bare [] that means "library application".
    let mod_val = tuple(vec![atom("my_app"), nil()]);
    let term = app_tuple("foo", vec![kv("mod", mod_val)]);
    let app = from_term(term).expect("mod callback with [] args must parse");
    let cb = app.mod_callback.expect("mod_callback should be Some");
    assert_eq!(cb.args, Term::Nil);
}

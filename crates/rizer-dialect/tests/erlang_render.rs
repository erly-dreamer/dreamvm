//! Erlang dialect rendering assertions.
//!
//! Each test case is hand-curated against known OTP shell output or the
//! Erlang specification. At v0.1 these are the primary correctness tests for
//! the Erlang dialect; a differential oracle against OTP-shell output is
//! deferred to v0.2 (see docs/crates/rizer-dialect.md, ADR 0021).

use rizer_dialect::Dialect;
use rizer_etf::{BigInt, EtfFloat, Export, Sign, Term};
use rizer_symbols::{Atom, FunctionRef, Mfa, ModuleRef, NodeName, Pid, Port, Ref};

fn erl() -> Dialect {
    Dialect::Erlang
}

fn atom(s: &str) -> Atom {
    s.parse().unwrap()
}

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).unwrap()
}

// ---------------------------------------------------------------------------
// Atom formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_bare_atom() {
    let a = atom("foo");
    assert_eq!(erl().atom(&a).to_string(), "foo");
}

#[test]
fn erlang_bare_atom_with_at() {
    // Atoms containing `@` are valid bare atoms in Erlang (e.g. node names).
    let a = atom("foo@bar");
    assert_eq!(erl().atom(&a).to_string(), "foo@bar");
}

#[test]
fn erlang_quoted_atom_uppercase_first() {
    let a = atom("Foo");
    assert_eq!(erl().atom(&a).to_string(), "'Foo'");
}

#[test]
fn erlang_quoted_atom_reserved_keyword() {
    let a = atom("case");
    assert_eq!(erl().atom(&a).to_string(), "'case'");
}

#[test]
fn erlang_quoted_atom_with_space() {
    let a = atom("hello world");
    assert_eq!(erl().atom(&a).to_string(), "'hello world'");
}

#[test]
fn erlang_empty_atom_is_quoted() {
    let a = atom("");
    assert_eq!(erl().atom(&a).to_string(), "''");
}

// ---------------------------------------------------------------------------
// Module formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_erlang_module() {
    let m = ModuleRef::Erlang(atom("lists"));
    assert_eq!(erl().module(&m).to_string(), "lists");
}

#[test]
fn erlang_elixir_module_is_beam_atom_verbatim() {
    let m = ModuleRef::elixir(&["Foo", "Bar"]);
    assert_eq!(erl().module(&m).to_string(), "Elixir.Foo.Bar");
}

#[test]
fn erlang_bare_elixir_module() {
    // ModuleRef::elixir(&[]) normalises to the bare "Elixir" module.
    let m = ModuleRef::elixir(&[]);
    assert_eq!(erl().module(&m).to_string(), "Elixir");
}

#[test]
fn erlang_gleam_module_is_beam_atom_verbatim() {
    let m = ModuleRef::gleam(&["mod", "sub"]);
    assert_eq!(erl().module(&m).to_string(), "mod@sub");
}

// ---------------------------------------------------------------------------
// FunctionRef formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_mfa_erlang_module() {
    let f = FunctionRef::new(ModuleRef::Erlang(atom("lists")), atom("reverse"), 1);
    assert_eq!(erl().function(&f).to_string(), "lists:reverse/1");
}

#[test]
fn erlang_mfa_elixir_module() {
    // Elixir module atoms start with uppercase so `push_atom_name` single-quotes
    // them: `'Elixir.Foo.Bar':baz/0`.  Matches OTP-shell quoting convention.
    let f = FunctionRef::new(ModuleRef::elixir(&["Foo", "Bar"]), atom("baz"), 0);
    assert_eq!(erl().function(&f).to_string(), "'Elixir.Foo.Bar':baz/0");
}

#[test]
fn erlang_mfa_gleam_module() {
    let f = FunctionRef::new(ModuleRef::gleam(&["mod", "sub"]), atom("init"), 1);
    assert_eq!(erl().function(&f).to_string(), "mod@sub:init/1");
}

// ---------------------------------------------------------------------------
// Mfa formatting
// ---------------------------------------------------------------------------

fn mfa(m: &str, f: &str, a: u32) -> Mfa {
    Mfa {
        module: atom(m),
        function: atom(f),
        arity: a,
    }
}

#[test]
fn erlang_dialect_mfa_bare_erlang_module() {
    // `lists:reverse/1` -- canonical OTP MFA form.
    assert_eq!(
        erl().mfa(&mfa("lists", "reverse", 1)).to_string(),
        "lists:reverse/1"
    );
}

#[test]
fn erlang_dialect_mfa_elixir_module() {
    // `'Elixir.Foo.Bar':baz/0` -- Elixir module atoms start with uppercase so
    // `push_atom_name` single-quotes them in Erlang dialect. Byte-equal to
    // `Mfa::Display` (which also uses `push_atom_name`).
    assert_eq!(
        erl().mfa(&mfa("Elixir.Foo.Bar", "baz", 0)).to_string(),
        "'Elixir.Foo.Bar':baz/0"
    );
}

#[test]
fn erlang_dialect_mfa_gleam_module() {
    // `mod@sub:init/1` -- BEAM atom verbatim in Erlang dialect.
    assert_eq!(
        erl().mfa(&mfa("mod@sub", "init", 1)).to_string(),
        "mod@sub:init/1"
    );
}

#[test]
fn erlang_mfa_quoted_function_name() {
    // Function names requiring Erlang quoting are quoted.
    assert_eq!(
        erl().mfa(&mfa("mod", "odd name", 0)).to_string(),
        "mod:'odd name'/0"
    );
}

#[test]
fn erlang_mfa_byte_equal_to_mfa_display() {
    // Erlang-dialect MfaDisplay must be byte-equal to Mfa::Display.
    let m = mfa("lists", "reverse", 1);
    assert_eq!(erl().mfa(&m).to_string(), format!("{}", m));

    let m2 = mfa("Elixir.Foo.Bar", "baz", 0);
    assert_eq!(erl().mfa(&m2).to_string(), format!("{}", m2));

    let m3 = mfa("mod@sub", "init", 1);
    assert_eq!(erl().mfa(&m3).to_string(), format!("{}", m3));

    let m4 = mfa("mod", "odd name", 0);
    assert_eq!(erl().mfa(&m4).to_string(), format!("{}", m4));
}

// ---------------------------------------------------------------------------
// dialect.function / dialect.mfa alignment
// ---------------------------------------------------------------------------

#[test]
fn erlang_function_and_mfa_byte_equal_for_erlang_module() {
    // For Erlang modules, dialect.function and dialect.mfa must produce
    // identical output so callers can use either interchangeably.
    let fr = FunctionRef::new(ModuleRef::Erlang(atom("lists")), atom("reverse"), 1);
    let m = mfa("lists", "reverse", 1);
    assert_eq!(
        erl().function(&fr).to_string(),
        erl().mfa(&m).to_string(),
        "Erlang module: function and mfa rendering must be byte-equal"
    );
}

#[test]
fn erlang_function_and_mfa_byte_equal_for_elixir_module() {
    // For Elixir modules, dialect.function (via FunctionRef) and dialect.mfa
    // (via Mfa with the BEAM atom) must produce identical output.
    // Both should yield `'Elixir.Foo.Bar':baz/0`.
    let fr = FunctionRef::new(ModuleRef::elixir(&["Foo", "Bar"]), atom("baz"), 0);
    let m = mfa("Elixir.Foo.Bar", "baz", 0);
    assert_eq!(
        erl().function(&fr).to_string(),
        erl().mfa(&m).to_string(),
        "Elixir module: function and mfa rendering must be byte-equal"
    );
}

#[test]
fn erlang_function_and_mfa_byte_equal_for_gleam_module() {
    // `mod@sub` is a valid bare atom (`@` is a continuation character per
    // erl_scan rules) so no quoting is added; both paths yield `mod@sub:init/1`.
    let fr = FunctionRef::new(ModuleRef::gleam(&["mod", "sub"]), atom("init"), 1);
    let m = mfa("mod@sub", "init", 1);
    assert_eq!(
        erl().function(&fr).to_string(),
        erl().mfa(&m).to_string(),
        "Gleam module: function and mfa rendering must be byte-equal"
    );
}

// ---------------------------------------------------------------------------
// Pid formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_local_pid_nonode() {
    // nonode@nohost is the standard name for non-distributed nodes; always local.
    let pid = Pid::new(atom("nonode@nohost"), 42, 0, 0);
    assert_eq!(erl().pid(&pid, None).to_string(), "<0.42.0>");
}

#[test]
fn erlang_local_pid_matching_node() {
    let local = node_name("mynode@myhost");
    let pid = Pid::new(atom("mynode"), 100, 5, 1);
    assert_eq!(erl().pid(&pid, Some(&local)).to_string(), "<0.100.5>");
}

#[test]
fn erlang_remote_pid() {
    let local = node_name("mynode@myhost");
    let pid = Pid::new(atom("othernode"), 10, 0, 1);
    assert_eq!(
        erl().pid(&pid, Some(&local)).to_string(),
        "<othernode.10.0>"
    );
}

#[test]
fn erlang_pid_no_local_node() {
    // Without local_node context, pid.node() != "nonode@nohost" -> remote.
    let pid = Pid::new(atom("somenode"), 7, 3, 1);
    assert_eq!(erl().pid(&pid, None).to_string(), "<somenode.7.3>");
}

// ---------------------------------------------------------------------------
// Port formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_port() {
    let port = Port::new(atom("mynode"), 12345, 1);
    assert_eq!(erl().port(&port, None).to_string(), "#Port<mynode.12345>");
}

// ---------------------------------------------------------------------------
// Reference formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_reference_single_id() {
    let r = Ref::new(atom("mynode"), 1, &[42]).unwrap();
    assert_eq!(erl().reference(&r, None).to_string(), "#Ref<mynode.42>");
}

#[test]
fn erlang_reference_multi_id() {
    let r = Ref::new(atom("mynode"), 1, &[1, 2, 3]).unwrap();
    assert_eq!(erl().reference(&r, None).to_string(), "#Ref<mynode.1.2.3>");
}

// ---------------------------------------------------------------------------
// Term formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_term_integer() {
    assert_eq!(erl().term(&Term::SmallInteger(42)).to_string(), "42");
    assert_eq!(erl().term(&Term::Integer(-100)).to_string(), "-100");
}

#[test]
fn erlang_term_float() {
    let f = EtfFloat::try_from(1.5f64).unwrap();
    let s = erl().term(&Term::Float(f)).to_string();
    assert!(s.starts_with("1.5"), "expected float repr, got: {s}");
}

#[test]
fn erlang_term_atom() {
    assert_eq!(erl().term(&Term::Atom(atom("ok"))).to_string(), "ok");
}

#[test]
fn erlang_term_quoted_atom() {
    assert_eq!(erl().term(&Term::Atom(atom("Foo"))).to_string(), "'Foo'");
}

#[test]
fn erlang_term_nil() {
    assert_eq!(erl().term(&Term::Nil).to_string(), "[]");
}

#[test]
fn erlang_term_list() {
    let list = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(erl().term(&list).to_string(), "[1, 2]");
}

#[test]
fn erlang_term_improper_list() {
    let list = Term::List {
        elements: vec![Term::SmallInteger(1)],
        tail: Box::new(Term::SmallInteger(2)),
    };
    assert_eq!(erl().term(&list).to_string(), "[1|2]");
}

#[test]
fn erlang_term_tuple() {
    let t = Term::Tuple(vec![Term::Atom(atom("ok")), Term::SmallInteger(42)]);
    assert_eq!(erl().term(&t).to_string(), "{ok, 42}");
}

#[test]
fn erlang_term_map_uses_hash_brace() {
    let m = Term::Map(vec![(Term::Atom(atom("key")), Term::SmallInteger(1))]);
    assert_eq!(erl().term(&m).to_string(), "#{key => 1}");
}

#[test]
fn erlang_term_binary_printable() {
    let b = Term::Binary(b"hello".to_vec());
    assert_eq!(erl().term(&b).to_string(), "<<\"hello\">>");
}

#[test]
fn erlang_term_binary_bytes() {
    let b = Term::Binary(vec![0, 1, 2]);
    assert_eq!(erl().term(&b).to_string(), "<<0, 1, 2>>");
}

#[test]
fn erlang_term_binary_escapes_quote_and_backslash() {
    // `"` and `\` inside an Erlang string literal must be backslash-escaped;
    // otherwise the rendered `<<"...">>` is not parseable. Regression for the
    // bug where the binary renderer emitted them raw whenever the bytes were
    // valid UTF-8 + non-control.
    let b = Term::Binary(b"a\"b\\c".to_vec());
    assert_eq!(erl().term(&b).to_string(), r#"<<"a\"b\\c">>"#);
}

#[test]
fn erlang_term_export_uses_canonical_atom_quoting() {
    // `fun M:F/A` must canonical-quote both atoms; bare `Atom` Display would
    // emit `fun lists:odd name/0` for a name that needs quoting.
    let e = Term::Export(Export {
        module: atom("lists"),
        function: atom("odd name"),
        arity: 0,
    });
    assert_eq!(erl().term(&e).to_string(), "fun lists:'odd name'/0");
}

#[test]
fn erlang_term_nested() {
    // {ok, [1, 2, #{a => b}]}
    let inner_map = Term::Map(vec![(Term::Atom(atom("a")), Term::Atom(atom("b")))]);
    let inner_list = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2), inner_map],
        tail: Box::new(Term::Nil),
    };
    let outer = Term::Tuple(vec![Term::Atom(atom("ok")), inner_list]);
    assert_eq!(erl().term(&outer).to_string(), "{ok, [1, 2, #{a => b}]}");
}

#[test]
fn erlang_term_bigint_positive() {
    let b = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits: vec![0xe8, 0x03], // 1000 in little-endian
    });
    assert_eq!(erl().term(&b).to_string(), "1000");
}

#[test]
fn erlang_term_bigint_negative() {
    let b = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits: vec![0xe8, 0x03],
    });
    assert_eq!(erl().term(&b).to_string(), "-1000");
}

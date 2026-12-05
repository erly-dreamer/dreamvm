//! Gleam dialect rendering assertions.
//!
//! Gleam primitives (Pid, Port, Ref, atoms) use Erlang-form fallbacks at v0.1
//! per ADR 0021 (no widely-established Gleam runtime shell convention). Module
//! and function rendering are specialised: `mod@sub` -> `mod/sub`, MFA as
//! `mod/sub.function/arity`.

use erly_etf::{BitBinary, NativeRecord, Term};
use erly_symbols::{Atom, FunctionRef, Mfa, ModuleRef, NodeName, Pid, Port, Ref};
use erly_syntax::dialect::Dialect;

fn gleam() -> Dialect {
    Dialect::Gleam
}

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).unwrap()
}

// ---------------------------------------------------------------------------
// Atom formatting -- Erlang-form fallback
// ---------------------------------------------------------------------------

#[test]
fn gleam_bare_atom_erlang_form() {
    let a = Atom::known("foo");
    assert_eq!(gleam().atom(&a).to_string(), "foo");
}

#[test]
fn gleam_uppercase_atom_erlang_form_quoted() {
    let a = Atom::known("Foo");
    assert_eq!(gleam().atom(&a).to_string(), "'Foo'");
}

// ---------------------------------------------------------------------------
// Module formatting -- specialised for Gleam
// ---------------------------------------------------------------------------

#[test]
fn gleam_module_gleam_uses_slash() {
    let m = ModuleRef::gleam(&["mod", "sub"]);
    assert_eq!(gleam().module(&m).to_string(), "mod/sub");
}

#[test]
fn gleam_module_gleam_single_segment() {
    // Single-segment Gleam module: just the name.
    let m = ModuleRef::gleam(&["gleam_stdlib"]);
    assert_eq!(gleam().module(&m).to_string(), "gleam_stdlib");
}

#[test]
fn gleam_module_erlang_is_beam_atom_fallback() {
    let m = ModuleRef::Erlang(Atom::known("lists"));
    assert_eq!(gleam().module(&m).to_string(), "lists");
}

#[test]
fn gleam_module_elixir_is_beam_atom_fallback() {
    // Elixir modules have no Gleam mapping; display the canonical-quoted BEAM
    // atom per ADR 0021 (Erlang-form fallback). Dotted Elixir atoms tokenise
    // as a variable unquoted (uppercase first byte hits `erl_scan:scan_variable`).
    let m = ModuleRef::elixir(&["Foo", "Bar"]);
    assert_eq!(gleam().module(&m).to_string(), "'Elixir.Foo.Bar'");
}

// ---------------------------------------------------------------------------
// FunctionRef formatting -- Gleam specialisation
// ---------------------------------------------------------------------------

#[test]
fn gleam_mfa_gleam_module_uses_dot_slash() {
    // mod/sub.function/arity
    let f = FunctionRef::new(ModuleRef::gleam(&["mod", "sub"]), Atom::known("init"), 1);
    assert_eq!(gleam().function(&f).to_string(), "mod/sub.init/1");
}

#[test]
fn gleam_mfa_gleam_module_single_segment() {
    let f = FunctionRef::new(ModuleRef::gleam(&["gleam_stdlib"]), Atom::known("new"), 0);
    assert_eq!(gleam().function(&f).to_string(), "gleam_stdlib.new/0");
}

#[test]
fn gleam_mfa_erlang_module_erlang_form() {
    let f = FunctionRef::new(
        ModuleRef::Erlang(Atom::known("lists")),
        Atom::known("reverse"),
        1,
    );
    assert_eq!(gleam().function(&f).to_string(), "lists:reverse/1");
}

#[test]
fn gleam_mfa_elixir_module_erlang_form() {
    // Erlang-form fallback (non-Gleam module) delegates to the Erlang dialect's
    // module rendering, which canonical-quotes the dotted Elixir atom.
    let f = FunctionRef::new(ModuleRef::elixir(&["Foo", "Bar"]), Atom::known("baz"), 0);
    assert_eq!(gleam().function(&f).to_string(), "'Elixir.Foo.Bar':baz/0");
}

#[test]
fn gleam_function_quoted_function_name_gleam_module() {
    // Gleam-module branch must canonical-quote the function atom; bare
    // `func.name()` would render `mod.odd name/0`.
    let f = FunctionRef::new(ModuleRef::gleam(&["mod"]), Atom::known("odd name"), 0);
    assert_eq!(gleam().function(&f).to_string(), "mod.'odd name'/0");
}

#[test]
fn gleam_function_quoted_function_name_erlang_fallback() {
    // Erlang-form fallback branch must also canonical-quote.
    let f = FunctionRef::new(
        ModuleRef::Erlang(Atom::known("lists")),
        Atom::known("odd name"),
        0,
    );
    assert_eq!(gleam().function(&f).to_string(), "lists:'odd name'/0");
}

// ---------------------------------------------------------------------------
// Mfa formatting -- Gleam specialisation + Erlang-form fallbacks
// ---------------------------------------------------------------------------

fn mfa(m: &str, f: &str, a: u32) -> Mfa {
    Mfa {
        module: Atom::known(m),
        function: Atom::known(f),
        arity: a,
    }
}

#[test]
fn gleam_mfa_bare_erlang_module() {
    // Erlang module: Erlang-form fallback with colon syntax, `lists:reverse/1`.
    assert_eq!(
        gleam().mfa(&mfa("lists", "reverse", 1)).to_string(),
        "lists:reverse/1"
    );
}

#[test]
fn gleam_mfa_elixir_module() {
    // Elixir module: no Gleam mapping; canonical-quoted BEAM atom via the
    // Erlang-form fallback path. The dotted atom is quoted because the
    // uppercase first byte routes through `erl_scan:scan_variable` unquoted.
    assert_eq!(
        gleam().mfa(&mfa("Elixir.Foo.Bar", "baz", 0)).to_string(),
        "'Elixir.Foo.Bar':baz/0"
    );
}

#[test]
fn gleam_mfa_gleam_module() {
    // Gleam module: `mod/sub.init/1` (Gleam source-ish syntax).
    assert_eq!(
        gleam().mfa(&mfa("mod@sub", "init", 1)).to_string(),
        "mod/sub.init/1"
    );
}

#[test]
fn gleam_mfa_elixir_prefixed_atom_with_at_is_not_gleam() {
    // An atom that starts with `Elixir.` AND contains `@` is an Elixir
    // module by the canonical `ModuleRef::from_atom` precedence
    // (Elixir prefix first), so the raw-Mfa Gleam renderer must take the
    // Erlang-form fallback rather than splitting it on `@` as a Gleam
    // path.
    assert_eq!(
        gleam().mfa(&mfa("Elixir.Foo@bar", "baz", 1)).to_string(),
        "'Elixir.Foo@bar':baz/1"
    );
}

// ---------------------------------------------------------------------------
// dialect.function / dialect.mfa byte-equality -- Gleam dialect
// ---------------------------------------------------------------------------
//
// Mirrors the Erlang-dialect parity tests. Catches divergences where one
// rendering path forgets canonical quoting and the other applies it.

#[test]
fn gleam_function_and_mfa_byte_equal_for_erlang_module() {
    let fr = FunctionRef::new(
        ModuleRef::Erlang(Atom::known("lists")),
        Atom::known("reverse"),
        1,
    );
    let m = mfa("lists", "reverse", 1);
    assert_eq!(
        gleam().function(&fr).to_string(),
        gleam().mfa(&m).to_string(),
        "Erlang module: Gleam dialect function/mfa must be byte-equal"
    );
}

#[test]
fn gleam_function_and_mfa_byte_equal_for_elixir_module() {
    let fr = FunctionRef::new(ModuleRef::elixir(&["Foo", "Bar"]), Atom::known("baz"), 0);
    let m = mfa("Elixir.Foo.Bar", "baz", 0);
    assert_eq!(
        gleam().function(&fr).to_string(),
        gleam().mfa(&m).to_string(),
        "Elixir module: Gleam dialect function/mfa must be byte-equal"
    );
}

#[test]
fn gleam_function_and_mfa_byte_equal_for_gleam_module() {
    let fr = FunctionRef::new(ModuleRef::gleam(&["mod", "sub"]), Atom::known("init"), 1);
    let m = mfa("mod@sub", "init", 1);
    assert_eq!(
        gleam().function(&fr).to_string(),
        gleam().mfa(&m).to_string(),
        "Gleam module: Gleam dialect function/mfa must be byte-equal"
    );
}

#[test]
fn gleam_function_and_mfa_byte_equal_for_quoted_function_name() {
    // The gleam-module quoting path is the one to watch. Multi-segment
    // Gleam module is the one Mfa atom-shape (`mod@sub`) that unambiguously
    // round-trips through both rendering paths; pin the quoted-function
    // case against it so a regression on either path fires the test.
    let fr = FunctionRef::new(
        ModuleRef::gleam(&["mod", "sub"]),
        Atom::known("odd name"),
        0,
    );
    let m = mfa("mod@sub", "odd name", 0);
    // Pin the shared spelling so a regression on either path that still
    // keeps the two byte-equal (e.g. both dropping the quoting) fires.
    let rendered = gleam().function(&fr).to_string();
    assert_eq!(rendered, "mod/sub.'odd name'/0");
    assert_eq!(
        gleam().mfa(&m).to_string(),
        rendered,
        "Quoted function name (gleam module): function/mfa must be byte-equal"
    );
}

#[test]
fn gleam_mfa_quoted_function_name() {
    // Function names requiring quoting still get it (Erlang-form fallback,
    // Gleam has no different atom quoting convention at v0.1).
    assert_eq!(
        gleam().mfa(&mfa("lists", "odd name", 0)).to_string(),
        "lists:'odd name'/0"
    );
}

// ---------------------------------------------------------------------------
// Pid / Port / Ref -- Erlang-form fallbacks
// ---------------------------------------------------------------------------

#[test]
fn gleam_pid_local_erlang_form() {
    let pid = Pid::new(Atom::known("nonode@nohost"), 42, 0, 0);
    assert_eq!(gleam().pid(&pid, None).to_string(), "<0.42.0>");
}

#[test]
fn gleam_pid_remote_erlang_form() {
    let local = node_name("mynode@myhost");
    let pid = Pid::new(Atom::known("othernode"), 10, 0, 1);
    assert_eq!(
        gleam().pid(&pid, Some(&local)).to_string(),
        "<othernode.10.0>"
    );
}

#[test]
fn gleam_port_erlang_form() {
    let port = Port::new(Atom::known("mynode"), 12345, 1);
    assert_eq!(gleam().port(&port, None).to_string(), "#Port<mynode.12345>");
}

#[test]
fn gleam_reference_erlang_form() {
    let r = Ref::new(Atom::known("mynode"), 1, &[1, 2]).unwrap();
    assert_eq!(gleam().reference(&r, None).to_string(), "#Ref<mynode.1.2>");
}

// ---------------------------------------------------------------------------
// Term formatting -- map uses Erlang-form brace
// ---------------------------------------------------------------------------

#[test]
fn gleam_term_map_uses_hash_brace() {
    let m = Term::Map(vec![(
        Term::Atom(Atom::known("key")),
        Term::SmallInteger(1),
    )]);
    // Gleam falls back to Erlang form for maps.
    assert_eq!(gleam().term(&m).to_string(), "#{key => 1}");
}

#[test]
fn gleam_term_atom_erlang_form() {
    assert_eq!(
        gleam().term(&Term::Atom(Atom::known("ok"))).to_string(),
        "ok"
    );
}

#[test]
fn gleam_term_bit_binary() {
    // BitBinary renders as "<<N bits>>" in Gleam dialect (same as
    // Erlang; no dialect-specific shape in v0.1).
    let bb = BitBinary::new(vec![0b11100000], 3).unwrap();
    assert_eq!(gleam().term(&Term::BitBinary(bb)).to_string(), "<<3 bits>>");
}

// ---------------------------------------------------------------------------
// NativeRecord rendering -- OTP 29 wire-level shape, diagnostic display
// ---------------------------------------------------------------------------

#[test]
fn gleam_term_native_record_exported() {
    // Gleam falls back to Erlang-form atoms (bare, no `:` prefix); the
    // `records:create(...)` wrapper text is dialect-independent.
    let nr = NativeRecord {
        module: Atom::known("user_mod"),
        name: Atom::known("point"),
        is_exported: true,
        fields: vec![
            (Atom::known("x"), Term::SmallInteger(1)),
            (Atom::known("y"), Term::SmallInteger(2)),
        ],
    };
    assert_eq!(
        gleam().term(&Term::native_record(nr)).to_string(),
        "records:create(user_mod, point, [{x, 1}, {y, 2}], #{is_exported => true})"
    );
}

#[test]
fn gleam_term_native_record_not_exported() {
    let nr = NativeRecord {
        module: Atom::known("user_mod"),
        name: Atom::known("point"),
        is_exported: false,
        fields: vec![(Atom::known("x"), Term::Atom(Atom::known("undefined")))],
    };
    assert_eq!(
        gleam().term(&Term::native_record(nr)).to_string(),
        "records:create(user_mod, point, [{x, undefined}], #{is_exported => false})"
    );
}

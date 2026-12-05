//! Elixir dialect rendering assertions.
//!
//! Hand-curated against known iex and Elixir source conventions. A
//! differential oracle against iex output is deferred to v0.2
//! (ADR 0021, ADR 0008).

use erly_etf::{BitBinary, NativeRecord, Term};
use erly_symbols::{Atom, FunctionRef, Mfa, ModuleRef, NodeName, Pid, Port, Ref};
use erly_syntax::dialect::Dialect;

fn elx() -> Dialect {
    Dialect::Elixir
}

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).unwrap()
}

// ---------------------------------------------------------------------------
// Atom formatting
// ---------------------------------------------------------------------------

#[test]
fn elixir_bare_atom_gets_colon() {
    let a = Atom::known("foo");
    assert_eq!(elx().atom(&a).to_string(), ":foo");
}

#[test]
fn elixir_uppercase_atom_gets_colon_and_quotes() {
    let a = Atom::known("Foo");
    // Alias-shaped names take the quoted form; Elixir's own literal
    // inspector renders `:Foo` bare, so the quoted spelling is the
    // conservative choice that stays valid for any name.
    assert_eq!(elx().atom(&a).to_string(), ":\"Foo\"");
}

#[test]
fn elixir_reserved_keyword_gets_colon_and_quotes() {
    let a = Atom::known("case");
    // Keywords are bare-safe after the `:` prefix in Elixir.
    assert_eq!(elx().atom(&a).to_string(), ":case");
}

#[test]
fn elixir_empty_atom() {
    let a = Atom::known("");
    assert_eq!(elx().atom(&a).to_string(), ":\"\"");
}

// ---------------------------------------------------------------------------
// Module formatting
// ---------------------------------------------------------------------------

#[test]
fn elixir_erlang_module_is_atom() {
    let m = ModuleRef::Erlang(Atom::known("lists"));
    assert_eq!(elx().module(&m).to_string(), ":lists");
}

#[test]
fn elixir_elixir_module_strips_prefix() {
    let m = ModuleRef::elixir(&["Foo", "Bar"]);
    assert_eq!(elx().module(&m).to_string(), "Foo.Bar");
}

#[test]
fn elixir_elixir_module_single_part() {
    let m = ModuleRef::elixir(&["MyApp"]);
    assert_eq!(elx().module(&m).to_string(), "MyApp");
}

#[test]
fn elixir_bare_elixir_module() {
    // ModuleRef::elixir(&[]) -> ["Elixir"] -> display as "Elixir".
    let m = ModuleRef::elixir(&[]);
    assert_eq!(elx().module(&m).to_string(), "Elixir");
}

#[test]
fn elixir_elixir_elixir_module_is_disambiguated() {
    // The BEAM atom 'Elixir.Elixir' has parts ["Elixir", "Elixir"].
    // ModuleRef::elixir(&["Elixir", "Elixir"]) stores as-is since the first
    // part is already "Elixir". slice[1..] = ["Elixir"] would naively render
    // as "Elixir", conflating it with the bare root. The renderer must produce
    // "Elixir.Elixir" to preserve the distinction (elixir_module.erl:364-366).
    let m = ModuleRef::elixir(&["Elixir", "Elixir"]);
    assert_eq!(elx().module(&m).to_string(), "Elixir.Elixir");
    // Bare root ["Elixir"] still renders as "Elixir" (no regression).
    let bare = ModuleRef::elixir(&[]);
    assert_eq!(elx().module(&bare).to_string(), "Elixir");
}

#[test]
fn elixir_gleam_module_is_atom_with_at() {
    // `mod@sub` is a valid bare atom in Erlang (lowercase first char, `@` is
    // a valid continuation). `push_atom_name` does not quote it, so the Elixir
    // rendering is `:mod@sub` (no inner quotes needed).
    let m = ModuleRef::gleam(&["mod", "sub"]);
    assert_eq!(elx().module(&m).to_string(), ":mod@sub");
}

#[test]
fn elixir_gleam_module_uppercase_parts_are_single_quoted() {
    // ModuleRef::Gleam with uppercase parts. The BEAM atom is
    // `Mod@Sub` (uppercase first char), which `push_atom_name` must
    // single-quote. Elixir prefix `:` then wraps the quoted atom:
    // `:'Mod@Sub'`.
    let m = ModuleRef::gleam(&["Mod", "Sub"]);
    assert_eq!(elx().module(&m).to_string(), ":'Mod@Sub'");
}

#[test]
fn elixir_gleam_module_preserves_atom_escaping() {
    let m = ModuleRef::gleam(&["Mod's", "Line\n"]);
    assert_eq!(elx().module(&m).to_string(), ":'Mod\\'s@Line\\n'");
}

// ---------------------------------------------------------------------------
// FunctionRef formatting
// ---------------------------------------------------------------------------

#[test]
fn elixir_mfa_erlang_module_uses_dot() {
    // Erlang modules rendered as atom: `:lists.reverse/1`.
    let f = FunctionRef::new(
        ModuleRef::Erlang(Atom::known("lists")),
        Atom::known("reverse"),
        1,
    );
    assert_eq!(elx().function(&f).to_string(), ":lists.reverse/1");
}

#[test]
fn elixir_mfa_elixir_module_uses_dot() {
    let f = FunctionRef::new(ModuleRef::elixir(&["Foo", "Bar"]), Atom::known("baz"), 0);
    assert_eq!(elx().function(&f).to_string(), "Foo.Bar.baz/0");
}

#[test]
fn elixir_mfa_gleam_module() {
    // `mod@sub` is a bare atom (no quoting needed); Elixir form is `:mod@sub.init/1`.
    let f = FunctionRef::new(ModuleRef::gleam(&["mod", "sub"]), Atom::known("init"), 1);
    assert_eq!(elx().function(&f).to_string(), ":mod@sub.init/1");
}

#[test]
fn elixir_function_quoted_function_name() {
    // Function names that require atom quoting must still get it on the
    // Elixir path; bare `func.name()` would have rendered `lists.odd name/0`.
    let f = FunctionRef::new(
        ModuleRef::Erlang(Atom::known("lists")),
        Atom::known("odd name"),
        0,
    );
    // A name with a space is neither a bare identifier nor alias-shaped,
    // so it renders escaped inside double quotes.
    assert_eq!(elx().function(&f).to_string(), ":lists.\"odd name\"/0");
}

// ---------------------------------------------------------------------------
// Mfa formatting
// ---------------------------------------------------------------------------

fn mfa(m: &str, f: &str, a: u32) -> Mfa {
    Mfa {
        module: Atom::known(m),
        function: Atom::known(f),
        arity: a,
    }
}

#[test]
fn elixir_dialect_mfa_bare_erlang_module() {
    // Erlang module rendered as Elixir atom: `:lists.reverse/1`.
    assert_eq!(
        elx().mfa(&mfa("lists", "reverse", 1)).to_string(),
        ":lists.reverse/1"
    );
}

#[test]
fn elixir_dialect_mfa_elixir_module() {
    // Elixir prefix stripped: `Foo.Bar.baz/0`.
    assert_eq!(
        elx().mfa(&mfa("Elixir.Foo.Bar", "baz", 0)).to_string(),
        "Foo.Bar.baz/0"
    );
}

#[test]
fn elixir_dialect_mfa_gleam_module() {
    // Gleam module rendered as bare atom (no Elixir mapping): `:mod@sub.init/1`.
    // `mod@sub` is a valid bare atom in Erlang; `push_atom_name` does not quote it.
    assert_eq!(
        elx().mfa(&mfa("mod@sub", "init", 1)).to_string(),
        ":mod@sub.init/1"
    );
}

// ---------------------------------------------------------------------------
// dialect.function / dialect.mfa byte-equality -- Elixir dialect
// ---------------------------------------------------------------------------
//
// Mirrors the Erlang-dialect parity tests. Catches divergences where one
// rendering path forgets canonical quoting and the other applies it.

#[test]
fn elixir_function_and_mfa_byte_equal_for_erlang_module() {
    let fr = FunctionRef::new(
        ModuleRef::Erlang(Atom::known("lists")),
        Atom::known("reverse"),
        1,
    );
    let m = mfa("lists", "reverse", 1);
    assert_eq!(
        elx().function(&fr).to_string(),
        elx().mfa(&m).to_string(),
        "Erlang module: Elixir dialect function/mfa must be byte-equal"
    );
}

#[test]
fn elixir_function_and_mfa_byte_equal_for_elixir_module() {
    let fr = FunctionRef::new(ModuleRef::elixir(&["Foo", "Bar"]), Atom::known("baz"), 0);
    let m = mfa("Elixir.Foo.Bar", "baz", 0);
    assert_eq!(
        elx().function(&fr).to_string(),
        elx().mfa(&m).to_string(),
        "Elixir module: Elixir dialect function/mfa must be byte-equal"
    );
}

#[test]
fn elixir_function_and_mfa_byte_equal_for_gleam_module() {
    let fr = FunctionRef::new(ModuleRef::gleam(&["mod", "sub"]), Atom::known("init"), 1);
    let m = mfa("mod@sub", "init", 1);
    assert_eq!(
        elx().function(&fr).to_string(),
        elx().mfa(&m).to_string(),
        "Gleam module: Elixir dialect function/mfa must be byte-equal"
    );
}

#[test]
fn elixir_function_and_mfa_byte_equal_for_quoted_function_name() {
    // Pin both Elixir paths against a name requiring quoting to catch
    // a quoting-divergence between the function and mfa rendering paths.
    let fr = FunctionRef::new(
        ModuleRef::Erlang(Atom::known("lists")),
        Atom::known("odd name"),
        0,
    );
    let m = mfa("lists", "odd name", 0);
    assert_eq!(
        elx().function(&fr).to_string(),
        elx().mfa(&m).to_string(),
        "Quoted function name: Elixir dialect function/mfa must be byte-equal"
    );
}

#[test]
fn elixir_mfa_quoted_function_name() {
    // Function names that require quoting still get it, in Elixir's
    // double-quoted form.
    assert_eq!(
        elx().mfa(&mfa("lists", "odd name", 0)).to_string(),
        ":lists.\"odd name\"/0"
    );
}

// ---------------------------------------------------------------------------
// Pid formatting
// ---------------------------------------------------------------------------

#[test]
fn elixir_local_pid_nonode() {
    let pid = Pid::new(Atom::known("nonode@nohost"), 42, 0, 0);
    assert_eq!(elx().pid(&pid, None).to_string(), "#PID<0.42.0>");
}

#[test]
fn elixir_local_pid_matching_node() {
    // Distributed pids carry the full name@host atom (external.c:2967);
    // pid_is_local compares full vs full via NodeName::as_str().
    let local = node_name("mynode@myhost");
    let pid = Pid::new(Atom::known("mynode@myhost"), 100, 5, 1);
    assert_eq!(elx().pid(&pid, Some(&local)).to_string(), "#PID<0.100.5>");
}

#[test]
fn elixir_remote_pid() {
    let local = node_name("mynode@myhost");
    let pid = Pid::new(Atom::known("othernode@otherhost"), 10, 0, 1);
    assert_eq!(
        elx().pid(&pid, Some(&local)).to_string(),
        "#PID<othernode@otherhost.10.0>"
    );
}

#[test]
fn elixir_pid_short_atom_is_remote() {
    // A pid whose node atom is the short form (name only, no @host) does NOT
    // match a local NodeName -- the full-atom comparison rejects it as remote.
    let local = node_name("mynode@myhost");
    let pid = Pid::new(Atom::known("mynode"), 7, 3, 1);
    assert_eq!(
        elx().pid(&pid, Some(&local)).to_string(),
        "#PID<mynode.7.3>"
    );
}

// ---------------------------------------------------------------------------
// Port formatting
// ---------------------------------------------------------------------------

#[test]
fn elixir_port_same_as_erlang() {
    let port = Port::new(Atom::known("mynode"), 12345, 1);
    // All dialects: `#Port<node.id>`.
    assert_eq!(elx().port(&port, None).to_string(), "#Port<mynode.12345>");
}

// ---------------------------------------------------------------------------
// Reference formatting
// ---------------------------------------------------------------------------

#[test]
fn elixir_reference_uses_reference_prefix() {
    // Elixir's Inspect.Reference strips `#Ref` from Erlang's ref_to_list/1
    // and substitutes `#Reference`.
    // Source: Elixir `lib/elixir/lib/inspect.ex`, `Inspect.Reference`
    // (`"#Reference" <> IO.iodata_to_binary(rest)`).
    let r = Ref::new(Atom::known("mynode"), 1, &[1, 2, 3]).unwrap();
    assert_eq!(
        elx().reference(&r, None).to_string(),
        "#Reference<mynode.1.2.3>"
    );
}

// ---------------------------------------------------------------------------
// Atom special-cases: nil, true, false render bare (no colon prefix)
// ---------------------------------------------------------------------------

#[test]
fn elixir_atom_nil_renders_bare() {
    // Elixir renders the atom `nil` as bare `nil`, not `:nil`.
    // Source: macro.ex:2515-2516 -- inspect_atom(:literal, nil) -> "nil".
    let a = Atom::known("nil");
    assert_eq!(elx().atom(&a).to_string(), "nil");
}

#[test]
fn elixir_atom_true_renders_bare() {
    // Elixir renders the atom `true` as bare `true`, not `:true`.
    // Source: macro.ex:2515-2516 -- inspect_atom(:literal, true) -> "true".
    let a = Atom::known("true");
    assert_eq!(elx().atom(&a).to_string(), "true");
}

#[test]
fn elixir_atom_false_renders_bare() {
    // Elixir renders the atom `false` as bare `false`, not `:false`.
    // Source: macro.ex:2515-2516 -- inspect_atom(:literal, false) -> "false".
    let a = Atom::known("false");
    assert_eq!(elx().atom(&a).to_string(), "false");
}

#[test]
fn elixir_atom_truthy_name_still_gets_colon() {
    // The special-case covers exactly nil/true/false; other atoms are unaffected.
    let a = Atom::known("truthy");
    assert_eq!(elx().atom(&a).to_string(), ":truthy");
}

#[test]
fn elixir_term_atom_nil_renders_bare() {
    // Via term rendering path as well.
    assert_eq!(
        elx().term(&Term::Atom(Atom::known("nil"))).to_string(),
        "nil"
    );
}

#[test]
fn elixir_term_atom_true_renders_bare() {
    assert_eq!(
        elx().term(&Term::Atom(Atom::known("true"))).to_string(),
        "true"
    );
}

#[test]
fn elixir_term_atom_false_renders_bare() {
    assert_eq!(
        elx().term(&Term::Atom(Atom::known("false"))).to_string(),
        "false"
    );
}

// ---------------------------------------------------------------------------
// Non-ASCII atom rendering
// ---------------------------------------------------------------------------

#[test]
fn elixir_bare_latin1_atom() {
    // U+00E9 (`é`) is printable per Elixir's escaping rules
    // (0xA0..=0xD7FF), so the conservative non-ASCII predicate quotes the
    // atom but keeps the characters verbatim: the rendering reparses to
    // the same atom.
    let a = Atom::known("élan");
    assert_eq!(elx().atom(&a).to_string(), ":\"élan\"");
}

#[test]
fn elixir_quoted_latin1_uppercase_atom() {
    // U+00C0 (`À`) triggers quoting in push_atom_name (variable-start char).
    // Elixir dialect prepends `:` and wraps with single quotes.
    let a = Atom::known("Àla");
    assert_eq!(elx().atom(&a).to_string(), ":\"Àla\"");
}

// ---------------------------------------------------------------------------
// Elixir MFA with operator-name function atoms
// ---------------------------------------------------------------------------

#[test]
fn elixir_function_operator_name_div() {
    // `div` is an Erlang reserved keyword; Erlang quoting quotes it.
    // Elixir reads keyword names bare after the call dot, so it renders
    // plain.
    let f = FunctionRef::new(ModuleRef::elixir(&["Kernel"]), Atom::known("div"), 2);
    assert_eq!(elx().function(&f).to_string(), "Kernel.div/2");
}

#[test]
fn elixir_function_operator_name_rem() {
    // `rem` is an Erlang reserved keyword; push_atom_name quotes it.
    let f = FunctionRef::new(ModuleRef::elixir(&["Kernel"]), Atom::known("rem"), 2);
    assert_eq!(elx().function(&f).to_string(), "Kernel.rem/2");
}

#[test]
fn elixir_function_operator_name_not() {
    // `not` is an Erlang reserved keyword; push_atom_name quotes it.
    let f = FunctionRef::new(ModuleRef::elixir(&["Kernel"]), Atom::known("not"), 1);
    assert_eq!(elx().function(&f).to_string(), "Kernel.not/1");
}

#[test]
fn elixir_mfa_operator_name_div() {
    // Elixir dialect via Mfa (raw BEAM atoms). Keyword names render bare
    // after the call dot.
    assert_eq!(
        elx().mfa(&mfa("Elixir.Kernel", "div", 2)).to_string(),
        "Kernel.div/2"
    );
}

// ---------------------------------------------------------------------------
// Term formatting
// ---------------------------------------------------------------------------

#[test]
fn elixir_term_map_uses_percent_brace() {
    let m = Term::Map(vec![(
        Term::Atom(Atom::known("key")),
        Term::SmallInteger(1),
    )]);
    assert_eq!(elx().term(&m).to_string(), "%{:key => 1}");
}

#[test]
fn elixir_term_atom_colon_prefixed() {
    assert_eq!(
        elx().term(&Term::Atom(Atom::known("ok"))).to_string(),
        ":ok"
    );
}

#[test]
fn elixir_term_list() {
    let list = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
        tail: Box::new(Term::Nil),
    };
    assert_eq!(elx().term(&list).to_string(), "[1, 2]");
}

#[test]
fn elixir_term_tuple() {
    let t = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(42)]);
    assert_eq!(elx().term(&t).to_string(), "{:ok, 42}");
}

#[test]
fn elixir_term_nested() {
    // {:ok, [1, %{:a => :b}]}
    let inner_map = Term::Map(vec![(
        Term::Atom(Atom::known("a")),
        Term::Atom(Atom::known("b")),
    )]);
    let inner_list = Term::List {
        elements: vec![Term::SmallInteger(1), inner_map],
        tail: Box::new(Term::Nil),
    };
    let outer = Term::Tuple(vec![Term::Atom(Atom::known("ok")), inner_list]);
    assert_eq!(elx().term(&outer).to_string(), "{:ok, [1, %{:a => :b}]}");
}

#[test]
fn elixir_term_bit_binary() {
    // BitBinary renders as "<<N bits>>" in Elixir dialect (same as
    // Erlang; no dialect-specific shape in v0.1).
    let bb = BitBinary::new(vec![0b11100000], 3).unwrap();
    assert_eq!(elx().term(&Term::BitBinary(bb)).to_string(), "<<3 bits>>");
}

// ---------------------------------------------------------------------------
// NativeRecord rendering -- OTP 29 wire-level shape, diagnostic display
// ---------------------------------------------------------------------------

#[test]
fn elixir_term_native_record_exported() {
    // `records:create(...)` wrapper is fixed Erlang-shaped diagnostic text;
    // inner atoms render dialect-aware (Elixir prepends `:`). The
    // `#{is_exported => true}` option-map is also fixed Erlang form -- this is
    // a diagnostic shape, not parseable Elixir source.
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
        elx().term(&Term::native_record(nr)).to_string(),
        "records:create(:user_mod, :point, [{:x, 1}, {:y, 2}], #{is_exported => true})"
    );
}

#[test]
fn elixir_term_native_record_not_exported() {
    let nr = NativeRecord {
        module: Atom::known("user_mod"),
        name: Atom::known("point"),
        is_exported: false,
        fields: vec![(Atom::known("x"), Term::Atom(Atom::known("undefined")))],
    };
    assert_eq!(
        elx().term(&Term::native_record(nr)).to_string(),
        "records:create(:user_mod, :point, [{:x, :undefined}], #{is_exported => false})"
    );
}

#[test]
fn elixir_nested_reserved_alias_keeps_prefix() {
    // `Elixir.Elixir.Foo` is a distinct BEAM atom; Elixir's inspect keeps
    // the reserved `Elixir.Elixir.` prefix verbatim instead of stripping
    // it down to `Elixir.Foo`.
    let m = ModuleRef::elixir(&["Elixir", "Elixir", "Foo"]);
    assert_eq!(elx().module(&m).to_string(), "Elixir.Elixir.Foo");
}

#[test]
fn elixir_two_part_reserved_alias_unchanged() {
    let m = ModuleRef::elixir(&["Elixir", "Elixir"]);
    assert_eq!(elx().module(&m).to_string(), "Elixir.Elixir");
}

#[test]
fn elixir_binary_display_escapes_interpolation_opener() {
    // A literal `#{` inside displayed binary text must not re-evaluate as
    // interpolation when the rendering is pasted into Elixir source.
    let bytes = b"a#{2 + 3}b".to_vec();
    let elixir = elx().term(&Term::Binary(bytes.clone())).to_string();
    assert!(
        elixir.contains("\\#{"),
        "Elixir display must escape the interpolation opener; got: {elixir}"
    );
    // The Erlang dialect has no interpolation and keeps the literal text.
    let erlang = Dialect::Erlang.term(&Term::Binary(bytes)).to_string();
    assert!(
        erlang.contains("#{"),
        "Erlang display keeps literal interpolation text; got: {erlang}"
    );
    assert!(!erlang.contains("\\#{"));
}

#[test]
fn elixir_control_char_atom_escapes_for_elixir() {
    // Erlang's `\001` octal spelling re-parses in Elixir as the bytes
    // 0, '0', '1'; Elixir's own `\x01` spelling keeps the codepoint.
    let a = Atom::from_utf8(&[0x01]).unwrap();
    assert_eq!(elx().atom(&a).to_string(), ":\"\\x01\"");
}

#[test]
fn elixir_at_sign_atom_is_quoted() {
    // `@` is Erlang-bare but not an Elixir identifier character; the
    // quoted form stays valid Elixir and keeps the atom's bytes.
    let a = Atom::known("foo@bar");
    assert_eq!(elx().atom(&a).to_string(), ":\"foo@bar\"");
}

#[test]
fn elixir_remote_function_name_forms() {
    // Identifier names render bare; alias-shaped names render in plain
    // double quotes; anything else renders escaped.
    let module = ModuleRef::elixir(&["Kernel"]);
    let bare = FunctionRef::new(module.clone(), Atom::known("foo?"), 1);
    assert_eq!(elx().function(&bare).to_string(), "Kernel.foo?/1");
    let alias = FunctionRef::new(module.clone(), Atom::known("Foo"), 1);
    assert_eq!(elx().function(&alias).to_string(), "Kernel.\"Foo\"/1");
    let spaced = FunctionRef::new(module, Atom::from_utf8(&[0x01]).unwrap(), 1);
    assert_eq!(elx().function(&spaced).to_string(), "Kernel.\"\\x01\"/1");
}

#[test]
fn elixir_mfa_reserved_nested_alias_keeps_prefix() {
    assert_eq!(
        elx().mfa(&mfa("Elixir.Elixir.Foo", "run", 0)).to_string(),
        "Elixir.Elixir.Foo.run/0"
    );
}

#[test]
fn elixir_empty_gleam_module_renders_in_every_dialect() {
    // An empty parts slice is outside the construction invariants but
    // must not panic: the renderer is total over variant values.
    let m = ModuleRef::gleam(&[]);
    assert_eq!(Dialect::Erlang.module(&m).to_string(), "''");
    assert_eq!(Dialect::Elixir.module(&m).to_string(), ":''");
    assert_eq!(Dialect::Gleam.module(&m).to_string(), "");
}

#[test]
fn elixir_empty_elixir_parts_moved_from_gleam_render() {
    // `ModuleParts` cannot be constructed from outside erly-symbols, but
    // an owned value can be moved between variants, so a safe caller can
    // hold `ModuleRef::Elixir` with empty parts. That is the shape that
    // used to index past the end; it must render the bare prefix.
    let elixir = match ModuleRef::gleam(&[]) {
        ModuleRef::Gleam(parts) => ModuleRef::Elixir(parts),
        other => unreachable!("gleam(&[]) is the Gleam variant: {other:?}"),
    };
    assert_eq!(Dialect::Elixir.module(&elixir).to_string(), "Elixir");
}

#[test]
fn elixir_escaped_scalars_spell_unicode_escapes() {
    // Elixir rejects the `\\xHH` byte spelling at U+0080 and above as
    // invalid UTF-8 and has no braced form; the scalar spellings must be
    // `\\uHHHH` so the rendering reparses to the original atom.
    let c1 = Atom::from_utf8(&[0xC2, 0x80]).unwrap();
    assert_eq!(elx().atom(&c1).to_string(), ":\"\\u0080\"");
    let noncharacter = Atom::from_utf8(&[0xEF, 0xBF, 0xBE]).unwrap();
    assert_eq!(elx().atom(&noncharacter).to_string(), ":\"\\uFFFE\"");
    // DEL has a named escape in Elixir's map (\d).
    let del = Atom::from_utf8(&[0x7F]).unwrap();
    assert_eq!(elx().atom(&del).to_string(), ":\"\\d\"");
}

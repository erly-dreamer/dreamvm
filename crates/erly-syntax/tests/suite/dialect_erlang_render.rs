//! Erlang dialect rendering assertions.
//!
//! Each test case is hand-curated against known OTP shell output or the
//! Erlang specification. At v0.1 these are the primary correctness tests for
//! the Erlang dialect; a differential oracle against OTP-shell output is
//! deferred to v0.2 (`erly-syntax`, ADR 0021).

use erly_etf::{BigInt, BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign, Term};
use erly_symbols::{Atom, FunctionRef, Mfa, ModuleRef, NodeName, Pid, Port, Ref};
use erly_syntax::dialect::Dialect;

fn erl() -> Dialect {
    Dialect::Erlang
}

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).unwrap()
}

// ---------------------------------------------------------------------------
// Atom formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_bare_atom() {
    let a = Atom::known("foo");
    assert_eq!(erl().atom(&a).to_string(), "foo");
}

#[test]
fn erlang_bare_atom_with_at() {
    // Atoms containing `@` are valid bare atoms in Erlang (e.g. node names).
    let a = Atom::known("foo@bar");
    assert_eq!(erl().atom(&a).to_string(), "foo@bar");
}

#[test]
fn erlang_quoted_atom_uppercase_first() {
    let a = Atom::known("Foo");
    assert_eq!(erl().atom(&a).to_string(), "'Foo'");
}

#[test]
fn erlang_quoted_atom_reserved_keyword() {
    let a = Atom::known("case");
    assert_eq!(erl().atom(&a).to_string(), "'case'");
}

#[test]
fn erlang_quoted_atom_with_space() {
    let a = Atom::known("hello world");
    assert_eq!(erl().atom(&a).to_string(), "'hello world'");
}

#[test]
fn erlang_empty_atom_is_quoted() {
    let a = Atom::known("");
    assert_eq!(erl().atom(&a).to_string(), "''");
}

// ---------------------------------------------------------------------------
// Module formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_erlang_module() {
    let m = ModuleRef::Erlang(Atom::known("lists"));
    assert_eq!(erl().module(&m).to_string(), "lists");
}

#[test]
fn erlang_elixir_module_is_beam_atom_verbatim() {
    // Elixir module atoms start with uppercase so `push_atom_name` single-quotes
    // them in Erlang dialect. The dotted form `Elixir.Foo.Bar` tokenises as a
    // variable per `erl_scan:scan_variable` (uppercase first byte), so the
    // unquoted form is not a valid Erlang atom; the quoted form is.
    let m = ModuleRef::elixir(&["Foo", "Bar"]);
    assert_eq!(erl().module(&m).to_string(), "'Elixir.Foo.Bar'");
}

#[test]
fn erlang_module_erlang_atom_needs_quoting() {
    // Erlang-module atoms that require canonical quoting (space, dots, leading
    // uppercase) must be quoted by `fmt_module`. The Erlang-atom arm routes
    // through `push_atom_name` so atoms like `'odd module'` and `'1.2.3'`
    // render as valid Erlang atoms; the bare `lists` form remains unquoted.
    let m = ModuleRef::Erlang(Atom::known("odd module"));
    assert_eq!(erl().module(&m).to_string(), "'odd module'");
    let m = ModuleRef::Erlang(Atom::known("1.2.3"));
    assert_eq!(erl().module(&m).to_string(), "'1.2.3'");
}

#[test]
fn erlang_bare_elixir_module() {
    // ModuleRef::elixir(&[]) normalises to the bare "Elixir" module. The
    // single-segment atom `Elixir` starts with uppercase and so tokenises as
    // a variable unquoted; canonical Erlang-atom form is the quoted variant.
    let m = ModuleRef::elixir(&[]);
    assert_eq!(erl().module(&m).to_string(), "'Elixir'");
}

#[test]
fn erlang_gleam_module_is_beam_atom_verbatim() {
    let m = ModuleRef::gleam(&["mod", "sub"]);
    assert_eq!(erl().module(&m).to_string(), "mod@sub");
}

#[test]
fn erlang_joined_module_preserves_atom_escaping() {
    let elixir = ModuleRef::elixir(&["Foo's", "Line\n"]);
    assert_eq!(
        erl().module(&elixir).to_string(),
        "'Elixir.Foo\\'s.Line\\n'"
    );

    let gleam = ModuleRef::gleam(&["odd module", "line\n"]);
    assert_eq!(erl().module(&gleam).to_string(), "'odd module@line\\n'");
}

// ---------------------------------------------------------------------------
// FunctionRef formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_mfa_erlang_module() {
    let f = FunctionRef::new(
        ModuleRef::Erlang(Atom::known("lists")),
        Atom::known("reverse"),
        1,
    );
    assert_eq!(erl().function(&f).to_string(), "lists:reverse/1");
}

#[test]
fn erlang_mfa_elixir_module() {
    // Elixir module atoms start with uppercase so `push_atom_name` single-quotes
    // them: `'Elixir.Foo.Bar':baz/0`.  Matches OTP-shell quoting convention.
    let f = FunctionRef::new(ModuleRef::elixir(&["Foo", "Bar"]), Atom::known("baz"), 0);
    assert_eq!(erl().function(&f).to_string(), "'Elixir.Foo.Bar':baz/0");
}

#[test]
fn erlang_mfa_gleam_module() {
    let f = FunctionRef::new(ModuleRef::gleam(&["mod", "sub"]), Atom::known("init"), 1);
    assert_eq!(erl().function(&f).to_string(), "mod@sub:init/1");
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
    let fr = FunctionRef::new(
        ModuleRef::Erlang(Atom::known("lists")),
        Atom::known("reverse"),
        1,
    );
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
    let fr = FunctionRef::new(ModuleRef::elixir(&["Foo", "Bar"]), Atom::known("baz"), 0);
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
    let fr = FunctionRef::new(ModuleRef::gleam(&["mod", "sub"]), Atom::known("init"), 1);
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
    let pid = Pid::new(Atom::known("nonode@nohost"), 42, 0, 0);
    assert_eq!(erl().pid(&pid, None).to_string(), "<0.42.0>");
}

#[test]
fn erlang_local_pid_matching_node() {
    // Distributed pids carry the full name@host atom (external.c:2967);
    // pid_is_local compares full vs full via NodeName::as_str().
    let local = node_name("mynode@myhost");
    let pid = Pid::new(Atom::known("mynode@myhost"), 100, 5, 1);
    assert_eq!(erl().pid(&pid, Some(&local)).to_string(), "<0.100.5>");
}

#[test]
fn erlang_remote_pid() {
    let local = node_name("mynode@myhost");
    let pid = Pid::new(Atom::known("othernode@otherhost"), 10, 0, 1);
    assert_eq!(
        erl().pid(&pid, Some(&local)).to_string(),
        "<othernode@otherhost.10.0>"
    );
}

#[test]
fn erlang_pid_short_atom_is_remote() {
    // A pid whose node atom is the short form (name only, no @host) does NOT
    // match a local NodeName -- the full-atom comparison rejects it as remote.
    let local = node_name("mynode@myhost");
    let pid = Pid::new(Atom::known("mynode"), 7, 3, 1);
    assert_eq!(erl().pid(&pid, Some(&local)).to_string(), "<mynode.7.3>");
}

#[test]
fn erlang_pid_no_local_node() {
    // Without local_node context, pid.node() != "nonode@nohost" -> remote.
    let pid = Pid::new(Atom::known("somenode"), 7, 3, 1);
    assert_eq!(erl().pid(&pid, None).to_string(), "<somenode.7.3>");
}

// ---------------------------------------------------------------------------
// Port formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_port() {
    let port = Port::new(Atom::known("mynode"), 12345, 1);
    assert_eq!(erl().port(&port, None).to_string(), "#Port<mynode.12345>");
}

// ---------------------------------------------------------------------------
// Reference formatting
// ---------------------------------------------------------------------------

#[test]
fn erlang_reference_single_id() {
    let r = Ref::new(Atom::known("mynode"), 1, &[42]).unwrap();
    assert_eq!(erl().reference(&r, None).to_string(), "#Ref<mynode.42>");
}

#[test]
fn erlang_reference_multi_id() {
    let r = Ref::new(Atom::known("mynode"), 1, &[1, 2, 3]).unwrap();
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
    assert_eq!(erl().term(&Term::Float(f)).to_string(), "1.5");
}

#[test]
fn erlang_term_atom() {
    assert_eq!(erl().term(&Term::Atom(Atom::known("ok"))).to_string(), "ok");
}

#[test]
fn erlang_term_quoted_atom() {
    assert_eq!(
        erl().term(&Term::Atom(Atom::known("Foo"))).to_string(),
        "'Foo'"
    );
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
    let t = Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(42)]);
    assert_eq!(erl().term(&t).to_string(), "{ok, 42}");
}

#[test]
fn erlang_term_map_uses_hash_brace() {
    let m = Term::Map(vec![(
        Term::Atom(Atom::known("key")),
        Term::SmallInteger(1),
    )]);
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
fn erlang_term_binary_non_ascii_utf8_preserves_bytes_with_utf8_specifier() {
    let short = Term::Binary("caf\u{e9}".as_bytes().to_vec());
    assert_eq!(erl().term(&short).to_string(), "<<\"caf\u{e9}\"/utf8>>");

    let emoji = Term::Binary("\u{1f600}".as_bytes().to_vec());
    assert_eq!(erl().term(&emoji).to_string(), "<<\"\u{1f600}\"/utf8>>");

    // Long (>32 byte) printable UTF-8 binaries take the same /utf8 path in Erlang.
    let long_bytes = "caf\u{e9}-".repeat(10).into_bytes();
    assert!(long_bytes.len() > 32);
    let long = Term::Binary(long_bytes);
    let rendered = erl().term(&long).to_string();
    assert!(rendered.starts_with("<<\"") && rendered.ends_with("\"/utf8>>"));

    // Elixir string binaries default to UTF-8, so no Erlang `/utf8` suffix is emitted.
    assert_eq!(
        Dialect::Elixir.term(&short).to_string(),
        "<<\"caf\u{e9}\">>"
    );
}

#[test]
fn erlang_term_export_uses_canonical_atom_quoting() {
    // `fun M:F/A` must canonical-quote both atoms; bare `Atom` Display would
    // emit `fun lists:odd name/0` for a name that needs quoting.
    let e = Term::Export(Export {
        module: Atom::known("Odd Module"),
        function: Atom::known("odd name"),
        arity: 0,
    });
    assert_eq!(erl().term(&e).to_string(), "fun 'Odd Module':'odd name'/0");
}

#[test]
fn erlang_term_nested() {
    // {ok, [1, 2, #{a => b}]}
    let inner_map = Term::Map(vec![(
        Term::Atom(Atom::known("a")),
        Term::Atom(Atom::known("b")),
    )]);
    let inner_list = Term::List {
        elements: vec![Term::SmallInteger(1), Term::SmallInteger(2), inner_map],
        tail: Box::new(Term::Nil),
    };
    let outer = Term::Tuple(vec![Term::Atom(Atom::known("ok")), inner_list]);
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

#[test]
fn erlang_term_bigint_large_decimal() {
    // A value wider than 16 bytes uses arbitrary-precision decimal.
    // This 17-byte little-endian value represents 2^128:
    // bytes [0]*16 ++ [1] encodes 256^16 = 2^128 = 340282366920938463463374607431768211456.
    // Verified against `1 bsl 128` in the Erlang shell (OTP 29.1.2).
    let mut digits = vec![0u8; 16];
    digits.push(1);
    let b = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    });
    assert_eq!(
        erl().term(&b).to_string(),
        "340282366920938463463374607431768211456"
    );
}

#[test]
fn erlang_term_bigint_very_large_negative_decimal() {
    let mut digits = vec![0u8; 512];
    digits.push(1);
    let expected = format!("-{}", num_bigint::BigUint::from_bytes_le(&digits));
    let b = Term::BigInt(BigInt {
        sign: Sign::Negative,
        digits,
    });

    assert_eq!(erl().term(&b).to_string(), expected);
}

// ---------------------------------------------------------------------------
// Non-ASCII atom rendering
// ---------------------------------------------------------------------------

#[test]
fn erlang_bare_latin1_atom() {
    // U+00E9 (`é`) is in the Latin-1 atom-start range (U+00DF..=U+00FF minus
    // U+00F7); `erl_scan` accepts it as a bare-atom start character.
    // `push_atom_name` must emit it unquoted.
    let a = Atom::known("élan");
    assert_eq!(erl().atom(&a).to_string(), "élan");
}

#[test]
fn erlang_quoted_latin1_uppercase_atom() {
    // U+00C0 (`À`) is in the Latin-1 uppercase supplement range; `erl_scan`
    // treats it as a variable-start character, not an atom-start character.
    // `push_atom_name` must single-quote it.
    let a = Atom::known("Àla");
    assert_eq!(erl().atom(&a).to_string(), "'Àla'");
}

// ---------------------------------------------------------------------------
// BitBinary display -- empty bit string must not underflow
// ---------------------------------------------------------------------------

#[test]
fn erlang_term_bit_binary_empty_does_not_panic() {
    // Empty bit string (`<<>>`): 0 bytes, bits_in_last_byte == 0.
    // The display formula `bytes.len() * 8 - (8 - bits_in_last_byte)` would
    // underflow on usize for this case; the correct output is `<<0 bits>>`.
    let bb = BitBinary::new(vec![], 0).unwrap();
    assert_eq!(erl().term(&Term::BitBinary(bb)).to_string(), "<<0 bits>>");
}

#[test]
fn erlang_term_bit_binary_nonempty() {
    // 1 byte, 3 significant bits: 1*8 - (8-3) = 3.
    let bb = BitBinary::new(vec![0b11100000], 3).unwrap();
    assert_eq!(erl().term(&Term::BitBinary(bb)).to_string(), "<<3 bits>>");
}

#[test]
fn erlang_term_bit_binary_full_byte() {
    // 2 bytes, all 8 bits in last byte: 2*8 - (8-8) = 16.
    let bb = BitBinary::new(vec![0xFF, 0xFF], 8).unwrap();
    assert_eq!(erl().term(&Term::BitBinary(bb)).to_string(), "<<16 bits>>");
}

// ---------------------------------------------------------------------------
// NewFun display -- OTP-faithful: raw module atom, old_index, old_uniq
// ---------------------------------------------------------------------------

#[test]
fn erlang_term_new_fun_uses_old_index_and_old_uniq() {
    // OTP #Fun<M.I.U> where I = old_index and U = old_uniq.
    // Distinguishing values (index != old_index, arity != old_uniq) expose
    // any regression that reads the wrong struct fields.
    // Source: erl_printf_term.c:682-690 (PRINT_BUF for module, old_index, old_uniq).
    let pid = Pid::new(Atom::known("nonode@nohost"), 0, 0, 0);
    let nf = NewFun {
        size: 0,
        arity: 2, // arity differs from old_uniq; wrong if arity used in U slot
        uniq: [0u8; 16],
        index: 5, // index differs from old_index; wrong if index used in I slot
        module: Atom::known("Elixir.Foo"),
        old_index: 3, // printed in I position by OTP
        old_uniq: 7,  // printed in U position by OTP
        pid,
        free_vars: vec![],
    };
    assert_eq!(
        erl().term(&Term::new_fun(nf)).to_string(),
        "#Fun<Elixir.Foo.3.7>"
    );
}

#[test]
fn erlang_term_new_fun_module_atom_is_not_quoted() {
    // OTP writes the module via PRINT_BUF (raw atom bytes), not
    // print_atom_name. An Elixir-style atom like `Elixir.Foo` must appear
    // unquoted: `#Fun<Elixir.Foo.1.2>`, never `#Fun<'Elixir.Foo'.1.2>`.
    // Source: erl_printf_term.c:683 uses erts_atom_get_name + PRINT_BUF.
    let pid = Pid::new(Atom::known("nonode@nohost"), 0, 0, 0);
    let nf = NewFun {
        size: 0,
        arity: 0,
        uniq: [0u8; 16],
        index: 0,
        module: Atom::known("Elixir.Foo"),
        old_index: 1,
        old_uniq: 2,
        pid,
        free_vars: vec![],
    };
    let rendered = erl().term(&Term::new_fun(nf)).to_string();
    assert!(
        !rendered.contains('\''),
        "module atom must not be quoted; got: {rendered}"
    );
    assert_eq!(rendered, "#Fun<Elixir.Foo.1.2>");
}

// ---------------------------------------------------------------------------
// FunctionRef Erlang rendering must not panic / return opaque
// fmt::Error for Elixir/Gleam modules whose BEAM atom exceeds 255 chars
// ---------------------------------------------------------------------------

#[test]
fn erlang_function_long_elixir_module_renders_without_error() {
    // An Elixir module whose BEAM atom (Elixir.A.B....) exceeds OTP's 255-char
    // atom cap. `to_atom()` returns `Err(AtomError::TooLong)` for this input;
    // the formatter must not silently return `Err(fmt::Error)` -- it must
    // produce a best-effort string so tool-builder output is not silently
    // truncated or blank.
    //
    // The BEAM atom for this module is `Elixir.` + 30 parts joined by `.`,
    // each 10 chars: 7 + (30*10) + 29 = 336 chars > 255.
    // The parts are distinct so a truncated join cannot still satisfy the
    // assertions below.
    let parts: Vec<String> = (0..30).map(|i| format!("LongPart{i:02}")).collect();
    let part_refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let module = ModuleRef::elixir(&part_refs);
    let func = FunctionRef::new(module, Atom::known("action"), 1);
    // The full joined MFA must survive: canonical Erlang quoting around the
    // dotted module atom, the `:` separator, the function name, and the
    // arity. Dropping any interior part breaks the equality, so a truncated
    // join cannot pass.
    let rendered = erl().function(&func).to_string();
    assert_eq!(
        rendered,
        format!("'Elixir.{}':action/1", parts.join(".")),
        "expected the full joined MFA"
    );
}

// ---------------------------------------------------------------------------
// NativeRecord rendering -- OTP 29 wire-level shape, diagnostic display
// ---------------------------------------------------------------------------

#[test]
fn erlang_term_native_record_exported() {
    // `records:create(Module, Name, [{Field, Value}, ...], #{is_exported => Bool})`
    // in Erlang dialect: atoms are bare (no `:` prefix), the option-map uses
    // `#{` (Erlang map syntax), the literal is `true`.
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
        erl().term(&Term::native_record(nr)).to_string(),
        "records:create(user_mod, point, [{x, 1}, {y, 2}], #{is_exported => true})"
    );
}

#[test]
fn erlang_term_native_record_not_exported() {
    let nr = NativeRecord {
        module: Atom::known("user_mod"),
        name: Atom::known("point"),
        is_exported: false,
        fields: vec![(Atom::known("x"), Term::Atom(Atom::known("undefined")))],
    };
    assert_eq!(
        erl().term(&Term::native_record(nr)).to_string(),
        "records:create(user_mod, point, [{x, undefined}], #{is_exported => false})"
    );
}

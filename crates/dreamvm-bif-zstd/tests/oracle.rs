//! Differential oracle test for `dreamvm-bif-zstd`.

#![cfg(not(feature = "term-heap-kernel-migration"))]
//!
//! Replays `tests/oracles/zstd_oracle.toml` -- authored by
//! `cargo xtask gen-zstd-oracle` driving the pinned OTP 29.0.5's own `zstd`
//! module -- through the registered `zstd:*` NIF surface.
//!
//! Every call here goes through [`BIF_REGISTRY`], resolved by the same
//! `(module, function, arity)` triple the interpreter's `-nifs` intercept
//! resolves, and with the argument shapes `zstd.erl` hands its NIFs. That is
//! deliberate: helper-level tests over `backend` already exist, and
//! `docs/stewardship/test-discipline.md` ("Native-facing BIFs") asks for at
//! least one test that invokes the registered BIF with the wrapper's real
//! shape.
//!
//! # What each entry kind proves
//!
//! - `frame`: the streaming decompress NIF, driven exactly as `zstd.erl`'s
//!   `codec_loop/3` drives it, turns OTP's frame back into the original
//!   plaintext; and `get_frame_header_nif` reads the same seven header fields
//!   OTP's `zstd:get_frame_header/1` read out of that same frame. The frame
//!   bytes are an input, not an assertion: DREAM links its own libzstd, whose
//!   framing choices differ from the one OTP bundles.
//! - `parameter`: the get/set parameter NIFs answer what OTP's answer,
//!   including OTP's boolean read-back quirk (a set `checksumFlag` still reads
//!   `false`) and the `{badarg, {invalid_key | invalid_value, _}}` shapes.
//! - `dict`: `getDictId_fromDict_nif` agrees with `zstd:get_dict_id/1`.
//!
//! OTP source: `lib/stdlib/src/zstd.erl` (`codec_loop/3` at line 723,
//! `-nifs([...])` at line 225) and
//! `erts/emulator/nifs/common/zstd_nif.c`.

use dreamvm_bif_zstd::{BIF_REGISTRY, BifEntry};
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Oracle schema
// ---------------------------------------------------------------------------

#[derive(Debug, serde::Deserialize)]
struct Oracle {
    provenance: Provenance,
    entries: Vec<Entry>,
}

#[derive(Debug, serde::Deserialize)]
struct Provenance {
    otp_version: String,
}

#[derive(Debug, serde::Deserialize)]
struct Entry {
    name: String,
    kind: String,

    // kind = "frame"
    #[serde(default)]
    input_hex: String,
    #[serde(default = "one")]
    input_repeat: usize,
    #[serde(default)]
    frame_hex: String,
    #[serde(default)]
    frame_content_size: String,
    #[serde(default)]
    frame_window_size: String,
    #[serde(default)]
    frame_block_size_max: String,
    #[serde(default)]
    frame_header_size: String,
    #[serde(default)]
    frame_dict_id: String,
    #[serde(default)]
    frame_checksum_flag: String,
    #[serde(default)]
    frame_type: String,

    // kind = "parameter"
    #[serde(default)]
    context: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    set_key: String,
    #[serde(default)]
    set_value: String,

    // kind = "dict"
    #[serde(default)]
    dict_hex: String,

    // kind = "parameter" | "dict"
    #[serde(default)]
    expected: String,
}

fn one() -> usize {
    1
}

fn load_oracle() -> Oracle {
    let text = include_str!("oracles/zstd_oracle.toml");
    toml::from_str(text).expect("zstd oracle parses")
}

fn unhex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "odd-length hex: {hex:?}");
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex digit"))
        .collect()
}

// ---------------------------------------------------------------------------
// The registered BIF surface
// ---------------------------------------------------------------------------

/// Resolve `zstd:function/arity` in the static registry the VM merges into its
/// dispatch table, panicking if the registry does not carry it.
fn registered(function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|e| e.module == "zstd" && e.function == function && e.arity == arity)
        .unwrap_or_else(|| panic!("zstd:{function}/{arity} is not in BIF_REGISTRY"))
}

/// Call a registered NIF, returning its value or its exception.
fn call(function: &str, args: &[Term]) -> Result<Term, Exception> {
    let entry = registered(function, args.len() as u32);
    match (entry.func)(args) {
        NativeOutcome::Return(t) => Ok(t),
        NativeOutcome::Except(e) => Err(e),
        other => panic!("zstd:{function}/{} returned {other:?}", args.len()),
    }
}

/// Call a registered NIF that must succeed.
fn call_ok(function: &str, args: &[Term]) -> Term {
    call(function, args).unwrap_or_else(|e| panic!("zstd:{function}/{} raised {e:?}", args.len()))
}

fn atom_name(t: &Term) -> Option<String> {
    t.as_atom().map(|a| a.atom().as_str().to_owned())
}

fn binary_bytes(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(b) => b.to_vec(),
        other => panic!("expected a binary, got {other:?}"),
    }
}

/// `ZSTD_e_continue` / `ZSTD_e_end` (`zstd.erl` lines 245-247).
const ZSTD_E_END: i64 = 2;

/// Run `zstd.erl`'s `codec_loop/3` over one input binary, through the
/// registered `decompress_stream_nif/3`.
///
/// The single-binary iovec is the shape `zstd:decompress/2` produces for a
/// binary argument, so the loop only ever sees the `[Data]` clause: the end
/// directive is `ZSTD_e_end` throughout, `{continue, Rem, Out}` re-enters with
/// the remainder, and `{flush, Out}` re-enters with an empty input.
fn decompress_loop(ctx: &Term, frame: &[u8]) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut pending = frame.to_vec();
    let mut steps = 0usize;
    loop {
        steps += 1;
        let result = call_ok(
            "decompress_stream_nif",
            &[
                ctx.clone(),
                Term::binary(pending.clone()),
                Term::int(ZSTD_E_END),
            ],
        );
        let ReprView::Tuple(fields) = result.view() else {
            panic!("decompress_stream_nif must return a tuple, got {result:?}");
        };
        let tag = atom_name(&fields[0]).expect("codec result tag is an atom");
        match (tag.as_str(), fields.len()) {
            ("continue", 3) => {
                out.extend_from_slice(&binary_bytes(&fields[2]));
                pending = binary_bytes(&fields[1]);
            }
            ("continue" | "flush", 2) => {
                out.extend_from_slice(&binary_bytes(&fields[1]));
                pending.clear();
            }
            ("done", 2) => {
                out.extend_from_slice(&binary_bytes(&fields[1]));
                return (out, steps);
            }
            _ => panic!("unexpected codec result {result:?}"),
        }
    }
}

/// Render a term the way OTP's `~0p` rendered the value the oracle recorded:
/// integers bare, atoms bare except that a quoted atom keeps its quotes.
fn otp_render(t: &Term) -> String {
    if let Some(name) = atom_name(t) {
        // `~p` quotes an atom that does not lex as an unquoted one. Every atom
        // this oracle sees is either lowercase-alphanumeric or a `ZSTD_`-
        // prefixed frame type, and only the latter needs quoting.
        let unquoted = name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@');
        return if unquoted { name } else { format!("'{name}'") };
    }
    match t.view() {
        ReprView::Int(n) => n.to_string(),
        other => panic!("no OTP rendering for {other:?}"),
    }
}

/// Render the exception the oracle recorded for a raising parameter call.
///
/// The generator caught `{Class, Reason}`; every raise on this surface is
/// `error:{badarg, {invalid_key | invalid_value, Term}}`.
fn render_exception(e: &Exception) -> String {
    let reason = &e.value;
    let ReprView::Tuple(outer) = reason.view() else {
        panic!("expected a {{badarg, _}} reason, got {reason:?}");
    };
    assert_eq!(outer.len(), 2, "reason arity: {reason:?}");
    let badarg = atom_name(&outer[0]).expect("reason tag is an atom");
    let ReprView::Tuple(inner) = outer[1].view() else {
        panic!("expected a {{invalid_*, _}} detail, got {reason:?}");
    };
    assert_eq!(inner.len(), 2, "detail arity: {reason:?}");
    let which = atom_name(&inner[0]).expect("detail tag is an atom");
    format!(
        "{{error,{{{badarg},{{{which},{}}}}}}}",
        otp_render(&inner[1])
    )
}

fn param_value_term(source: &str) -> Term {
    match source.parse::<i64>() {
        Ok(n) => Term::int(n),
        Err(_) => Term::atom(erly_symbols::Atom::known(source)),
    }
}

// ---------------------------------------------------------------------------
// Entry replay
// ---------------------------------------------------------------------------

fn check_frame(e: &Entry) {
    let plaintext = unhex(&e.input_hex).repeat(e.input_repeat);
    let frame = unhex(&e.frame_hex);

    // 1. OTP's frame decompresses, through the registered NIF loop, to exactly
    //    the plaintext OTP compressed.
    let ctx = call_ok("init_decompress_nif", &[]);
    let (recovered, steps) = decompress_loop(&ctx, &frame);
    assert_eq!(
        recovered, plaintext,
        "{}: decompressing OTP's frame did not recover the plaintext",
        e.name
    );
    if e.name.starts_with("frame_multibuffer") {
        // The entry exists to drive the `{continue, Rem, Out}` arm, which only
        // fires when the plaintext outruns one `ZSTD_DStreamOutSize` buffer.
        assert!(
            steps > 1,
            "{}: expected a multi-step decompress, took {steps}",
            e.name
        );
    }
    call_ok("decompress_close_nif", &[ctx]);

    // 2. The header DREAM reads out of OTP's frame is the header OTP read.
    let header = call_ok("get_frame_header_nif", &[Term::binary(frame.clone())]);
    let ReprView::Tuple(ok_hdr) = header.view() else {
        panic!("{}: get_frame_header_nif must return {{ok, Map}}", e.name);
    };
    assert_eq!(atom_name(&ok_hdr[0]).as_deref(), Some("ok"), "{}", e.name);
    let field = |key: &str| -> String {
        let map = &ok_hdr[1];
        let ReprView::Map(pairs) = map.view() else {
            panic!("{}: frame header must be a map, got {map:?}", e.name);
        };
        let (_, value) = pairs
            .iter()
            .find(|(k, _)| atom_name(k).as_deref() == Some(key))
            .unwrap_or_else(|| panic!("{}: frame header has no {key}", e.name));
        otp_render(value)
    };
    for (key, expected) in [
        ("frameContentSize", &e.frame_content_size),
        ("windowSize", &e.frame_window_size),
        ("blockSizeMax", &e.frame_block_size_max),
        ("headerSize", &e.frame_header_size),
        ("dictID", &e.frame_dict_id),
        ("checksumFlag", &e.frame_checksum_flag),
        ("frameType", &e.frame_type),
    ] {
        assert_eq!(&field(key), expected, "{}: frame header {key}", e.name);
    }

    // 3. The dictionary id OTP's frame carries.
    let from_frame = call_ok("getDictId_fromFrame_nif", &[Term::binary(frame)]);
    assert_eq!(
        otp_render(&from_frame),
        e.frame_dict_id,
        "{}: getDictId_fromFrame_nif",
        e.name
    );
}

fn check_parameter(e: &Entry) {
    let (init, set, get) = match e.context.as_str() {
        "compress" => (
            "init_compress_nif",
            "set_compress_parameter_nif",
            "get_compress_parameter_nif",
        ),
        "decompress" => (
            "init_decompress_nif",
            "set_decompress_parameter_nif",
            "get_decompress_parameter_nif",
        ),
        other => panic!("{}: unknown context {other:?}", e.name),
    };

    let ctx = call_ok(init, &[]);
    // The generator wrapped the set and the read in one `try`, because OTP
    // raises from the set for a bad value and from the read for an unknown key.
    // Mirror that: whichever call raises first is the recorded answer.
    let result = if e.set_key.is_empty() {
        call(get, &[ctx.clone(), param_value_term(&e.key)])
    } else {
        call(
            set,
            &[
                ctx.clone(),
                param_value_term(&e.set_key),
                param_value_term(&e.set_value),
            ],
        )
        .and_then(|_| call(get, &[ctx.clone(), param_value_term(&e.key)]))
    };

    let rendered = match &result {
        Ok(value) => otp_render(value),
        Err(exception) => render_exception(exception),
    };
    assert_eq!(rendered, e.expected, "{}: parameter answer", e.name);
}

fn check_dict(e: &Entry) {
    let id = call_ok(
        "getDictId_fromDict_nif",
        &[Term::binary(unhex(&e.dict_hex))],
    );
    assert_eq!(
        otp_render(&id),
        e.expected,
        "{}: getDictId_fromDict_nif",
        e.name
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn every_oracle_entry_matches_otp() {
    let oracle = load_oracle();
    assert_eq!(
        oracle.provenance.otp_version, "29.0.5",
        "the oracle was authored against a different OTP than this test expects"
    );
    assert!(!oracle.entries.is_empty(), "the oracle has no entries");

    for entry in &oracle.entries {
        match entry.kind.as_str() {
            "frame" => check_frame(entry),
            "parameter" => check_parameter(entry),
            "dict" => check_dict(entry),
            other => panic!("{}: unknown oracle kind {other:?}", entry.name),
        }
    }
}

#[test]
fn the_registry_carries_every_nifs_leaf_zstd_erl_declares() {
    // `zstd.erl`'s `-nifs([...])` attribute, line 225. A leaf missing here
    // would fall through to `erlang:nif_error(undef)` in OTP's own bytecode.
    let declared: &[(&str, u32)] = &[
        ("init_compress_nif", 0),
        ("load_compress_dictionary_nif", 2),
        ("ref_compress_dictionary_nif", 2),
        ("set_compress_parameter_nif", 3),
        ("get_compress_parameter_nif", 2),
        ("set_pledged_src_size_nif", 2),
        ("compress_stream_nif", 3),
        ("compress_reset_nif", 1),
        ("compress_close_nif", 1),
        ("init_decompress_nif", 0),
        ("load_decompress_dictionary_nif", 2),
        ("ref_decompress_dictionary_nif", 2),
        ("set_decompress_parameter_nif", 3),
        ("get_decompress_parameter_nif", 2),
        ("decompress_stream_nif", 3),
        ("decompress_reset_nif", 1),
        ("decompress_close_nif", 1),
        ("create_cdict_nif", 2),
        ("create_ddict_nif", 1),
        ("getDictId_fromCDict_nif", 1),
        ("getDictId_fromDDict_nif", 1),
        ("getDictId_fromDict_nif", 1),
        ("getDictId_fromFrame_nif", 1),
        ("get_frame_header_nif", 1),
    ];
    for (function, arity) in declared {
        let _ = registered(function, *arity);
    }
    assert_eq!(
        BIF_REGISTRY.len(),
        declared.len(),
        "the registry carries entries `zstd.erl` does not declare as NIFs"
    );
}

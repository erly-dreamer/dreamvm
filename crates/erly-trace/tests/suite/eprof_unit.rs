//! Unit tests for `erly_trace::eprof::parse`.
//!
//! Error-path coverage using hand-built strings (representative
//! diagnostics carry their line and detail), plus row-shape edge cases
//! (single-quoted atoms, Unicode function names, multi-process Procs,
//! Total mode, empty file, filtered-empty).

use erly_trace::eprof::{EprofError, EprofMode, parse};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Minimal valid Procs-mode block around a given data section.
/// `rows` may be empty (filtered-empty case).
fn make_procs_block(pid: &str, pct: &str, rows: &str, total_calls: u64, total_us: u64) -> String {
    let us_per = if total_calls == 0 {
        0.0
    } else {
        total_us as f64 / total_calls as f64
    };
    format!(
        "\n****** Process {pid}    -- {pct} % of profiled time *** \n\
         FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
         --------  -----  -------  ----  [----------]\n\
         {rows}\
         --------  -----  -------  ----  [----------]\n\
         Total:  {total_calls}  100.00%  {total_us}  [{us_per:.2}]\n"
    )
}

/// Minimal valid Total-mode block.
fn make_total_block(rows: &str, total_calls: u64, total_us: u64) -> String {
    let us_per = if total_calls == 0 {
        0.0
    } else {
        total_us as f64 / total_calls as f64
    };
    format!(
        "FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
         --------  -----  -------  ----  [----------]\n\
         {rows}\
         --------  -----  -------  ----  [----------]\n\
         Total:  {total_calls}  100.00%  {total_us}  [{us_per:.2}]\n"
    )
}

// ---------------------------------------------------------------------------
// Empty file
// ---------------------------------------------------------------------------

#[test]
fn empty_input_is_procs_with_no_processes() {
    let analysis = parse("").unwrap();
    assert_eq!(analysis.mode(), EprofMode::Procs);
    assert!(analysis.processes().is_empty());
    assert_eq!(analysis.totals(), (0, 0));
}

#[test]
fn whitespace_only_input_is_procs_with_no_processes() {
    let analysis = parse("   \n  \n").unwrap();
    assert_eq!(analysis.mode(), EprofMode::Procs);
    assert!(analysis.processes().is_empty());
}

// ---------------------------------------------------------------------------
// Procs mode: basic
// ---------------------------------------------------------------------------

#[test]
fn procs_single_process_basic_row() {
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "lists:sum/2  10001  12.98  486  [0.05]\n",
        10001,
        486,
    );
    let analysis = parse(&text).unwrap();
    assert_eq!(analysis.mode(), EprofMode::Procs);
    assert_eq!(analysis.processes().len(), 1);
    let proc = &analysis.processes()[0];
    let pid = proc.pid().unwrap();
    assert_eq!(pid.node_index, 0);
    assert_eq!(pid.id, 84);
    assert_eq!(pid.serial, 0);
    assert!((proc.pct_of_total().unwrap() - 100.00).abs() < 0.001);
    assert_eq!(proc.rows().len(), 1);
    let row = &proc.rows()[0];
    assert_eq!(row.mfa.module.as_str(), "lists");
    assert_eq!(row.mfa.function.as_str(), "sum");
    assert_eq!(row.mfa.arity, 2);
    assert_eq!(row.calls, 10001);
    assert!((row.pct - 12.98).abs() < 0.001);
    assert_eq!(row.time_us, 486);
    assert!((row.us_per_call - 0.05).abs() < 0.001);
    assert_eq!(proc.total().calls, 10001);
    assert_eq!(proc.total().time_us, 486);
}

// ---------------------------------------------------------------------------
// Procs mode: filtered-empty (two adjacent separator rows)
// ---------------------------------------------------------------------------

#[test]
fn procs_filtered_empty_no_data_rows() {
    let text = make_procs_block("<0.84.0>", "100.00", "", 185, 18);
    let analysis = parse(&text).unwrap();
    assert_eq!(analysis.mode(), EprofMode::Procs);
    let proc = &analysis.processes()[0];
    assert!(proc.rows().is_empty());
    assert_eq!(proc.total().calls, 185);
    assert_eq!(proc.total().time_us, 18);
}

// ---------------------------------------------------------------------------
// Procs mode: multi-process
// ---------------------------------------------------------------------------

#[test]
fn procs_multi_process() {
    let text = format!(
        "{}{}",
        make_procs_block(
            "<0.84.0>",
            "80.03",
            "lists:sum/2  5001  45.81  257  [0.05]\n",
            5001,
            257,
        ),
        make_procs_block(
            "<0.85.0>",
            "19.97",
            "lists:seq_loop/3  751  70.00  98  [0.13]\n",
            751,
            98,
        )
    );
    let analysis = parse(&text).unwrap();
    assert_eq!(analysis.processes().len(), 2);
    let p0 = &analysis.processes()[0];
    let p1 = &analysis.processes()[1];
    assert_eq!(p0.pid().unwrap().id, 84);
    assert_eq!(p1.pid().unwrap().id, 85);
    assert_eq!(p0.rows().len(), 1);
    assert_eq!(p1.rows().len(), 1);
    // Each block keeps its own row: the pid must be associated with the
    // data that followed its header, not the neighbouring block's.
    assert_eq!(p0.rows()[0].mfa.module.as_str(), "lists");
    assert_eq!(p0.rows()[0].mfa.function.as_str(), "sum");
    assert_eq!(p0.rows()[0].calls, 5001);
    assert_eq!(p1.rows()[0].mfa.function.as_str(), "seq_loop");
    assert_eq!(p1.rows()[0].calls, 751);
    assert_eq!(p0.total().calls, 5001);
    assert_eq!(p1.total().calls, 751);
    let (calls, time) = analysis.totals();
    assert_eq!(calls, 5001 + 751);
    assert_eq!(time, 257 + 98);
}

// ---------------------------------------------------------------------------
// Total mode
// ---------------------------------------------------------------------------

#[test]
fn total_mode_no_process_header() {
    let text = make_total_block("lists:sum/2  10001  12.98  486  [0.05]\n", 10001, 486);
    let analysis = parse(&text).unwrap();
    assert_eq!(analysis.mode(), EprofMode::Total);
    assert_eq!(analysis.processes().len(), 1);
    let proc = &analysis.processes()[0];
    assert!(proc.pid().is_none());
    assert!(proc.pct_of_total().is_none());
    assert_eq!(proc.rows().len(), 1);
    // The synthetic aggregate block carries the real row and footer.
    let row = &proc.rows()[0];
    assert_eq!(row.mfa.module.as_str(), "lists");
    assert_eq!(row.mfa.function.as_str(), "sum");
    assert_eq!(row.calls, 10001);
    assert_eq!(row.time_us, 486);
    assert_eq!(proc.total().calls, 10001);
    assert_eq!(proc.total().time_us, 486);
    assert_eq!(proc.total().us_per_call, 0.05);
}

// ---------------------------------------------------------------------------
// Single-quoted atoms in MFA
// ---------------------------------------------------------------------------

#[test]
fn backslash_escaped_single_quote_in_atom() {
    // An atom whose name contains a literal single-quote character is
    // formatted by OTP's ~w / ~tw as 'foo\'bar' (backslash-escape, per
    // io_lib:write_string/2's string_char/4 delimiter arm,
    // lib/stdlib/src/io_lib.erl:1170: string_char(_,Q,Q,Tail)->[$\\,Q|Tail]).
    // The parser must unescape \' -> ' after stripping the outer quotes.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "mymod:'foo\\'bar'/1  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "mymod");
    assert_eq!(row.mfa.function.as_str(), "foo'bar");
    assert_eq!(row.mfa.arity, 1);
}

#[test]
fn backslash_escaped_backslash_in_atom() {
    // An atom containing a literal backslash is formatted as 'foo\\bar'.
    // The parser must unescape \\ -> \ after stripping outer quotes.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "mymod:'foo\\\\bar'/1  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "mymod");
    assert_eq!(row.mfa.function.as_str(), "foo\\bar");
    assert_eq!(row.mfa.arity, 1);
}

#[test]
fn single_quoted_function_atom() {
    // erl_eval:'-expr/6-fun-3-'/1
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "erl_eval:'-expr/6-fun-3-'/1  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "erl_eval");
    assert_eq!(row.mfa.function.as_str(), "-expr/6-fun-3-");
    assert_eq!(row.mfa.arity, 1);
}

#[test]
fn single_quoted_operator_atom() {
    // erlang:'*'/2
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "erlang:'*'/2  1000  1.52  57  [0.06]\n",
        1000,
        57,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "erlang");
    assert_eq!(row.mfa.function.as_str(), "*");
    assert_eq!(row.mfa.arity, 2);
}

#[test]
fn long_internal_function_name() {
    // erl_eval:'-merge_bindings/4-fun-1-'/5
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "erl_eval:'-merge_bindings/4-fun-1-'/5  1000  2.96  111  [0.11]\n",
        1000,
        111,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.function.as_str(), "-merge_bindings/4-fun-1-");
    assert_eq!(row.mfa.arity, 5);
}

// ---------------------------------------------------------------------------
// Unicode function name
// ---------------------------------------------------------------------------

#[test]
fn unicode_function_name_roundtrips() {
    // Cyrillic function name: привет/0 (privet = hello in Russian).
    // In eprof output this appears as 'привет' (single-quoted because
    // its first character U+043F is above the Latin-1 range, outside
    // both initial ranges io_lib's quote_atom/2 accepts unquoted:
    // `a`-`z` and the Latin-1 `ß`-`ÿ` set, lib/stdlib/src/io_lib.erl
    // :979-990).
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "mymod:'\u{043F}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}'/0  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "mymod");
    assert_eq!(
        row.mfa.function.as_str(),
        "\u{043F}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}"
    );
    assert_eq!(row.mfa.arity, 0);
}

#[test]
fn unicode_module_atom_hex_escaped_roundtrips() {
    // Module atoms in eprof's `~w:~tw/~w` format string (lib/tools/src/
    // eprof.erl:779) route the module through `~w`, not `~tw`. For
    // codepoints >= 256, `~w`'s `unicode_as_latin1` emitter
    // (lib/stdlib/src/io_lib.erl:1180-1181) writes `\x{HEX}` escapes
    // rather than the raw UTF-8 bytes that `~tw` would emit. The parser
    // must decode `\x{HEX}` back to the original codepoint.
    //
    // This test exercises the module slot with the Cyrillic word
    // "\u{043F}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}" (privet, "hello")
    // as it would actually appear on disk, with each codepoint
    // backslash-x-brace-hex-escaped.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "'\\x{43F}\\x{440}\\x{438}\\x{432}\\x{435}\\x{442}':f/0  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(
        row.mfa.module.as_str(),
        "\u{043F}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}"
    );
    assert_eq!(row.mfa.function.as_str(), "f");
    assert_eq!(row.mfa.arity, 0);
}

#[test]
fn supplementary_plane_hex_escape_roundtrips() {
    // A codepoint above U+FFFF (five hex digits, four UTF-8 bytes):
    // U+1F600 is GRINNING FACE, and its `\x{1F600}` spelling decodes
    // back to the original scalar. Leading-zero-padded and short
    // spellings are covered by zero_padded_hex_escape_roundtrips and
    // the two-digit form below; this case pins the supplementary-plane
    // value itself.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "'\\x{1F600}':f/0  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "\u{1F600}");
    assert_eq!(row.mfa.function.as_str(), "f");
}

#[test]
fn zero_padded_hex_escape_roundtrips() {
    // Leading zeros never change the escape's value: OTP's scanner
    // collects every hex digit and validates the resulting integer
    // against the scalar range (erl_scan.erl scan_hex_end), so
    // `\x{000000041}` (nine digits, value 65) decodes exactly like
    // `\x{41}`. Validation is value-based, not spelling-width-based:
    // a digit-count guard would reject this spelling while accepting
    // the same value written shorter.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "'\\x{000000041}':f/0  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "A");
    assert_eq!(row.mfa.function.as_str(), "f");
}

#[test]
fn two_digit_hex_escape_roundtrips() {
    // The `\xHH` two-hex-digit form (lib/stdlib/src/erl_scan.erl:1740-1743)
    // decodes to a single byte 0-255. io_lib's `unicode_as_latin1`
    // emitter never produces this shape for `~w` atoms: it passes the
    // Latin-1 range (160-255) through verbatim, writes `\x{HEX}` only
    // for codepoints >= 256, gives named control characters letter
    // escapes, and uses octal `\NNN` only for the remaining control
    // characters below 160 (lib/stdlib/src/io_lib.erl:1170-1194). The
    // two-digit form is part of the canonical Erlang escape set the
    // scanner accepts, so the unescape routine handles it for
    // completeness.
    //
    // `\x41` is `A`.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "'\\x41':f/0  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "A");
}

#[test]
fn invalid_hex_escape_surfaces_typed_error() {
    // `\x{ZZZ}` is not valid hex; io_lib would never emit this shape, so
    // its presence indicates real corruption and the parser surfaces an
    // `InvalidMfa` rather than passing the malformed escape through.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "'\\x{ZZZ}':f/0  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    match parse(&text) {
        Err(EprofError::InvalidMfa { line, value }) => {
            assert_eq!(line, 5, "the MFA row occupies line 5");
            assert!(
                value.contains(r"\x{ZZZ}"),
                "diagnostic must carry the malformed escape: {value:?}"
            );
        }
        other => panic!("expected InvalidMfa, got {other:?}"),
    }
}

#[test]
fn out_of_range_hex_escape_surfaces_typed_error() {
    // Codepoints above U+10FFFF are not valid Unicode scalars.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "'\\x{12FFFFFF}':f/0  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    match parse(&text) {
        Err(EprofError::InvalidMfa { line, value }) => {
            assert_eq!(line, 5, "the MFA row occupies line 5");
            assert!(
                value.contains(r"\x{12FFFFFF}"),
                "diagnostic must carry the out-of-range escape: {value:?}"
            );
        }
        other => panic!("expected InvalidMfa, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// EprofPid::with_node
// ---------------------------------------------------------------------------

#[test]
fn eprofpid_with_node_builds_pid() {
    use erly_symbols::Atom;
    use erly_trace::eprof::EprofPid;
    let epid = EprofPid {
        node_index: 0,
        id: 84,
        serial: 0,
    };
    let node = Atom::from_utf8(b"nonode@nohost").unwrap();
    let pid = epid.with_node(node.clone());
    assert_eq!(pid.id(), 84);
    assert_eq!(pid.serial(), 0);
    assert_eq!(pid.node(), &node);
    assert_eq!(pid.creation(), 0);
}

#[test]
fn eprofpid_with_node_from_parsed_data() {
    // Parse a Procs block, extract the EprofPid from the parsed result, and
    // call with_node -- exercising the full path from raw text to Pid.
    let text = make_procs_block(
        "<0.91.0>",
        "100.00",
        "lists:sum/2  5  1.00  10  [2.00]\n",
        5,
        10,
    );
    let analysis = parse(&text).unwrap();
    let epid = analysis.processes()[0]
        .pid()
        .expect("expected pid in Procs mode");
    assert_eq!(epid.node_index, 0);
    assert_eq!(epid.id, 91);
    assert_eq!(epid.serial, 0);
    use erly_symbols::Atom;
    let node = Atom::from_utf8(b"nonode@nohost").unwrap();
    let pid = epid.with_node(node.clone());
    assert_eq!(pid.id(), 91);
    assert_eq!(pid.serial(), 0);
    assert_eq!(pid.node(), &node);
    assert_eq!(pid.creation(), 0);
}

// ---------------------------------------------------------------------------
// Error variants
// ---------------------------------------------------------------------------

#[test]
fn io_error_for_missing_file() {
    // A member of a fresh temp directory is test-owned and certainly
    // absent, unlike a fixed absolute path outside the workspace.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("erly-eprof-missing-fixture.log");
    let err = erly_trace::eprof::open(&path).expect_err("expected Io error for missing file");
    match err {
        EprofError::Io { path: p, source } => {
            assert_eq!(p, path);
            assert_eq!(
                source.kind(),
                std::io::ErrorKind::NotFound,
                "expected NotFound, got {source}"
            );
        }
        other => panic!("expected Io, got {other:?}"),
    }
}

#[test]
fn malformed_unknown_header() {
    let err = parse("not-a-valid-eprof-line\n").expect_err("expected Malformed");
    match err {
        EprofError::Malformed { line, detail } => {
            assert_eq!(line, 1, "unrecognised header is the first line: {detail}");
            assert!(
                detail.contains("expected `****** Process` or `FUNCTION` header"),
                "got {detail}"
            );
        }
        other => panic!("expected Malformed, got {other:?}"),
    }
}

#[test]
fn block_after_process_header_without_column_header_reports_header_line() {
    // A process header followed by end of input: the empty-block
    // diagnostic must point at the process header line (2), not at an
    // arbitrary line 1.
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n";
    let err = parse(text).expect_err("expected Malformed");
    match err {
        EprofError::Malformed { line, detail } => {
            assert_eq!(
                line, 2,
                "diagnostic must carry the process-header line: {detail}"
            );
            assert!(detail.contains("column header"), "got {detail}");
        }
        other => panic!("expected Malformed, got {other:?}"),
    }
}

#[test]
fn malformed_missing_column_header() {
    // Procs block with no column header (goes straight to separator at
    // line 3). The diagnostic names the stage and the offending line.
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                --------  -----  -------  ----  [----------]\n";
    let err = parse(text).expect_err("expected Malformed");
    match err {
        EprofError::Malformed { line, detail } => {
            assert_eq!(line, 3, "the separator occupies line 3: {detail}");
            assert!(detail.contains("column header"), "got {detail}");
        }
        other => panic!("expected Malformed, got {other:?}"),
    }
}

#[test]
fn malformed_missing_total_row() {
    // Valid up to the bottom separator (line 5) but no Total row: the
    // diagnostic points at the bottom separator as the preceding
    // context.
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
                --------  -----  -------  ----  [----------]\n\
                --------  -----  -------  ----  [----------]\n";
    let err = parse(text).expect_err("expected Malformed");
    match err {
        EprofError::Malformed { line, detail } => {
            assert_eq!(
                line, 5,
                "the bottom separator is the context line: {detail}"
            );
            assert!(detail.contains("Total row"), "got {detail}");
        }
        other => panic!("expected Malformed, got {other:?}"),
    }
}

#[test]
fn malformed_missing_bottom_separator() {
    // Valid header and data (through line 5) but no bottom separator
    // and no Total row.
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
                --------  -----  -------  ----  [----------]\n\
                lists:sum/2  10001  12.98  486  [0.05]\n";
    let err = parse(text).expect_err("expected Malformed");
    match err {
        EprofError::Malformed { line, detail } => {
            assert_eq!(
                line, 5,
                "the last consumed data row is the context: {detail}"
            );
            assert!(detail.contains("bottom separator"), "got {detail}");
        }
        other => panic!("expected Malformed, got {other:?}"),
    }
}

#[test]
fn malformed_total_row_missing_pct_marker() {
    // Total row whose pct slot holds the right number but is missing
    // the literal `100.00%` marker.
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
                --------  -----  -------  ----  [----------]\n\
                --------  -----  -------  ----  [----------]\n\
                Total:  185  100.00  18  [0.10]\n";
    let err = parse(text).expect_err("expected Malformed");
    match err {
        EprofError::Malformed { line, detail } => {
            assert_eq!(line, 6, "the Total row occupies line 6: {detail}");
            assert!(detail.contains("pct slot"), "got {detail}");
        }
        other => panic!("expected Malformed, got {other:?}"),
    }
}

#[test]
fn malformed_total_row_wrong_pct_value() {
    // Marker present but the pct slot is not the literal `100.00%`
    // eprof always writes (eprof.erl format/2).
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
                --------  -----  -------  ----  [----------]\n\
                --------  -----  -------  ----  [----------]\n\
                Total:  185  99.00%  18  [0.10]\n";
    let err = parse(text).expect_err("expected Malformed");
    assert!(
        matches!(err, EprofError::Malformed { .. }),
        "expected Malformed (Total row pct slot not `100.00%`), got {err:?}"
    );
}

#[test]
fn invalid_mfa_no_colon() {
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "noconocoion  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let err = parse(&text).expect_err("expected InvalidMfa");
    assert!(
        matches!(err, EprofError::InvalidMfa { .. }),
        "expected InvalidMfa, got {err:?}"
    );
}

#[test]
fn invalid_mfa_no_slash() {
    let text = make_procs_block("<0.84.0>", "100.00", "m:f  1  0.00  0  [0.00]\n", 1, 0);
    let err = parse(&text).expect_err("expected InvalidMfa");
    assert!(
        matches!(err, EprofError::InvalidMfa { .. }),
        "expected InvalidMfa, got {err:?}"
    );
}

#[test]
fn invalid_pid_format() {
    // A recognizable process header routes its pid token to the pid
    // parser, so a non-`<N.N.N>` pid is specifically InvalidPid.
    let text = "\n****** Process notapid    -- 100.00 % of profiled time *** \n";
    let err = parse(text).expect_err("expected InvalidPid");
    match err {
        EprofError::InvalidPid { value, .. } => assert_eq!(value, "notapid"),
        other => panic!("expected InvalidPid, got {other:?}"),
    }
}

#[test]
fn invalid_number_in_calls_column() {
    // `nan` is not a valid integer calls count.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "lists:sum/2  nan  0.00  0  [0.00]\n",
        1,
        0,
    );
    let err = parse(&text).expect_err("expected InvalidNumber");
    assert!(
        matches!(
            err,
            EprofError::InvalidNumber {
                column: "calls",
                ..
            }
        ),
        "expected InvalidNumber(calls), got {err:?}"
    );
}

#[test]
fn invalid_number_in_time_column() {
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "lists:sum/2  1  0.00  bad  [0.00]\n",
        1,
        0,
    );
    let err = parse(&text).expect_err("expected InvalidNumber");
    assert!(
        matches!(
            err,
            EprofError::InvalidNumber {
                column: "time_us",
                ..
            }
        ),
        "expected InvalidNumber(time_us), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Negative number handling: floats accepted, integers rejected
// ---------------------------------------------------------------------------

#[test]
fn negative_float_pct_accepted() {
    // Negative pct is not eprof-real but the parser accepts it for float columns.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "lists:sum/2  10  -0.01  1  [0.10]\n",
        10,
        1,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(
        row.pct, -0.01,
        "expected the fixture's -0.01 decoded exactly, got {}",
        row.pct
    );
}

#[test]
fn negative_integer_calls_rejected() {
    // `-1` cannot parse as u64; parser must return InvalidNumber for calls.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "lists:sum/2  -1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let err = parse(&text).expect_err("expected InvalidNumber for negative calls");
    assert!(
        matches!(
            err,
            EprofError::InvalidNumber {
                column: "calls",
                ..
            }
        ),
        "expected InvalidNumber(calls), got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Very wide MFA (still one token, just longer)
// ---------------------------------------------------------------------------

#[test]
fn very_wide_mfa_parses() {
    // A plausible long generated function name.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "erl_eval:'-very_deeply_nested_function/10-fun-99-'/3  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "erl_eval");
    assert_eq!(
        row.mfa.function.as_str(),
        "-very_deeply_nested_function/10-fun-99-"
    );
    assert_eq!(row.mfa.arity, 3);
}

// ---------------------------------------------------------------------------
// Zero-time rows
// ---------------------------------------------------------------------------

#[test]
fn zero_time_row() {
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "lists:seq/2  2  0.00  0  [0.00]\n",
        2,
        0,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.time_us, 0);
    assert!((row.us_per_call - 0.00).abs() < 0.001);
}

// ---------------------------------------------------------------------------
// Mfa Display (canonical Mfa via ADR 0019; to_mfa_string replaced by
// to_string / Display).
// ---------------------------------------------------------------------------

#[test]
fn mfa_display_on_parsed_row() {
    // The canonical `module:function/arity` display, checked on an Mfa
    // obtained through the eprof parser rather than a hand-built value.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "lists:sum/2  5  1.00  10  [2.00]\n",
        1,
        0,
    );
    let analysis = parse(&text).unwrap();
    let mfa = &analysis.processes()[0].rows()[0].mfa;
    assert_eq!(mfa.to_string(), "lists:sum/2");
}

// ---------------------------------------------------------------------------
// Quoted atoms with ordinary spaces are stock eprof output
// ---------------------------------------------------------------------------

#[test]
fn quoted_atom_mfa_with_spaces_parses() {
    // io_lib prints atoms that need quoting in single quotes and preserves
    // their content, so `~w:~tw/~w` emits `'my func':'f x'/0` for such
    // atoms; confirmed against OTP 29.1.2 eprof output.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "'my func':'f x'/0  100  12.98  486  [4.86]\n",
        100,
        486,
    );
    let analysis = parse(&text).unwrap();
    let row = &analysis.processes()[0].rows()[0];
    assert_eq!(row.mfa.module.as_str(), "my func");
    assert_eq!(row.mfa.function.as_str(), "f x");
    assert_eq!(row.mfa.arity, 0);
    assert_eq!(row.calls, 100);
    assert_eq!(row.time_us, 486);
    assert_eq!(row.us_per_call, 4.86);
}

#[test]
fn bare_atom_mfa_with_internal_whitespace_is_rejected() {
    // io_lib never prints a bare atom containing whitespace: atoms that
    // need quoting are printed quoted. A bare multi-token MFA column is
    // therefore not stock output.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "my func:f/0  1  0.00  0  [0.00]\n",
        1,
        0,
    );
    let err = parse(&text).expect_err("bare atoms never contain whitespace");
    assert!(
        matches!(err, EprofError::InvalidMfa { .. }),
        "expected InvalidMfa, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Row and report completeness
// ---------------------------------------------------------------------------

#[test]
fn data_row_text_after_bracket_is_rejected() {
    // Stock rows end the final bracketed column before the newline
    // (eprof.erl format/2); trailing content is a corrupt row.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "lists:sum/2  10001  12.98  486  [0.05] garbage\n",
        10001,
        486,
    );
    let err = parse(&text).expect_err("expected Malformed for text after the timing bracket");
    assert!(matches!(err, EprofError::Malformed { .. }), "got {err:?}");
}

#[test]
fn data_row_trailing_whitespace_after_bracket_parses() {
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "lists:sum/2  10001  12.98  486  [0.05]   \n",
        10001,
        486,
    );
    let analysis = parse(&text).unwrap();
    assert_eq!(analysis.processes()[0].rows()[0].us_per_call, 0.05);
}

#[test]
fn total_row_text_after_bracket_is_rejected() {
    let text = String::from(
        "FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
         --------  -----  -------  ----  [----------]\n\
         lists:sum/2  1  0.00  0  [0.00]\n\
         --------  -----  -------  ----  [----------]\n\
         Total:  1  100.00%  0  [0.00] junk\n",
    );
    let err = parse(&text).expect_err("expected Malformed for text after the Total bracket");
    assert!(matches!(err, EprofError::Malformed { .. }), "got {err:?}");
}

#[test]
fn total_mode_nonblank_suffix_is_rejected() {
    // A stock `eprof:analyze(total)` report ends at the Total row; a later
    // nonblank line means the input is not a single total report.
    let mut text = make_total_block("lists:sum/2  1  0.00  0  [0.00]\n", 1, 0);
    text.push_str("\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n");
    let err = parse(&text).expect_err("expected Malformed for a nonblank suffix");
    assert!(matches!(err, EprofError::Malformed { .. }), "got {err:?}");
}

#[test]
fn total_mode_blank_suffix_parses() {
    let mut text = make_total_block("lists:sum/2  1  0.00  0  [0.00]\n", 1, 0);
    text.push_str("\n\n   \n");
    let analysis = parse(&text).unwrap();
    assert_eq!(analysis.mode(), EprofMode::Total);
    assert_eq!(analysis.totals(), (1, 0));
}

// ---------------------------------------------------------------------------
// Process header completeness
// ---------------------------------------------------------------------------

#[test]
fn process_header_with_unrelated_trailing_text_is_rejected() {
    // OTP writes the fixed phrase `-- <pct> % of profiled time *** `
    // (eprof.erl analyze/4); other endings are not stock output.
    let text = String::from(
        "\n****** Process <0.84.0>    -- 100.00 % of wall time *** \n\
         FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
         --------  -----  -------  ----  [----------]\n\
         --------  -----  -------  ----  [----------]\n\
         Total:  0  100.00%  0  [0.00]\n",
    );
    let err = parse(&text).expect_err("expected Malformed for a foreign header phrase");
    assert!(matches!(err, EprofError::Malformed { .. }), "got {err:?}");
}

// ---------------------------------------------------------------------------
// Block framing
// ---------------------------------------------------------------------------

#[test]
fn separator_line_with_foreign_content_is_rejected() {
    // OTP separators are dash-runs per column with the bracketed last
    // column (eprof.erl print_bp_mfa/4); anything else in a separator
    // position is not stock output.
    let text = String::from(
        "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
         FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
         --------  -----  oops  ----  [----------]\n\
         lists:sum/2  1  0.00  0  [0.00]\n\
         --------  -----  -------  ----  [----------]\n\
         Total:  1  100.00%  0  [0.00]\n",
    );
    let err = parse(&text).expect_err("expected Malformed for a foreign separator");
    assert!(matches!(err, EprofError::Malformed { .. }), "got {err:?}");
}

#[test]
fn header_missing_column_labels_is_rejected() {
    let text = String::from(
        "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
         FUNCTION  SOMETHING\n\
         --------  -----  -------  ----  [----------]\n\
         --------  -----  -------  ----  [----------]\n\
         Total:  0  100.00%  0  [0.00]\n",
    );
    let err = parse(&text).expect_err("expected Malformed for foreign column labels");
    assert!(matches!(err, EprofError::Malformed { .. }), "got {err:?}");
}

#[test]
fn wide_columns_with_padded_labels_parse() {
    // Producer-dependent widths: right-justified labels pad the header
    // when the data columns are wider (unicode-module fixture shape).
    let text = String::from(
        "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
         FUNCTION                                              CALLS        %  TIME  [uS / CALLS]\n\
         ----------------------------------------------------  -----  -------  ----  [----------]\n\
         'my func':'f x'/0                                       100  100.00  486  [      4.86]\n\
         ----------------------------------------------------  -----  -------  ----  [----------]\n\
         Total:                                                  100  100.00%  486  [      4.86]\n",
    );
    let analysis = parse(&text).unwrap();
    assert_eq!(
        analysis.processes()[0].rows()[0].mfa.function.as_str(),
        "f x"
    );
    assert_eq!(analysis.totals(), (100, 486));
}

#[test]
fn footer_average_is_read_from_the_total_row_independently() {
    // The row's `[...]` column and the Total row's `[...]` column are
    // separate parses (eprof.erl format/2 writes both); a footer value
    // that differs from the row value must surface in `total()`, not
    // leak from the data row.
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
                --------  -----  -------  ----  [----------]\n\
                lists:sum/2  10001  12.98  486  [0.05]\n\
                --------  -----  -------  ----  [----------]\n\
                Total:  10001  100.00%  486  [0.09]\n";
    let analysis = parse(text).unwrap();
    let proc = &analysis.processes()[0];
    assert_eq!(proc.rows()[0].us_per_call, 0.05);
    assert_eq!(proc.total().us_per_call, 0.09);
}

// ---------------------------------------------------------------------------
// totals: width-safe accumulation
// ---------------------------------------------------------------------------

#[test]
fn totals_accumulate_without_overflow_panic() {
    // Two per-process totals that individually fit but whose sum exceeds
    // u64::MAX saturate instead of panicking (or wrapping in release).
    let big = u64::MAX;
    let total = |calls: u64, time_us: u64| erly_trace::eprof::EprofTotalRow {
        calls,
        time_us,
        us_per_call: 0.0,
    };
    let analysis = erly_trace::eprof::EprofAnalysis::new(
        EprofMode::Procs,
        vec![
            erly_trace::eprof::EprofProcess::new(None, None, vec![], total(big, big)),
            erly_trace::eprof::EprofProcess::new(None, None, vec![], total(big, big)),
        ],
    );
    assert_eq!(analysis.totals(), (big, big));
}

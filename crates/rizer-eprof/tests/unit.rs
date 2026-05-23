//! Unit tests for `rizer_eprof::parse`.
//!
//! Per-error-variant coverage using hand-built strings; per-row-shape
//! edge cases (single-quoted atoms, Unicode function names, multi-process
//! Procs, Total mode, empty file, filtered-empty).

use rizer_eprof::{EprofError, EprofMode, parse};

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
}

// ---------------------------------------------------------------------------
// Single-quoted atoms in MFA
// ---------------------------------------------------------------------------

#[test]
fn backslash_escaped_single_quote_in_atom() {
    // An atom whose name contains a literal single-quote character is
    // formatted by OTP's ~w / ~tw as 'foo\'bar' (backslash-escape, per
    // io_lib:write_string/2 line 1167: string_char(_,Q,Q,Tail)->[$\\,Q|Tail]).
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
    // In eprof output this would appear as 'привет' (single-quoted
    // because it starts with a non-ASCII uppercase letter).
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
    // (lib/stdlib/src/io_lib.erl:1175-1178) writes `\x{HEX}` escapes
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
    // High codepoint above U+FFFF (4-byte UTF-8) to confirm `\x{HEX}`
    // decoding is hex-length agnostic. U+1F600 is GRINNING FACE.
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
fn two_digit_hex_escape_roundtrips() {
    // The `\xHH` two-hex-digit form (lib/stdlib/src/erl_scan.erl:1740-1743)
    // decodes to a single byte 0-255. io_lib's `unicode_as_latin1` emitter
    // does not produce this shape for `~w` atoms (it uses `\x{HEX}` for
    // C >= $\377 and octal `\NNN` for $\177 < C < $\377), but it is part
    // of the canonical Erlang escape set the scanner accepts, so the
    // unescape routine handles it for completeness.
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
        Err(EprofError::InvalidMfa { .. }) => {}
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
        Err(EprofError::InvalidMfa { .. }) => {}
        other => panic!("expected InvalidMfa, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// EprofPid::with_node
// ---------------------------------------------------------------------------

#[test]
fn eprofpid_with_node_builds_pid() {
    use rizer_eprof::EprofPid;
    use rizer_symbols::Atom;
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
    use rizer_symbols::Atom;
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
    use std::path::PathBuf;
    let path = PathBuf::from("/nonexistent/rizer-eprof-missing-fixture.log");
    let err = rizer_eprof::open(&path).expect_err("expected Io error for missing file");
    match err {
        EprofError::Io { path: p, .. } => assert_eq!(p, path),
        other => panic!("expected Io, got {other:?}"),
    }
}

#[test]
fn malformed_unknown_header() {
    let err = parse("not-a-valid-eprof-line\n").expect_err("expected Malformed");
    assert!(
        matches!(err, EprofError::Malformed { .. }),
        "expected Malformed, got {err:?}"
    );
}

#[test]
fn malformed_missing_column_header() {
    // Procs block with no column header (goes straight to separator).
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                --------  -----  -------  ----  [----------]\n";
    let err = parse(text).expect_err("expected Malformed");
    assert!(
        matches!(err, EprofError::Malformed { .. }),
        "expected Malformed, got {err:?}"
    );
}

#[test]
fn malformed_missing_total_row() {
    // Valid up to the bottom separator but no Total row.
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
                --------  -----  -------  ----  [----------]\n\
                --------  -----  -------  ----  [----------]\n";
    let err = parse(text).expect_err("expected Malformed");
    assert!(
        matches!(err, EprofError::Malformed { .. }),
        "expected Malformed, got {err:?}"
    );
}

#[test]
fn malformed_missing_bottom_separator() {
    // Valid header and data but no bottom separator and no Total row.
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
                --------  -----  -------  ----  [----------]\n\
                lists:sum/2  10001  12.98  486  [0.05]\n";
    let err = parse(text).expect_err("expected Malformed");
    assert!(
        matches!(err, EprofError::Malformed { .. }),
        "expected Malformed, got {err:?}"
    );
}

#[test]
fn malformed_total_row_missing_pct_marker() {
    // Total row with a pct slot that is not the literal `100.00%`.
    let text = "\n****** Process <0.84.0>    -- 100.00 % of profiled time *** \n\
                FUNCTION  CALLS        %  TIME  [uS / CALLS]\n\
                --------  -----  -------  ----  [----------]\n\
                --------  -----  -------  ----  [----------]\n\
                Total:  185  99.00  18  [0.10]\n";
    let err = parse(text).expect_err("expected Malformed");
    assert!(
        matches!(err, EprofError::Malformed { .. }),
        "expected Malformed (Total row pct slot not `100.00%`), got {err:?}"
    );
}

#[test]
fn invalid_mfa_with_internal_whitespace() {
    // Real eprof never emits this, but the tail-anchored row split would
    // otherwise silently merge `'foo bar'` -> `'foobar'`. The parser
    // surfaces it as InvalidMfa.
    let text = make_procs_block(
        "<0.84.0>",
        "100.00",
        "module:'foo bar'/0  1  0.00  0  [0.00]\n",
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
    let text = "\n****** Process notapid    -- 100.00 % of profiled time *** \n";
    let err = parse(text).expect_err("expected error");
    // Either InvalidPid or Malformed (header can't be parsed).
    assert!(
        matches!(
            err,
            EprofError::InvalidPid { .. } | EprofError::Malformed { .. }
        ),
        "expected InvalidPid or Malformed, got {err:?}"
    );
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
    assert!(row.pct < 0.0, "expected negative pct, got {}", row.pct);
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
// EprofMfa Display (canonical Mfa via ADR 0019; to_mfa_string replaced by
// to_string / Display).
// ---------------------------------------------------------------------------

#[test]
fn mfa_to_string() {
    use rizer_eprof::EprofMfa;
    use rizer_symbols::Atom;
    let mfa = EprofMfa {
        module: Atom::from_utf8(b"lists").unwrap(),
        function: Atom::from_utf8(b"sum").unwrap(),
        arity: 2,
    };
    assert_eq!(mfa.to_string(), "lists:sum/2");
}

//! Tests for Phase 2 features: recursion & subroutines, backtracking control verbs
//! & scoping, script runs, verb-form/non-atomic assertions, `(*scan_substring:...)`,
//! extended character classes `(?[...])`, and the `ERLYRE01` binary IR codec.

use erly_pcre2::{
    Bsr, Code, CompileOptions, Limits, MatchError, MatchOptions, MatchState, Newline, Step,
};

type RunResult = Result<Option<(Vec<Option<(usize, usize)>>, Option<Vec<u8>>)>, MatchError>;

fn run(pat: &[u8], sub: &[u8], copts: CompileOptions, budget: u32) -> RunResult {
    let code = Code::compile(pat, copts, Newline::Lf, Bsr::Unicode)
        .unwrap_or_else(|e| panic!("compile `{}` failed: {e}", String::from_utf8_lossy(pat)));
    run_code(&code, sub, budget)
}

fn run_code(code: &Code, sub: &[u8], budget: u32) -> RunResult {
    let mut state = MatchState::new(code.capture_count() + 1);
    state.reset(code, 0, MatchOptions::EMPTY, Limits::default());
    loop {
        match state.step(code, sub, budget) {
            Step::Match { .. } => {
                let caps = state.captures().as_slice()[..=code.capture_count() as usize].to_vec();
                let mark = state.captures().mark().map(|m| m.to_vec());
                assert_eq!(state.mark(), state.captures().mark());
                return Ok(Some((caps, mark)));
            }
            Step::NoMatch { .. } => return Ok(None),
            Step::Yielded { .. } => continue,
            Step::Error(err, _) => return Err(err),
        }
    }
}

fn run_mark_on_nomatch(pat: &[u8], sub: &[u8], copts: CompileOptions) -> Option<Vec<u8>> {
    let code = Code::compile(pat, copts, Newline::Lf, Bsr::Unicode).expect("compile");
    let mut state = MatchState::new(code.capture_count() + 1);
    state.reset(&code, 0, MatchOptions::EMPTY, Limits::default());
    loop {
        match state.step(&code, sub, 10_000) {
            Step::NoMatch { .. } => return state.mark().map(|m| m.to_vec()),
            Step::Yielded { .. } => continue,
            other => panic!("expected NoMatch, got {other:?}"),
        }
    }
}

#[test]
fn recursion_subroutines_define_and_capture_restore() {
    // Balanced parentheses via (?R) and (?0)
    assert_eq!(
        run(
            br"\((?:[^()]|(?R))*\)",
            b"(a(b)c)",
            CompileOptions::EMPTY,
            1000
        ),
        Ok(Some((vec![Some((0, 7))], None)))
    );
    assert_eq!(
        run(
            br"\((?:[^()]|(?0))*\)",
            b"x((1)(2))y",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((1, 9))], None)))
    );

    // Subroutine call restores outer capture groups upon return (matching OTP 29.1.2)
    assert_eq!(
        run(
            br"(?<w>[a-z]+)-(?&w)",
            b"abc-def",
            CompileOptions::EMPTY,
            100
        ),
        Ok(Some((vec![Some((0, 7)), Some((0, 3))], None)))
    );
    assert_eq!(
        run(
            br"(?<w>[a-z]+)-(?P>w)",
            b"abc-def",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((0, 7)), Some((0, 3))], None)))
    );
    assert_eq!(
        run(
            br"(?<w>[a-z]+)-\g<w>-\g'w'",
            b"aa-bb-cc",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((0, 8)), Some((0, 2))], None)))
    );

    // Recursive capture preserves outer group's span
    assert_eq!(
        run(br"(a(?1)?b)", b"aabb", CompileOptions::EMPTY, 1),
        Ok(Some((vec![Some((0, 4)), Some((0, 4))], None)))
    );

    // Relative subroutine calls (?+1), (?-1), \g<+1>, \g<-1>
    assert_eq!(
        run(
            br"(?+1)-([0-9]+)-(?-1)",
            b"12-34-56",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((0, 8)), Some((3, 5))], None)))
    );
    assert_eq!(
        run(
            br"\g<+1>-([0-9]+)-\g<-1>",
            b"12-34-56",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((0, 8)), Some((3, 5))], None)))
    );

    // (?(DEFINE)...) library subpatterns
    assert_eq!(
        run(
            br"(?(DEFINE)(?<d>\d+))(?&d)-(?&d)",
            b"123-456",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((0, 7)), None], None)))
    );

    // (?(R)...), (?(R1)...), (?(R&name)...)
    assert_eq!(
        run(br"(?<p>a(?(R)x|(?&p)y))", b"aaxy", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 4)), Some((0, 4))], None)))
    );
    assert_eq!(
        run(
            br"(?<p>a(?(R&p)x|(?&p)y))",
            b"aaxy",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((0, 4)), Some((0, 4))], None)))
    );
    assert_eq!(
        run(br"(a(?(R1)x|(?1)y))", b"aaxy", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 4)), Some((0, 4))], None)))
    );

    // (?(VERSION>=10.47)...) and (?(VERSION=10.47)...)
    assert_eq!(
        run(
            br"(?(VERSION>=10.47)yes|no)",
            b"yes",
            CompileOptions::EMPTY,
            100
        ),
        Ok(Some((vec![Some((0, 3))], None)))
    );
    assert_eq!(
        run(
            br"(?(VERSION>=10.48)yes|no)",
            b"no",
            CompileOptions::EMPTY,
            100
        ),
        Ok(Some((vec![Some((0, 2))], None)))
    );
    assert_eq!(
        run(
            br"(?(VERSION=10.47)yes|no)",
            b"yes",
            CompileOptions::EMPTY,
            100
        ),
        Ok(Some((vec![Some((0, 3))], None)))
    );

    // Zero-consumption recursion loop detection returns MatchError::RecurseLoop
    assert_eq!(
        run(br"(?R)", b"a", CompileOptions::EMPTY, 100),
        Err(MatchError::RecurseLoop)
    );
    assert_eq!(
        run(br"((?1))", b"a", CompileOptions::EMPTY, 100),
        Err(MatchError::RecurseLoop)
    );
}

#[test]
fn backtracking_control_verbs_marks_and_scoping() {
    // (*ACCEPT) at top level vs inside subroutine
    assert_eq!(
        run(br"a(*ACCEPT)b", b"abc", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(
        run(
            br"(?(DEFINE)(a(*ACCEPT)x))(?1)b",
            b"ab",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((0, 2)), None], None)))
    );

    // (*FAIL) / (*F)
    assert_eq!(
        run(br"a(*FAIL)|a", b"a", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(run(br"a(*F)", b"a", CompileOptions::EMPTY, 7), Ok(None));

    // (*MARK:name) / (*:name) on match and on nomatch
    assert_eq!(
        run(br"(*MARK:ok)ab", b"ab", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 2))], Some(b"ok".to_vec()))))
    );
    assert_eq!(
        run(br"(*:short)ab", b"ab", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 2))], Some(b"short".to_vec()))))
    );
    assert_eq!(
        run_mark_on_nomatch(br"(*MARK:seen)a(*FAIL)", b"a", CompileOptions::EMPTY),
        Some(b"seen".to_vec())
    );
    assert_eq!(
        run_mark_on_nomatch(br"a(*PRUNE:pruned)c", b"ab", CompileOptions::EMPTY),
        Some(b"pruned".to_vec())
    );

    // (*PRUNE)
    assert_eq!(
        run(br"a(*PRUNE)c|ab", b"ab", CompileOptions::EMPTY, 7),
        Ok(None)
    );
    assert_eq!(
        run(br"a(*PRUNE)c|ab", b"aab", CompileOptions::EMPTY, 7),
        Ok(None)
    );
    // (*PRUNE) propagates out of positive assertions, cancels negative assertions,
    // and does not escape subroutines (verified against OTP 29.1.2 / PCRE2 10.47).
    assert_eq!(
        run(br"(?=a(*PRUNE)c)ab|ab", b"ab", CompileOptions::EMPTY, 7),
        Ok(None)
    );
    assert_eq!(
        run(br"(?!a(*PRUNE)c|ab)ab", b"ab", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 2))], None)))
    );
    assert_eq!(
        run(
            br"(?(DEFINE)(a(*PRUNE)c))(?1)ab|ab",
            b"ab",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((0, 2)), None], None)))
    );

    // (*SKIP) and (*SKIP:name)
    assert_eq!(
        run(br"a+(*SKIP)c|b", b"aaab", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((3, 4))], None)))
    );
    assert_eq!(
        run(
            br"a(*:m)a+(*SKIP:m)c|a+b",
            b"aaab",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((2, 4))], None)))
    );

    // (*THEN) skips current branch backtracking and jumps to next alt branch
    assert_eq!(
        run(br"(a(*THEN)c|ab)", b"ab", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 2)), Some((0, 2))], None)))
    );
    assert_eq!(
        run(br"(a+(*THEN)c|a+b)", b"aab", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 3)), Some((0, 3))], None)))
    );
    assert_eq!(
        run(br"(?:(a(*THEN)b|ax)y|ac)", b"ac", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 2)), None], None)))
    );

    // (*COMMIT): propagates out of positive assertion, cancels negative assertion,
    // and respects NO_START_OPTIMIZE (matching OTP 29.1.2)
    assert_eq!(
        run(br"(?=a(*COMMIT)c)|ab", b"aab", CompileOptions::EMPTY, 7),
        Ok(None)
    );
    assert_eq!(
        run(br"(?!a(*COMMIT)c)a", b"aab", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(
        run(br"(*COMMIT)a", b"ba", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((1, 2))], None)))
    );
    assert_eq!(
        run(
            br"(*NO_START_OPT)(*COMMIT)a",
            b"ba",
            CompileOptions::EMPTY,
            7
        ),
        Ok(None)
    );
}

#[test]
fn script_runs_verb_assertions_non_atomic_lookarounds_and_scan_substring() {
    // Script runs: Latin + Cyrillic fails and backtracks in (*sr:...), commits in (*asr:...)
    let lat_cyr = "a\u{0430}".as_bytes();
    assert_eq!(
        run(br"(*sr:.+)", lat_cyr, CompileOptions::UTF, 7),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(
        run(br"(*asr:.+)", lat_cyr, CompileOptions::UTF, 7),
        Ok(Some((vec![Some((1, 3))], None)))
    );

    // Japanese Han + Hiragana + Katakana allowed; Hiragana + Hangul rejected
    let jp = "\u{6F22}\u{3042}\u{30A2}".as_bytes();
    assert_eq!(
        run(br"(*script_run:.+)", jp, CompileOptions::UTF, 7),
        Ok(Some((vec![Some((0, jp.len()))], None)))
    );
    let hira_hang = "\u{3042}\u{AC00}".as_bytes();
    assert_eq!(
        run(br"(*sr:.+)", hira_hang, CompileOptions::UTF, 7),
        Ok(Some((vec![Some((0, 3))], None)))
    );
    // Mixed decimal digit sets rejected inside script run
    let mixed_digits = "1\u{0661}".as_bytes();
    assert_eq!(
        run(br"(*sr:.+)", mixed_digits, CompileOptions::UTF, 7),
        Ok(Some((vec![Some((0, 1))], None)))
    );

    // Non-atomic positive lookahead `(?*...)` / `(*napla:...)` backtracks into assertion
    assert_eq!(
        run(br"(?*(a+))\1\1b", b"aab", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 3)), Some((0, 1))], None)))
    );
    assert_eq!(
        run(br"(*napla:(a+))\1\1b", b"aab", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((0, 3)), Some((0, 1))], None)))
    );
    // Atomic `(*pla:...)` does NOT backtrack into assertion
    assert_eq!(
        run(br"(*pla:(a+))\1\1b", b"aab", CompileOptions::EMPTY, 7),
        Ok(None)
    );
    // Verb-form lookbehind & atomic
    assert_eq!(
        run(br"(*plb:foo)bar", b"foobar", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((3, 6))], None)))
    );
    assert_eq!(
        run(br"(*nlb:x)bar", b"foobar", CompileOptions::EMPTY, 7),
        Ok(Some((vec![Some((3, 6))], None)))
    );
    assert_eq!(
        run(br"(*atomic:a+)a", b"aaa", CompileOptions::EMPTY, 7),
        Ok(None)
    );

    // (*scan_substring:(1)...)
    assert_eq!(
        run(
            br"(\w+)(*scan_substring:(1)^123$)",
            b"123y",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((0, 3)), Some((0, 3))], None)))
    );
    assert_eq!(
        run(
            br"(?<tok>\w+)(*scs:(<tok>)\d+)",
            b"foo123bar",
            CompileOptions::EMPTY,
            7
        ),
        Ok(Some((vec![Some((3, 9)), Some((3, 9))], None)))
    );
}

#[test]
fn extended_character_classes() {
    let utf = CompileOptions::UTF;
    // Subtraction: [a-z] - [aeiou]
    assert_eq!(
        run(br"(?[[a-z] - [aeiou]])", b"b", utf, 7),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(run(br"(?[[a-z] - [aeiou]])", b"e", utf, 7), Ok(None));

    // Intersection: \p{Greek} & \p{Lu}
    assert_eq!(
        run(br"(?[\p{Greek} & \p{Lu}])", "Ω".as_bytes(), utf, 7),
        Ok(Some((vec![Some((0, 2))], None)))
    );
    assert_eq!(
        run(br"(?[\p{Greek} & \p{Lu}])", "ω".as_bytes(), utf, 7),
        Ok(None)
    );

    // Symmetric difference: [a-c] ^ [b-d] => {a, d}
    assert_eq!(
        run(br"(?[[a-c] ^ [b-d]])", b"a", utf, 7),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(
        run(br"(?[[a-c] ^ [b-d]])", b"d", utf, 7),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(run(br"(?[[a-c] ^ [b-d]])", b"b", utf, 7), Ok(None));
    assert_eq!(run(br"(?[[a-c] ^ [b-d]])", b"c", utf, 7), Ok(None));

    // Complement + union + grouping parens
    assert_eq!(
        run(br"(?[!([a-z] + [0-9])])", b"!", utf, 7),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(run(br"(?[!([a-z] + [0-9])])", b"5", utf, 7), Ok(None));
}

#[test]
fn binary_ir_codec_roundtrip_and_corruption_safety() {
    let patterns: &[(&[u8], CompileOptions, &[u8])] = &[
        (
            br"(?<w>\w+)\s+\k<w>",
            CompileOptions::UTF | CompileOptions::UCP,
            "café café".as_bytes(),
        ),
        (br"\((?:[^()]|(?R))*\)", CompileOptions::EMPTY, b"(a(b)c)"),
        (
            br"(*MARK:hit)(?[[a-z] - [aeiou]])+(*sr:.+)",
            CompileOptions::UTF,
            b"bcdf",
        ),
        (
            br"(\w+)(*scan_substring:(1)^123$)",
            CompileOptions::EMPTY,
            b"123y",
        ),
    ];

    for &(pat, opts, sub) in patterns {
        let code = Code::compile(pat, opts, Newline::Lf, Bsr::Unicode).expect("compile");
        let bytes = code.to_bytes();
        assert!(bytes.starts_with(b"ERLYRE01"));

        let decoded = Code::from_bytes(&bytes).expect("decode round-trip");
        assert_eq!(code, decoded);

        // Decoded code executes identically to the original.
        assert_eq!(run_code(&code, sub, 7), run_code(&decoded, sub, 7));

        // Truncating at EVERY possible prefix length must return Err, never panic!
        for cut in 0..bytes.len() {
            assert!(
                Code::from_bytes(&bytes[..cut]).is_err(),
                "truncated length {cut} must return DecodeError"
            );
        }

        // Appending trailing garbage must return Err.
        let mut with_tail = bytes.clone();
        with_tail.push(0x42);
        assert!(Code::from_bytes(&with_tail).is_err());

        // Single-byte flips across the serialized payload must NEVER panic!
        for pos in (0..bytes.len()).step_by(3) {
            let mut mutated = bytes.clone();
            mutated[pos] ^= 0xFF;
            if let Ok(mut_code) = Code::from_bytes(&mutated) {
                // Any accepted mutated IR must still execute safely without panicking.
                let mut st = MatchState::new(mut_code.capture_count() + 1);
                st.reset(
                    &mut_code,
                    0,
                    MatchOptions::EMPTY,
                    Limits {
                        match_limit: Some(100),
                        depth_limit: Some(50),
                        heap_limit_kib: Some(64),
                    },
                );
                let _ = st.step(&mut_code, sub, 200);
            }
        }
    }

    // Bad magic and OOM-bomb huge count headers rejected immediately.
    assert!(Code::from_bytes(b"BADMAGIC").is_err());
    let mut bomb = b"ERLYRE01".to_vec();
    bomb.extend_from_slice(&[0xFF; 64]);
    assert!(Code::from_bytes(&bomb).is_err());
}

#[test]
fn review_regression_compile_and_runtime_parity() {
    // 1. `\K` inside any lookaround is rejected at compile time (matches OTP 29.1.2).
    for pat in [&b"a(?=bc\\K)"[..], &b"(?<=a\\K)b"[..], &b"a(?!b\\K)"[..]] {
        let err = Code::compile(pat, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
            .expect_err("must reject \\K inside lookaround");
        assert!(
            err.message.contains("\\K is not allowed in lookarounds"),
            "{err}"
        );
    }

    // 2. Caseless POSIX/Unicode class & auto-possessification parity with OTP 29.1.2.
    let run_opts = |pat: &[u8], opts: CompileOptions, nl: Newline, sub: &[u8]| {
        let code = Code::compile(pat, opts, nl, Bsr::Unicode).expect("compile");
        run_code(&code, sub, 64)
    };
    assert_eq!(
        run_opts(
            br"(?i)[[:upper:]]",
            CompileOptions::EMPTY,
            Newline::Lf,
            b"a"
        ),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(
        run_opts(
            br"(?i)[[:upper:]]+k",
            CompileOptions::EMPTY,
            Newline::Lf,
            b"Kk"
        ),
        Ok(Some((vec![Some((0, 2))], None)))
    );
    assert_eq!(
        run_opts(
            br"(?i)[\x{212A}-\x{212B}]+k",
            CompileOptions::UTF,
            Newline::Lf,
            b"kk"
        ),
        Ok(Some((vec![Some((0, 2))], None)))
    );
    assert_eq!(
        run_opts(br"(?i)[\p{Lu}]+k", CompileOptions::UTF, Newline::Lf, b"Kk"),
        Ok(Some((vec![Some((0, 2))], None)))
    );
    assert_eq!(
        run_opts(br"(?i)\p{Lu}", CompileOptions::UTF, Newline::Lf, b"a"),
        Ok(Some((vec![Some((0, 1))], None)))
    );
    assert_eq!(
        run_opts(
            br"(?i)[[:upper:]]",
            CompileOptions::UTF | CompileOptions::UCP,
            Newline::Lf,
            b"a"
        ),
        Ok(None)
    );

    // 3. Zero-consumption recursion cycle aborts with `RecurseLoop` (matching OTP 29.1.2).
    assert_eq!(
        run_opts(br"((?1)|b)", CompileOptions::EMPTY, Newline::Lf, b"b"),
        Err(MatchError::RecurseLoop)
    );
    assert_eq!(
        run_opts(br"((?1)?a)|a", CompileOptions::EMPTY, Newline::Lf, b"a"),
        Err(MatchError::RecurseLoop)
    );

    // 4. Relative `+0` and `\g0` / `\g{0}` rejected at compile time.
    for pat in [
        &b"(*scan_substring:(+0)a)"[..],
        &b"(?(+0)a|b)"[..],
        &b"\\g{+0}"[..],
    ] {
        let err = Code::compile(pat, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
            .expect_err("must reject +0");
        assert_eq!(err.message, "a relative value of zero is not allowed");
    }
    for pat in [&b"\\g0"[..], &b"\\g{0}"[..]] {
        let err = Code::compile(pat, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
            .expect_err("must reject \\g0");
        assert_eq!(err.message, "reference to non-existent subpattern");
    }

    // 5. Explicit `\n` matches inside CRLF while `.` skips CRLF as a 2-byte newline.
    assert_eq!(
        run_opts(br"\n", CompileOptions::EMPTY, Newline::CrLf, b"a\r\nb"),
        Ok(Some((vec![Some((2, 3))], None)))
    );
    assert_eq!(
        run_opts(
            br"(*NO_START_OPT)\n",
            CompileOptions::EMPTY,
            Newline::CrLf,
            b"a\r\nb"
        ),
        Ok(Some((vec![Some((2, 3))], None)))
    );
    assert_eq!(
        run_opts(br".", CompileOptions::EMPTY, Newline::CrLf, b"\r\n"),
        Ok(None)
    );

    // 6. `{m,n}` quantifier bounds capped at 65,535.
    assert!(
        Code::compile(
            br"a{65535}",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode
        )
        .is_ok()
    );
    let err_65536 = Code::compile(
        br"a{65536}",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap_err();
    assert_eq!(err_65536.message, "number too big in {} quantifier");
    assert_eq!(err_65536.offset, 7);
    let err_overflow = Code::compile(
        br"a{4294967296}",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap_err();
    assert_eq!(err_overflow.message, "number too big in {} quantifier");
    assert_eq!(err_overflow.offset, 12);
}

#[test]
fn adversarial_untrusted_ir_is_rejected_or_bounded_without_panics() {
    // Helper: build a minimal valid ERLYRE01 binary with custom counts and raw instruction bytes.
    fn build_ir(
        capture_count: u32,
        counter_slots: u32,
        insn_count: u32,
        insn_bytes: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"ERLYRE01");
        out.extend_from_slice(&0u32.to_le_bytes()); // options
        out.push(0); // Newline::Lf
        out.push(0); // Bsr::Unicode
        out.push(0); // bool_flags
        out.extend_from_slice(&capture_count.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // progress_slot_count
        out.extend_from_slice(&counter_slots.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // max_lookbehind
        out.push(0); // limit_match: None
        out.push(0); // limit_depth: None
        out.push(0); // limit_heap: None
        out.push(0); // study_flags
        out.extend_from_slice(&0u32.to_le_bytes()); // min_len_bytes
        for _ in 0..7 {
            // literals, bitsets, xclasses, ext_classes, marks, names, named_groups
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        // group_entry_pcs: capture_count + 1 entries (all 0)
        out.extend_from_slice(&(capture_count + 1).to_le_bytes());
        for _ in 0..=capture_count {
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        // scan_lists: 0
        out.extend_from_slice(&0u32.to_le_bytes());
        // insns
        out.extend_from_slice(&insn_count.to_le_bytes());
        out.extend_from_slice(insn_bytes);
        out
    }

    // 1. `StepBack` with min_chars > max_chars must be rejected at decode time.
    let mut bad_stepback = vec![25u8];
    bad_stepback.extend_from_slice(&5u16.to_le_bytes());
    bad_stepback.extend_from_slice(&2u16.to_le_bytes());
    bad_stepback.push(0); // Match
    assert!(Code::from_bytes(&build_ir(0, 0, 2, &bad_stepback)).is_err());

    // 2. `RepeatBackRef` with `RepeatMode::Lazy` (1) must be rejected at decode time.
    let mut bad_rbr = vec![43u8];
    bad_rbr.extend_from_slice(&1u32.to_le_bytes()); // group 1
    bad_rbr.extend_from_slice(&0u32.to_le_bytes()); // min 0
    bad_rbr.push(0); // max None
    bad_rbr.push(1); // Lazy
    bad_rbr.push(0); // Match
    assert!(Code::from_bytes(&build_ir(1, 0, 2, &bad_rbr)).is_err());

    // 3. Fallthrough past end of insns is rejected at decode time, and unmatched `AtomicEnd`
    // followed by `Match` executes safely without panicking.
    assert!(Code::from_bytes(&build_ir(0, 0, 1, &[23u8])).is_err());
    let unmatched_atomic = build_ir(0, 0, 2, &[23u8, 0u8]);
    let code = Code::from_bytes(&unmatched_atomic).expect("valid structure");
    let mut st = MatchState::new(1);
    st.reset(&code, 0, MatchOptions::EMPTY, Limits::default());
    assert!(matches!(st.step(&code, b"abc", 100), Step::Match { .. }));

    // 4. Backward `CounterLoopTail` infinite loop is bounded by MatchLimit / HeapLimit,
    // and invalid `CounterLoopTail` bounds (`min == 0`, `min > max`, OOB `progress_slot`)
    // are rejected at decode time.
    let mut bad_clt_zero = vec![39u8];
    bad_clt_zero.extend_from_slice(&0u32.to_le_bytes()); // slot 0
    bad_clt_zero.extend_from_slice(&0u32.to_le_bytes()); // min = 0 (invalid)
    bad_clt_zero.push(0); // max = None
    bad_clt_zero.extend_from_slice(&0u32.to_le_bytes()); // body_pc = 0
    bad_clt_zero.push(1); // greedy = true
    bad_clt_zero.push(0); // progress_slot = None
    bad_clt_zero.push(0); // Match
    assert!(Code::from_bytes(&build_ir(0, 1, 2, &bad_clt_zero)).is_err());

    let mut bad_clt_minmax = vec![39u8];
    bad_clt_minmax.extend_from_slice(&0u32.to_le_bytes()); // slot 0
    bad_clt_minmax.extend_from_slice(&5u32.to_le_bytes()); // min = 5
    bad_clt_minmax.push(1); // max = Some(2)
    bad_clt_minmax.extend_from_slice(&2u32.to_le_bytes());
    bad_clt_minmax.extend_from_slice(&0u32.to_le_bytes()); // body_pc = 0
    bad_clt_minmax.push(1); // greedy = true
    bad_clt_minmax.push(0); // progress_slot = None
    bad_clt_minmax.push(0); // Match
    assert!(Code::from_bytes(&build_ir(0, 1, 2, &bad_clt_minmax)).is_err());

    let mut bad_clt_pslot = vec![39u8];
    bad_clt_pslot.extend_from_slice(&0u32.to_le_bytes()); // slot 0
    bad_clt_pslot.extend_from_slice(&1u32.to_le_bytes()); // min = 1
    bad_clt_pslot.push(0); // max = None
    bad_clt_pslot.extend_from_slice(&0u32.to_le_bytes()); // body_pc = 0
    bad_clt_pslot.push(1); // greedy = true
    bad_clt_pslot.push(1); // progress_slot = Some(0) (OOB since progress_slot_count = 0)
    bad_clt_pslot.extend_from_slice(&0u32.to_le_bytes());
    bad_clt_pslot.push(0); // Match
    assert!(Code::from_bytes(&build_ir(0, 1, 2, &bad_clt_pslot)).is_err());

    let mut loop_insns = vec![39u8];
    loop_insns.extend_from_slice(&0u32.to_le_bytes()); // slot 0
    loop_insns.extend_from_slice(&u32::MAX.to_le_bytes()); // min = u32::MAX
    loop_insns.push(1); // max = Some(u32::MAX)
    loop_insns.extend_from_slice(&u32::MAX.to_le_bytes());
    loop_insns.extend_from_slice(&0u32.to_le_bytes()); // body_pc = 0
    loop_insns.push(1); // greedy = true
    loop_insns.push(0); // progress_slot = None
    loop_insns.push(0); // Match (terminator so fallthrough validation passes)
    let loop_code = Code::from_bytes(&build_ir(0, 1, 2, &loop_insns)).expect("valid structure");
    let mut st2 = MatchState::new(1);
    st2.reset(
        &loop_code,
        0,
        MatchOptions::EMPTY,
        Limits {
            match_limit: Some(50),
            heap_limit_kib: Some(16),
            ..Limits::default()
        },
    );
    assert!(matches!(
        st2.step(&loop_code, b"abc", 1000),
        Step::Error(MatchError::MatchLimit | MatchError::HeapLimit, _)
    ));

    // 5. Inverted `SaveStart` after `SaveEnd` (or after advancing) never yields `start > end`.
    let mut inv_insns = Vec::new();
    inv_insns.push(16); // SaveStart(1) at pos 0
    inv_insns.extend_from_slice(&1u32.to_le_bytes());
    inv_insns.push(17); // SaveEnd(1) at pos 0
    inv_insns.extend_from_slice(&1u32.to_le_bytes());
    inv_insns.push(0); // Match
    let inv_code = Code::from_bytes(&build_ir(1, 0, 3, &inv_insns)).expect("valid structure");
    let res = run_code(&inv_code, b"abc", 64).expect("no error");
    assert_eq!(res, Some((vec![Some((0, 0)), Some((0, 0))], None)));
}

//! Resumability equivalence, preemption, resource-limit, and deep-nesting tests.

use erly_pcre2::{
    Bsr, Code, CompileOptions, Limits, MatchError, MatchOptions, MatchState, Newline, Step,
};

type RunOutcome = Result<Option<Vec<Option<(usize, usize)>>>, MatchError>;

fn run_with_budget(
    code: &Code,
    subject: &[u8],
    offset: usize,
    opts: MatchOptions,
    limits: Limits,
    budget: u32,
) -> (RunOutcome, u32, u32) {
    let mut state = MatchState::new(code.capture_count() + 1);
    state.reset(code, offset, opts, limits);
    let mut yields = 0u32;
    let mut total_units = 0u32;
    loop {
        match state.step(code, subject, budget) {
            Step::Match { units_spent } => {
                total_units += units_spent;
                let caps = state.captures().as_slice()[..=code.capture_count() as usize].to_vec();
                return (Ok(Some(caps)), yields, total_units);
            }
            Step::NoMatch { units_spent } => {
                total_units += units_spent;
                return (Ok(None), yields, total_units);
            }
            Step::Yielded { units_spent } => {
                total_units += units_spent;
                yields += 1;
                assert!(
                    units_spent <= budget,
                    "step spent {units_spent} > budget {budget}"
                );
            }
            Step::Error(err, units_spent) => {
                total_units += units_spent;
                return (Err(err), yields, total_units);
            }
        }
    }
}

#[test]
fn resumability_budget_1_7_max_produce_bit_identical_results() {
    struct Case {
        name: &'static str,
        pattern: &'static [u8],
        subject: &'static [u8],
        compile_opts: CompileOptions,
        newline: Newline,
        bsr: Bsr,
        match_opts: MatchOptions,
        offset: usize,
    }

    let cases = [
        Case {
            name: "backtracking_capture",
            pattern: br"(a+)(a+)b",
            subject: b"aaaaab",
            compile_opts: CompileOptions::EMPTY,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "unicode_ucp_word",
            pattern: "(?<w>\\w+)\\s+\\k<w>".as_bytes(),
            subject: "café café".as_bytes(),
            compile_opts: CompileOptions::UTF | CompileOptions::UCP,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "grapheme_zwj_emoji",
            pattern: br"(\X)(\X)",
            subject: "👨‍👩‍👧‍👦🇺🇸".as_bytes(),
            compile_opts: CompileOptions::UTF,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "variable_lookbehind_and_lookahead",
            pattern: br"(?<=foo|ba)(?<mid>\w+)(?=!)",
            subject: b"zzbarbaz!",
            compile_opts: CompileOptions::EMPTY,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "branch_reset",
            pattern: br"(?|(?<a>x)(y)|(p)(?<a>q))-\1-\2",
            subject: b"pq-p-q",
            compile_opts: CompileOptions::DUPNAMES,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "notempty_retries_alternatives",
            pattern: br"(|at)",
            subject: b"cat",
            compile_opts: CompileOptions::EMPTY,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::NOTEMPTY,
            offset: 0,
        },
        Case {
            name: "notempty_atstart_allows_later_empty",
            pattern: br"(|at)",
            subject: b"cat",
            compile_opts: CompileOptions::EMPTY,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::NOTEMPTY_ATSTART,
            offset: 0,
        },
        Case {
            name: "firstline_with_offset",
            pattern: br"def",
            subject: b"abc\ndef\nghi",
            compile_opts: CompileOptions::FIRSTLINE,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 4,
        },
        Case {
            name: "firstline_nomatch_past_nl",
            pattern: br"def",
            subject: b"abc\ndef",
            compile_opts: CompileOptions::FIRSTLINE,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "nullable_star_progress",
            pattern: br"(|a)*b",
            subject: b"aaab",
            compile_opts: CompileOptions::EMPTY,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "counted_repeat_lazy",
            pattern: br"(ab){2,5}?c",
            subject: b"ababababc",
            compile_opts: CompileOptions::EMPTY,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "keep_start_and_conditional",
            pattern: br"(a)?foo\K(?(1)bar|baz)",
            subject: b"afoobar",
            compile_opts: CompileOptions::EMPTY,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "memchr_fast_forward",
            pattern: br"needle",
            subject: b"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzneedle",
            compile_opts: CompileOptions::EMPTY,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "utf8_validation_long_subject",
            pattern: "Ω".as_bytes(),
            subject: "αβγδεζηθικλμνξοπρστυφχψωαβγδεζηθικλμνξοπρστυφχψωαβγδεζηθικλμνξοπρστυφχψωΩ"
                .as_bytes(),
            compile_opts: CompileOptions::UTF,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
        Case {
            name: "utf8_invalid_subject_error",
            pattern: br"foo",
            subject: b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\xfffoo",
            compile_opts: CompileOptions::UTF,
            newline: Newline::Lf,
            bsr: Bsr::Unicode,
            match_opts: MatchOptions::EMPTY,
            offset: 0,
        },
    ];

    for c in &cases {
        let code = Code::compile(c.pattern, c.compile_opts, c.newline, c.bsr)
            .unwrap_or_else(|e| panic!("case `{}` compile failed: {e}", c.name));
        let (r1, y1, _) = run_with_budget(
            &code,
            c.subject,
            c.offset,
            c.match_opts,
            Limits::default(),
            1,
        );
        let (r7, _, _) = run_with_budget(
            &code,
            c.subject,
            c.offset,
            c.match_opts,
            Limits::default(),
            7,
        );
        let (rmax, ymax, umax) = run_with_budget(
            &code,
            c.subject,
            c.offset,
            c.match_opts,
            Limits::default(),
            u32::MAX,
        );

        assert_eq!(
            r1, rmax,
            "case `{}`: budget=1 vs budget=MAX diverged",
            c.name
        );
        assert_eq!(
            r7, rmax,
            "case `{}`: budget=7 vs budget=MAX diverged",
            c.name
        );
        assert_eq!(ymax, 0, "case `{}`: budget=MAX should not yield", c.name);
        if umax > 1 {
            assert!(
                y1 > 0,
                "case `{}`: budget=1 should yield when total units ({umax}) > 1",
                c.name
            );
        }
    }
}

#[test]
fn preemption_large_subject_yields_promptly() {
    // `\w+\d` on 100 KiB of "hejsan" without any digits must yield cleanly
    // after `work_budget` units instead of running to completion.
    let code = Code::compile(br"\w+\d", CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect("compile");
    let mut subject = Vec::with_capacity(100 * 1024);
    while subject.len() < 100 * 1024 {
        subject.extend_from_slice(b"hejsan");
    }

    let mut state = MatchState::new(code.capture_count() + 1);
    state.reset(&code, 0, MatchOptions::EMPTY, Limits::default());

    let budget = 2000;
    let first = state.step(&code, &subject, budget);
    assert_eq!(
        first,
        Step::Yielded {
            units_spent: budget
        },
        "must yield cleanly after exactly work_budget units"
    );

    // A second slice also yields cleanly without completing.
    let second = state.step(&code, &subject, budget);
    assert_eq!(
        second,
        Step::Yielded {
            units_spent: budget
        }
    );

    // Zero budget immediately yields with 0 units spent.
    let zero = state.step(&code, &subject, 0);
    assert_eq!(zero, Step::Yielded { units_spent: 0 });
}

#[test]
fn trust_utf8_skips_body_validation_but_checks_start_offset_boundary() {
    let code = Code::compile(br"a", CompileOptions::UTF, Newline::Lf, Bsr::Unicode).expect("ok");
    let subject = "éa".as_bytes(); // [0xC3, 0xA9, b'a']

    // Offset 1 is inside the 2-byte UTF-8 sequence for 'é' -> BadOffset even with TRUST_UTF8.
    let (res, _, _) = run_with_budget(
        &code,
        subject,
        1,
        MatchOptions::TRUST_UTF8,
        Limits::default(),
        100,
    );
    assert_eq!(res, Err(MatchError::BadOffset));

    // Offset > len -> BadOffset.
    let (res2, _, _) = run_with_budget(
        &code,
        subject,
        99,
        MatchOptions::TRUST_UTF8,
        Limits::default(),
        100,
    );
    assert_eq!(res2, Err(MatchError::BadOffset));

    // With TRUST_UTF8, invalid UTF-8 elsewhere in the subject is skipped.
    let dirty = b"a\xff\xfe";
    let (res_trusted, _, _) = run_with_budget(
        &code,
        dirty,
        0,
        MatchOptions::TRUST_UTF8,
        Limits::default(),
        100,
    );
    assert_eq!(res_trusted, Ok(Some(vec![Some((0, 1))])));

    // Without TRUST_UTF8, invalid UTF-8 is rejected during Phase::ValidateUtf8.
    let (res_checked, _, _) =
        run_with_budget(&code, dirty, 0, MatchOptions::EMPTY, Limits::default(), 100);
    assert_eq!(res_checked, Err(MatchError::InvalidUtf));
}

#[test]
fn match_depth_and_heap_limits_enforced() {
    let code = Code::compile(br"(a+)+b", CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect("compile");
    // Include trailing `b` after `c` so `req_byte` prefilter passes and exponential
    // backtracking executes on the leading `a` run.
    let subject = b"aaaaaaaaaaaaaaaaaaaaaaaaacb";

    let (ml_res, _, _) = run_with_budget(
        &code,
        subject,
        0,
        MatchOptions::EMPTY,
        Limits {
            match_limit: Some(500),
            ..Limits::default()
        },
        100,
    );
    assert_eq!(ml_res, Err(MatchError::MatchLimit));

    let (dl_res, _, _) = run_with_budget(
        &code,
        subject,
        0,
        MatchOptions::EMPTY,
        Limits {
            depth_limit: Some(10),
            ..Limits::default()
        },
        100,
    );
    assert_eq!(dl_res, Err(MatchError::DepthLimit));

    // Pattern-embedded `(*LIMIT_MATCH=50)` overrides default limit downward.
    let code_verb = Code::compile(
        br"(*LIMIT_MATCH=50)(a+)+b",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("compile");
    let (verb_res, _, _) = run_with_budget(
        &code_verb,
        subject,
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        100,
    );
    assert_eq!(verb_res, Err(MatchError::MatchLimit));

    // Heap limit of 1 KiB trips when backtracking stack grows (use capturing group inside `*`
    // so choice & undo frames accumulate rather than using O(1)-frame `RepeatByte`).
    let code_deep = Code::compile(br"(a)*b", CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect("compile");
    let mut long_a = vec![b'a'; 2000];
    long_a.push(b'b');
    let (hl_res, _, _) = run_with_budget(
        &code_deep,
        &long_a,
        0,
        MatchOptions::EMPTY,
        Limits {
            heap_limit_kib: Some(1),
            ..Limits::default()
        },
        10_000,
    );
    assert_eq!(hl_res, Err(MatchError::HeapLimit));
}

#[test]
fn deep_nesting_uses_heap_stack_and_enforces_parens_limit() {
    // 1,000 nested non-capturing groups: parses, compiles, matches, and drops without stack overflow.
    let mut pat = Vec::new();
    for _ in 0..1000 {
        pat.extend_from_slice(b"(?:");
    }
    pat.extend_from_slice(b"ok");
    pat.extend(std::iter::repeat_n(b')', 1000));
    let code = Code::compile(&pat, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect("1000 nested groups must compile");
    let (res, _, _) = run_with_budget(
        &code,
        b"ok",
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        5000,
    );
    assert_eq!(res, Ok(Some(vec![Some((0, 2))])));

    // Exceeding PARENS_NEST_LIMIT (10,000) produces a clean CompileError.
    let mut too_deep = Vec::new();
    for _ in 0..10_005 {
        too_deep.extend_from_slice(b"(?:");
    }
    too_deep.push(b'x');
    too_deep.extend(std::iter::repeat_n(b')', 10_005));
    let err = Code::compile(&too_deep, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect_err("must reject > PARENS_NEST_LIMIT");
    assert!(err.message.contains("nested"), "err: {err}");
}

#[test]
fn repeat_backref_budget_one_makes_forward_progress() {
    // Regression test: `exec_repeat_backref` must advance at least one iteration per slice even
    // when `work_budget == 1` instead of livelocking forever.
    let cases: &[(&[u8], &[u8])] = &[
        (br"(a)\1+", b"aaaaa"),
        (br"(ab)\1{2,5}c", b"ababababc"),
        (br"(a*)\1*b", b"aaaab"),
        (br"(x)\1++", b"xxxxx"),
    ];
    for &(pat, sub) in cases {
        let code = Code::compile(pat, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode).unwrap();
        let (r1, y1, _) = run_with_budget(&code, sub, 0, MatchOptions::EMPTY, Limits::default(), 1);
        let (rmax, _, _) = run_with_budget(
            &code,
            sub,
            0,
            MatchOptions::EMPTY,
            Limits::default(),
            u32::MAX,
        );
        assert_eq!(
            r1,
            rmax,
            "budget=1 diverged for {:?}",
            std::str::from_utf8(pat)
        );
        assert!(y1 > 0, "budget=1 should yield cleanly");
    }
}

#[test]
fn match_limit_resets_per_attempt_start() {
    // PCRE2 / OTP 29.1.2 resets `match_calls` at each top-level starting offset, while
    // `match_limit == 0 | 1` trips immediately on the first match call.
    let code = Code::compile(
        br"(*NO_START_OPT)a",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    let (res_ok, _, _) = run_with_budget(
        &code,
        b"xxxxxxxxa",
        0,
        MatchOptions::EMPTY,
        Limits {
            match_limit: Some(2),
            ..Limits::default()
        },
        1000,
    );
    assert_eq!(res_ok, Ok(Some(vec![Some((8, 9))])));

    for limit in [0u32, 1u32] {
        let (res_err, _, _) = run_with_budget(
            &code,
            b"a",
            0,
            MatchOptions::EMPTY,
            Limits {
                match_limit: Some(limit),
                ..Limits::default()
            },
            1000,
        );
        assert_eq!(res_err, Err(MatchError::MatchLimit), "limit={limit}");
    }
}

#[test]
fn nested_counted_repeats_compile_in_linear_time_and_space() {
    use std::time::Instant;

    // Depth-30 `(?:(?:...a...){1,2}){1,2}` and `(?:(?:...a...){2,}){2,}`:
    // Previously compiled each body twice (`2^30` instructions -> compile-time OOM/CPU DoS).
    // Now each counted repeat emits a single loop compiling its child once (`O(depth)` insns).
    let build_nested = |depth: usize, quant: &str| -> Vec<u8> {
        let mut pat = Vec::new();
        for _ in 0..depth {
            pat.extend_from_slice(b"(?:");
        }
        pat.push(b'a');
        for _ in 0..depth {
            pat.push(b')');
            pat.extend_from_slice(quant.as_bytes());
        }
        pat
    };

    let pat_1_2 = build_nested(30, "{1,2}");
    let t0 = Instant::now();
    let code_1_2 = Code::compile(&pat_1_2, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect("depth-30 {1,2} must compile cleanly");
    let elapsed_1_2 = t0.elapsed();
    assert!(
        elapsed_1_2.as_millis() < 100,
        "depth-30 {{1,2}} compile took too long: {elapsed_1_2:?}"
    );
    assert!(
        code_1_2.byte_size() < 8192,
        "depth-30 {{1,2}} should be O(depth) bytes, got {}",
        code_1_2.byte_size()
    );
    let rt_1_2 = Code::from_bytes(&code_1_2.to_bytes()).expect("ERLYRE01 roundtrip");
    assert_eq!(code_1_2, rt_1_2);

    let (m_one, _, _) = run_with_budget(
        &code_1_2,
        b"a",
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        64,
    );
    assert_eq!(m_one, Ok(Some(vec![Some((0, 1))])));
    let (m_five, _, _) = run_with_budget(
        &code_1_2,
        b"aaaaa",
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        64,
    );
    assert_eq!(m_five, Ok(Some(vec![Some((0, 5))])));
    let (m_no, _, _) = run_with_budget(
        &code_1_2,
        b"bbb",
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        64,
    );
    assert_eq!(m_no, Ok(None));

    let pat_2_inf = build_nested(30, "{2,}");
    let t1 = Instant::now();
    let code_2_inf = Code::compile(&pat_2_inf, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect("depth-30 {2,} must compile cleanly");
    let elapsed_2_inf = t1.elapsed();
    assert!(
        elapsed_2_inf.as_millis() < 100,
        "depth-30 {{2,}} compile took too long: {elapsed_2_inf:?}"
    );
    assert!(
        code_2_inf.byte_size() < 8192,
        "depth-30 {{2,}} should be O(depth) bytes, got {}",
        code_2_inf.byte_size()
    );
    let rt_2_inf = Code::from_bytes(&code_2_inf.to_bytes()).expect("ERLYRE01 roundtrip");
    assert_eq!(code_2_inf, rt_2_inf);

    // Depth-30 `{2,}` requires 2^30 'a's, so short subjects reject cleanly.
    let (r_b, _, _) = run_with_budget(
        &code_2_inf,
        b"b",
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        64,
    );
    assert_eq!(r_b, Ok(None));
    let (r_a, _, _) = run_with_budget(
        &code_2_inf,
        b"a",
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        64,
    );
    assert_eq!(r_a, Ok(None));
    let (r_aa, _, _) = run_with_budget(
        &code_2_inf,
        b"aaaa",
        0,
        MatchOptions::EMPTY,
        Limits {
            match_limit: Some(500),
            ..Limits::default()
        },
        64,
    );
    assert!(matches!(r_aa, Ok(None) | Err(MatchError::MatchLimit)));

    // Depth-30 nullable `{2,}` also stays O(depth) and terminates cleanly on empty input.
    let mut pat_null = Vec::new();
    for _ in 0..30 {
        pat_null.extend_from_slice(b"(?:");
    }
    pat_null.extend_from_slice(b"a?");
    for _ in 0..30 {
        pat_null.extend_from_slice(b"){2,}");
    }
    let code_null = Code::compile(&pat_null, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect("depth-30 nullable {2,} must compile cleanly");
    assert!(
        code_null.byte_size() < 8192,
        "depth-30 nullable {{2,}} should be O(depth) bytes, got {}",
        code_null.byte_size()
    );
}

#[test]
fn compile_time_instruction_and_literal_caps_reject_oversized_patterns() {
    // Pattern emitting > MAX_COMPILED_INSNS (1,000,000) instructions (`a|a|...`: 3 insns/branch).
    let mut big_alt = Vec::with_capacity(340_000 * 2);
    for i in 0..340_000 {
        if i > 0 {
            big_alt.push(b'|');
        }
        big_alt.push(b'a');
    }
    let err_insns = Code::compile(&big_alt, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect_err("oversized instruction stream must be rejected");
    assert_eq!(err_insns.code, 120);
    assert!(err_insns.message.contains("too large"), "err: {err_insns}");

    // Pattern exceeding literal buffer cap (> 1,000,000 bytes).
    let big_lit = vec![b'x'; 1_000_005];
    let err_lit = Code::compile(&big_lit, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode)
        .expect_err("oversized literal table must be rejected");
    assert_eq!(err_lit.code, 120);
    assert!(err_lit.message.contains("too large"), "err: {err_lit}");
}

#[test]
fn limit_recursion_synonym_and_duplicate_inline_limit_verbs_match_pcre2() {
    // 1. `(*LIMIT_RECURSION=N)` is a synonym for `(*LIMIT_DEPTH=N)`.
    let subj = b"aaaaaaac";
    let code_rec = Code::compile(
        br"(*NO_START_OPT)(*LIMIT_RECURSION=2)(a|a)+b",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("(*LIMIT_RECURSION=2) must compile");
    let (res_rec, _, _) = run_with_budget(
        &code_rec,
        subj,
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        100,
    );
    assert_eq!(res_rec, Err(MatchError::DepthLimit));

    // 2. Duplicate inline `(*LIMIT_MATCH=...)`: last-one-wins among inline verbs.
    let sub_ml = b"aaaaaaaaac";
    let code_ml_hi = Code::compile(
        br"(*NO_START_OPT)(*LIMIT_MATCH=5)(*LIMIT_MATCH=20000)(a+)+b",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("compile");
    let (res_ml_hi, _, _) = run_with_budget(
        &code_ml_hi,
        sub_ml,
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        1000,
    );
    assert_eq!(
        res_ml_hi,
        Ok(None),
        "last inline LIMIT_MATCH=20000 must win over 5"
    );

    let code_ml_lo = Code::compile(
        br"(*NO_START_OPT)(*LIMIT_MATCH=20000)(*LIMIT_MATCH=5)(a+)+b",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("compile");
    let (res_ml_lo, _, _) = run_with_budget(
        &code_ml_lo,
        sub_ml,
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        1000,
    );
    assert_eq!(
        res_ml_lo,
        Err(MatchError::MatchLimit),
        "last inline LIMIT_MATCH=5 must win over 20000"
    );

    // Runtime `Limits::match_limit` still takes `min(call_opt, inline)`.
    let (res_ml_opt_lo, _, _) = run_with_budget(
        &code_ml_hi,
        sub_ml,
        0,
        MatchOptions::EMPTY,
        Limits {
            match_limit: Some(5),
            ..Limits::default()
        },
        1000,
    );
    assert_eq!(res_ml_opt_lo, Err(MatchError::MatchLimit));
    let (res_ml_opt_hi, _, _) = run_with_budget(
        &code_ml_lo,
        sub_ml,
        0,
        MatchOptions::EMPTY,
        Limits {
            match_limit: Some(20_000),
            ..Limits::default()
        },
        1000,
    );
    assert_eq!(res_ml_opt_hi, Err(MatchError::MatchLimit));

    // 3. Duplicate inline `(*LIMIT_DEPTH=...)` and `(*LIMIT_RECURSION=...)`: last-one-wins,
    // including across mixed `LIMIT_DEPTH` / `LIMIT_RECURSION`.
    for pat in [
        &b"(*NO_START_OPT)(*LIMIT_DEPTH=2)(*LIMIT_DEPTH=200)(a|a)+b"[..],
        &b"(*NO_START_OPT)(*LIMIT_RECURSION=2)(*LIMIT_RECURSION=200)(a|a)+b"[..],
        &b"(*NO_START_OPT)(*LIMIT_DEPTH=2)(*LIMIT_RECURSION=200)(a|a)+b"[..],
        &b"(*NO_START_OPT)(*LIMIT_RECURSION=2)(*LIMIT_DEPTH=200)(a|a)+b"[..],
    ] {
        let c =
            Code::compile(pat, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode).expect("compile");
        let (r, _, _) = run_with_budget(&c, subj, 0, MatchOptions::EMPTY, Limits::default(), 1000);
        assert_eq!(
            r,
            Ok(None),
            "last inline depth/recursion=200 must win for {:?}",
            std::str::from_utf8(pat)
        );
        // Runtime `depth_limit = Some(2)` still overrides inline `200` downward via min().
        let (r_opt, _, _) = run_with_budget(
            &c,
            subj,
            0,
            MatchOptions::EMPTY,
            Limits {
                depth_limit: Some(2),
                ..Limits::default()
            },
            1000,
        );
        assert_eq!(r_opt, Err(MatchError::DepthLimit));
    }

    for pat in [
        &b"(*NO_START_OPT)(*LIMIT_DEPTH=200)(*LIMIT_DEPTH=2)(a|a)+b"[..],
        &b"(*NO_START_OPT)(*LIMIT_RECURSION=200)(*LIMIT_RECURSION=2)(a|a)+b"[..],
        &b"(*NO_START_OPT)(*LIMIT_DEPTH=200)(*LIMIT_RECURSION=2)(a|a)+b"[..],
        &b"(*NO_START_OPT)(*LIMIT_RECURSION=200)(*LIMIT_DEPTH=2)(a|a)+b"[..],
    ] {
        let c =
            Code::compile(pat, CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode).expect("compile");
        let (r, _, _) = run_with_budget(&c, subj, 0, MatchOptions::EMPTY, Limits::default(), 1000);
        assert_eq!(
            r,
            Err(MatchError::DepthLimit),
            "last inline depth/recursion=2 must win for {:?}",
            std::str::from_utf8(pat)
        );
        // Runtime `depth_limit = Some(200)` cannot raise inline `2`.
        let (r_opt, _, _) = run_with_budget(
            &c,
            subj,
            0,
            MatchOptions::EMPTY,
            Limits {
                depth_limit: Some(200),
                ..Limits::default()
            },
            1000,
        );
        assert_eq!(r_opt, Err(MatchError::DepthLimit));
    }

    // 4. Duplicate inline `(*LIMIT_HEAP=...)`: last-one-wins.
    let mut long_a = vec![b'a'; 2000];
    long_a.push(b'b');
    let code_hp_hi = Code::compile(
        br"(*LIMIT_HEAP=1)(*LIMIT_HEAP=20000)(a)*b",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("compile");
    let (r_hp_hi, _, _) = run_with_budget(
        &code_hp_hi,
        &long_a,
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        50_000,
    );
    assert!(matches!(r_hp_hi, Ok(Some(_))));

    let code_hp_lo = Code::compile(
        br"(*LIMIT_HEAP=20000)(*LIMIT_HEAP=1)(a)*b",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("compile");
    let (r_hp_lo, _, _) = run_with_budget(
        &code_hp_lo,
        &long_a,
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        50_000,
    );
    assert_eq!(r_hp_lo, Err(MatchError::HeapLimit));

    // 5. `(*ACCEPT)` inside a positive lookaround restores `capture_depth` on closed inner captures.
    let accept_code = Code::compile(
        br"(*LIMIT_DEPTH=4)(?=(a(*ACCEPT)))((a))",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("compile (*ACCEPT) lookahead depth test");
    let (r_accept, _, _) = run_with_budget(
        &accept_code,
        b"a",
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        7,
    );
    assert!(matches!(r_accept, Ok(Some(_))));
}

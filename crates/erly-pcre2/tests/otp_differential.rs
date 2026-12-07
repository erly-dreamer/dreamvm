//! Optimizer verification, Phase 2+3 resumability equivalence, codec fuzzing,
//! and live differential oracle against pinned Erlang/OTP 29.1.2 `re:run/3`.

use std::process::Command;
use std::time::Duration;

use dreamvm_test_toolchain::{OtpInstallation, output_bounded};
use erly_pcre2::{
    Bsr, Code, CompileOptions, Limits, MatchError, MatchOptions, MatchState, Newline, Step,
};

type RunOutcome = Result<Option<(Vec<Option<(usize, usize)>>, Option<Vec<u8>>)>, MatchError>;

fn run_budget(
    code: &Code,
    subject: &[u8],
    offset: usize,
    match_opts: MatchOptions,
    limits: Limits,
    budget: u32,
) -> (RunOutcome, u32) {
    let mut state = MatchState::new(code.capture_count() + 1);
    state.reset(code, offset, match_opts, limits);
    let mut total_units = 0u32;
    loop {
        match state.step(code, subject, budget) {
            Step::Match { units_spent } => {
                total_units += units_spent;
                let caps = state.captures().as_slice()[..=code.capture_count() as usize].to_vec();
                let mark = state.mark().map(|m| m.to_vec());
                return (Ok(Some((caps, mark))), total_units);
            }
            Step::NoMatch { units_spent } => {
                total_units += units_spent;
                return (Ok(None), total_units);
            }
            Step::Yielded { units_spent } => {
                total_units += units_spent;
                assert!(units_spent <= budget);
            }
            Step::Error(err, units_spent) => {
                total_units += units_spent;
                return (Err(err), total_units);
            }
        }
    }
}

#[test]
fn auto_possess_avoids_backtracking_and_respects_no_auto_possess() {
    // Disjoint adjacent repeats: `a+b`, `\d+\s`, `\w+\W`, `[^\n]+\z`.
    // With `NO_START_OPTIMIZE` (disabling `req_byte`) and a tight `match_limit = 50`,
    // auto-possess prevents backtracking so `NoMatch` succeeds without hitting `MatchLimit`.
    let tight = Limits {
        match_limit: Some(50),
        ..Limits::default()
    };

    let cases: &[(&[u8], &[u8], Vec<u8>)] = &[
        (br"a+b", br"(*NO_AUTO_POSSESS)a+b", vec![b'a'; 300]),
        (br"\d+\s", br"(*NO_AUTO_POSSESS)\d+\s", vec![b'7'; 300]),
        (br"\w+\W", br"(*NO_AUTO_POSSESS)\w+\W", vec![b'z'; 300]),
        (br"[^\n]+\z", br"(*NO_AUTO_POSSESS)[^\n]+\z", {
            let mut v = vec![b'x'; 300];
            v.push(b'\n');
            v
        }),
    ];

    for (pat, no_ap_pat, subj) in cases {
        let opts = CompileOptions::NO_START_OPTIMIZE | CompileOptions::ANCHORED;
        let code_opt = Code::compile(pat, opts, Newline::Lf, Bsr::Unicode).expect("compile");
        let (res_opt, _) = run_budget(&code_opt, subj, 0, MatchOptions::EMPTY, tight, 1000);
        assert_eq!(
            res_opt,
            Ok(None),
            "auto-possessed `{}` must not hit MatchLimit",
            String::from_utf8_lossy(pat)
        );

        let code_no_ap =
            Code::compile(no_ap_pat, opts, Newline::Lf, Bsr::Unicode).expect("compile");
        let (res_no_ap, _) = run_budget(&code_no_ap, subj, 0, MatchOptions::EMPTY, tight, 1000);
        assert_eq!(
            res_no_ap,
            Err(MatchError::MatchLimit),
            "(*NO_AUTO_POSSESS) `{}` must backtrack and hit MatchLimit",
            String::from_utf8_lossy(no_ap_pat)
        );
    }
}

#[test]
fn req_byte_prefilter_and_dotstar_anchoring() {
    // `(a+)+b` on `"aaaa...ac"` without `'b'`: `req_byte` prefilter rejects immediately
    // without triggering exponential backtracking, whereas `(*NO_START_OPT)` hits MatchLimit.
    let tight = Limits {
        match_limit: Some(200),
        ..Limits::default()
    };
    let subj = b"aaaaaaaaaaaaaaaaaaaaaaaaac";

    let fast = Code::compile(br"(a+)+b", CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode).unwrap();
    let (res_fast, units_fast) = run_budget(&fast, subj, 0, MatchOptions::EMPTY, tight, 1000);
    assert_eq!(res_fast, Ok(None));
    assert!(
        units_fast < 20,
        "req_byte prefilter should finish in <20 units, got {units_fast}"
    );

    let unopt = Code::compile(
        br"(*NO_START_OPT)(a+)+b",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    let (res_unopt, _) = run_budget(&unopt, subj, 0, MatchOptions::EMPTY, tight, 1000);
    assert_eq!(res_unopt, Err(MatchError::MatchLimit));

    // Implicit leading `.*` anchoring (dotall vs non-dotall, NOTBOL, NO_DOTSTAR_ANCHOR)
    let ds = Code::compile(br".*foo", CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode).unwrap();
    let (r1, _) = run_budget(
        &ds,
        b"abc\nbarfoo",
        0,
        MatchOptions::NOTBOL,
        Limits::default(),
        7,
    );
    assert_eq!(r1, Ok(Some((vec![Some((4, 10))], None))));
    let (r2, _) = run_budget(&ds, b"foo", 0, MatchOptions::NOTBOL, Limits::default(), 7);
    assert_eq!(r2, Ok(Some((vec![Some((0, 3))], None))));

    let ds_all =
        Code::compile(br".*foo", CompileOptions::DOTALL, Newline::Lf, Bsr::Unicode).unwrap();
    let (r3, _) = run_budget(
        &ds_all,
        b"abc\nbarfoo",
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        7,
    );
    assert_eq!(r3, Ok(Some((vec![Some((0, 10))], None))));

    let no_dsa = Code::compile(
        br"(*NO_DOTSTAR_ANCHOR).*foo",
        CompileOptions::DOTALL,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    let (r4, _) = run_budget(
        &no_dsa,
        b"abc\nbarfoo",
        0,
        MatchOptions::EMPTY,
        Limits::default(),
        7,
    );
    assert_eq!(r4, Ok(Some((vec![Some((0, 10))], None))));
}

#[test]
fn phase2_and_phase3_resumability_budget_1_7_max_bit_identical() {
    let cases: &[(&str, &[u8], &[u8], CompileOptions)] = &[
        (
            "recurse_balanced",
            br"\((?:[^()]|(?R))*\)",
            b"x(a(b(c))d)y",
            CompileOptions::EMPTY,
        ),
        (
            "subroutine_define",
            br"(?(DEFINE)(?<w>[a-z]+))(?&w)-(?&w)",
            b"foo-bar",
            CompileOptions::EMPTY,
        ),
        (
            "cond_in_rec",
            br"(?<p>a(?(R&p)x|(?&p)y))",
            b"aaxy",
            CompileOptions::EMPTY,
        ),
        (
            "verb_skip_mark",
            br"a(*:m)a+(*SKIP:m)c|a+b",
            b"aaab",
            CompileOptions::EMPTY,
        ),
        (
            "verb_then",
            br"(a+(*THEN)c|a+b)",
            b"aab",
            CompileOptions::EMPTY,
        ),
        (
            "verb_commit_pos_la",
            br"(?=a(*COMMIT)c)|ab",
            b"aab",
            CompileOptions::EMPTY,
        ),
        (
            "verb_commit_neg_la",
            br"(?!a(*COMMIT)c)a",
            b"aab",
            CompileOptions::EMPTY,
        ),
        (
            "script_run_bt",
            br"(*sr:.+)",
            "a\u{0430}".as_bytes(),
            CompileOptions::UTF,
        ),
        (
            "atomic_script_run",
            br"(*asr:.+)",
            "a\u{0430}".as_bytes(),
            CompileOptions::UTF,
        ),
        (
            "non_atomic_la",
            br"(?*(a+))\1\1b",
            b"aab",
            CompileOptions::EMPTY,
        ),
        (
            "scan_substring",
            br"(\w+)(*scan_substring:(1)^123$)",
            b"123y",
            CompileOptions::EMPTY,
        ),
        (
            "ext_char_class",
            br"(?[[a-z] - [aeiou]])+",
            b"abcdfgh",
            CompileOptions::UTF,
        ),
        (
            "fast_repeat_byte_greedy",
            br"a+ab",
            b"aaaaaaab",
            CompileOptions::EMPTY,
        ),
        (
            "fast_repeat_byte_lazy",
            br"a+?b",
            b"aaaaab",
            CompileOptions::EMPTY,
        ),
        (
            "fast_repeat_byte_bounded",
            br"a{2,5}?b",
            b"aaaab",
            CompileOptions::EMPTY,
        ),
        (
            "fast_repeat_bitset_greedy",
            br"\w+\d",
            b"hello42",
            CompileOptions::EMPTY,
        ),
        (
            "fast_repeat_bitset_lazy",
            br"[a-z]+?c",
            b"abcbcd",
            CompileOptions::EMPTY,
        ),
        (
            "fast_repeat_auto_possess",
            br"\d+\s+\w+",
            b"12345   world",
            CompileOptions::EMPTY,
        ),
        (
            "req_byte_miss",
            br".*needle",
            b"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
            CompileOptions::EMPTY,
        ),
        (
            "req_byte_hit",
            br".*needle",
            b"zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzneedle",
            CompileOptions::EMPTY,
        ),
    ];

    for &(name, pat, sub, copts) in cases {
        let code = Code::compile(pat, copts, Newline::Lf, Bsr::Unicode)
            .unwrap_or_else(|e| panic!("compile `{name}` failed: {e}"));
        let (r1, _) = run_budget(&code, sub, 0, MatchOptions::EMPTY, Limits::default(), 1);
        let (r7, _) = run_budget(&code, sub, 0, MatchOptions::EMPTY, Limits::default(), 7);
        let (rmax, _) = run_budget(
            &code,
            sub,
            0,
            MatchOptions::EMPTY,
            Limits::default(),
            u32::MAX,
        );

        assert_eq!(r1, rmax, "case `{name}`: budget=1 != budget=MAX");
        assert_eq!(r7, rmax, "case `{name}`: budget=7 != budget=MAX");

        // Also assert ERLYRE01 binary round-trip produces identical results.
        let encoded = code.to_bytes();
        let decoded = Code::from_bytes(&encoded).expect("ERLYRE01 decode");
        assert_eq!(code, decoded, "case `{name}`: ERLYRE01 IR mismatch");
        let (rdec, _) = run_budget(&decoded, sub, 0, MatchOptions::EMPTY, Limits::default(), 7);
        assert_eq!(rdec, rmax, "case `{name}`: decoded execution mismatch");
    }
}

/// Differential test comparing `erly-pcre2` directly against pinned OTP 29.1.2 (`erl` `re:run/3`).
///
/// Runs all vectors in a single bounded Erlang VM invocation to stay fast (<0.5s).
/// If no pinned OTP installation is available in this environment, skips cleanly.
#[test]
fn differential_against_live_otp_29_pcre2() {
    let Ok(otp) = OtpInstallation::discover() else {
        return;
    };

    struct VecCase {
        name: &'static str,
        pattern: &'static str,
        subject: &'static str,
        utf: bool,
        ucp: bool,
        caseless: bool,
        multiline: bool,
        dotall: bool,
        newline: Newline,
        bsr: Bsr,
    }

    let c = |name, pattern, subject| VecCase {
        name,
        pattern,
        subject,
        utf: false,
        ucp: false,
        caseless: false,
        multiline: false,
        dotall: false,
        newline: Newline::Lf,
        bsr: Bsr::Unicode,
    };

    let cases: Vec<VecCase> = vec![
        // Recursion & subroutines
        c("rec_balanced", r"\((?:[^()]|(?R))*\)", "xx(a(b(c))d)yy"),
        c("rec_zero", r"\((?:[^()]|(?0))*\)", "(1(2)3)"),
        c("sub_cap_restore", r"(?<w>[a-z]+)-(?&w)", "abc-def"),
        c("sub_py_call", r"(?P<w>[a-z]+)-(?P>w)", "abc-def"),
        c("sub_g_angle", r"(?<w>[a-z]+)-\g<w>", "foo-bar"),
        c("sub_g_quote", r"(?<w>[a-z]+)-\g'w'", "foo-bar"),
        c("sub_rel_fwd_back", r"(?+1)-([0-9]+)-(?-1)", "12-34-56"),
        c("rec_outer_cap", r"(a(?1)?b)", "aabb"),
        c("define_sub", r"(?(DEFINE)(?<d>\d+))(?&d)-(?&d)", "123-456"),
        c("cond_R_match", r"(?<p>a(?(R)x|(?&p)y))", "aaxy"),
        c("cond_R1_match", r"(a(?(R1)x|(?1)y))", "aaxy"),
        c("cond_R_named", r"(?<p>a(?(R&p)x|(?&p)y))", "aaxy"),
        c("cond_ver_ge_ok", r"(?(VERSION>=10.47)yes|no)", "yes"),
        c("cond_ver_ge_hi", r"(?(VERSION>=10.48)yes|no)", "no"),
        c("cond_ver_eq_ok", r"(?(VERSION=10.47)yes|no)", "yes"),
        // Backtracking control verbs & scoping
        c("verb_accept_top", r"a(*ACCEPT)b", "abc"),
        c("verb_accept_sub", r"(?(DEFINE)(a(*ACCEPT)x))(?1)b", "ab"),
        c("verb_fail", r"a(*FAIL)|a", "a"),
        c("verb_f_short", r"a(*F)b|ab", "ab"),
        c("verb_prune_nomatch", r"a(*PRUNE)c|ab", "aab"),
        c("verb_prune_in_pos_la", r"(?=a(*PRUNE)c)ab|ab", "ab"),
        c("verb_prune_in_neg_la", r"(?!a(*PRUNE)c|ab)ab", "ab"),
        c(
            "verb_prune_in_sub",
            r"(?(DEFINE)(a(*PRUNE)c))(?1)ab|ab",
            "ab",
        ),
        c("verb_prune_in_atomic", r"(?>a(*PRUNE)c)ab|ab", "ab"),
        c("verb_skip", r"a+(*SKIP)c|b", "aaab"),
        c("verb_skip_in_pos_la", r"(?=a(*SKIP)c)ab|b", "ab"),
        c("verb_skip_in_neg_la", r"(?!a(*SKIP)c)ab", "ab"),
        c("verb_skip_in_sub", r"(?(DEFINE)(a(*SKIP)c))(?1)ab|ab", "ab"),
        c("verb_skip_mark", r"a(*:m)a+(*SKIP:m)c|a+b", "aaab"),
        c("verb_then_inner", r"(a(*THEN)c|ab)", "ab"),
        c("verb_then_skip_bt", r"(a+(*THEN)c|a+b)", "aab"),
        c("verb_then_outer", r"(?:(a(*THEN)b|ax)y|ac)", "ac"),
        c("verb_then_in_pos_la", r"(?=a(*THEN)c)ab|ab", "ab"),
        c("verb_then_in_sub", r"(?(DEFINE)(a(*THEN)c))(?1)ab|ab", "ab"),
        c("verb_commit_pos_la", r"(?=a(*COMMIT)c)|ab", "aab"),
        c("verb_commit_neg_la", r"(?!a(*COMMIT)c)a", "aab"),
        c("verb_commit_opt", r"(*COMMIT)a", "ba"),
        c("verb_commit_no_opt", r"(*NO_START_OPT)(*COMMIT)a", "ba"),
        // Verb-form assertions, non-atomic lookarounds, scan_substring
        c("verb_pla", r"(*pla:(a+))\1\1b", "aab"),
        c("verb_napla", r"(*napla:(a+))\1\1b", "aab"),
        c("short_napla", r"(?*(a+))\1\1b", "aab"),
        c("verb_nla", r"(*nla:foo)bar", "bar"),
        c("verb_plb", r"(*plb:foo)bar", "foobar"),
        c("verb_nlb", r"(*nlb:x)bar", "foobar"),
        c("verb_atomic", r"(*atomic:a+)a", "aaa"),
        c("scan_sub_end", r"(\w+)(*scan_substring:(1)^123$)", "123y"),
        c("scan_sub_named", r"(?<t>\w+)(*scs:(<t>)\d+)", "foo123bar"),
        // Extended character classes
        VecCase {
            utf: true,
            ..c("ext_cc_sub", r"(?[[a-z] - [aeiou]])", "b")
        },
        VecCase {
            utf: true,
            ..c("ext_cc_sub_no", r"(?[[a-z] - [aeiou]])", "e")
        },
        VecCase {
            utf: true,
            ..c("ext_cc_and", r"(?[\p{Greek} & \p{Lu}])", "Ω")
        },
        VecCase {
            utf: true,
            ..c("ext_cc_xor_hit", r"(?[[a-c] ^ [b-d]])", "d")
        },
        VecCase {
            utf: true,
            ..c("ext_cc_xor_no", r"(?[[a-c] ^ [b-d]])", "c")
        },
        VecCase {
            utf: true,
            ..c("ext_cc_not", r"(?[!([a-z] + [0-9])])", "!")
        },
        // Script runs
        VecCase {
            utf: true,
            ..c("sr_lat_cyr", r"(*sr:.+)", "a\u{0430}")
        },
        VecCase {
            utf: true,
            ..c("asr_lat_cyr", r"(*asr:.+)", "a\u{0430}")
        },
        VecCase {
            utf: true,
            ..c("sr_han_hira", r"(*sr:.+)", "\u{6F22}\u{3042}\u{30A2}")
        },
        VecCase {
            utf: true,
            ..c("sr_hira_hang", r"(*sr:.+)", "\u{3042}\u{AC00}")
        },
        VecCase {
            utf: true,
            ..c("sr_two_digits", r"(*sr:.+)", "1\u{0661}")
        },
        // Auto-possess, fast repeats, dotstar anchoring, lookbehind, branch reset, Unicode 16
        c("ap_disjoint", r"\d+\s+\w+", "123  abc"),
        c("ap_no_ap", r"(*NO_AUTO_POSSESS)\d+\s+\w+", "123  abc"),
        c("repeat_lazy_bounds", r"a{2,5}?b", "aaaab"),
        c("dotstar_ml", r".*foo", "abc\nbarfoo"),
        VecCase {
            dotall: true,
            ..c("dotstar_dotall", r".*foo", "abc\nbarfoo")
        },
        c("var_lb_ba_a", r"(?<=(ba|a))c", "bac"),
        c("var_lb_a_ba", r"(?<=(a|ba))c", "bac"),
        c("var_lb_quant", r"(?<=(a{1,3}))b", "aaab"),
        c("branch_reset_asym", r"(?|(a)(b)|(c))(d)", "cd"),
        c("nullable_star", r"(|a)*b", "ab"),
        VecCase {
            utf: true,
            ucp: true,
            ..c("ucp_word", r"\w+", "café_123")
        },
        VecCase {
            utf: true,
            ..c("grapheme_zwj", r"\X", "👨‍👩‍👧‍👦")
        },
        VecCase {
            utf: true,
            ..c("grapheme_incb", r"\X", "\u{0915}\u{094D}\u{0915}")
        },
        VecCase {
            utf: true,
            caseless: true,
            ..c("caseless_turkish", r"(*TURKISH_CASING)I", "\u{0131}")
        },
        VecCase {
            newline: Newline::CrLf,
            ..c("crlf_dot_pair", r".", "\r\n")
        },
        VecCase {
            multiline: true,
            newline: Newline::Cr,
            ..c("cr_ml", r"^b", "a\rb")
        },
        VecCase {
            utf: true,
            bsr: Bsr::AnyCrLf,
            ..c("bsr_anycrlf_vt", r"\R", "\x0B")
        },
        // Single-loop counted repeats (nullable, conditional, greedy/lazy/possessive, nested)
        c("counted_1_3_null_a", r"(a|){1,3}", "aa"),
        c("counted_2_4_null_a", r"(a|){2,4}", "a"),
        c("counted_2_inf_null_a", r"(a|){2,}", "a"),
        c("counted_2_inf_lazy_aa", r"(a|){2,}?b", "aab"),
        c("counted_2_4_lazy_aa", r"(a|){2,4}?b", "aab"),
        c("counted_cond_0_4", r"(?(1)b|(a?)){0,4}", "b"),
        c("counted_cond_1_4", r"(?(1)b|(a?)){1,4}", "b"),
        c("counted_cond_2_4", r"(?(1)b|(a?)){2,4}", "b"),
        c("counted_cond_2_inf", r"(?(1)b|(a?)){2,}", "b"),
        c("counted_cond_3_5_miss", r"(?(1)b|(a?)){3,5}", "b"),
        c(
            "counted_iter2_empty_inf",
            r"(?(1)b|(?(2)(c?)|(a))){2,}",
            "ab",
        ),
        c(
            "counted_iter2_empty_2_4",
            r"(?(1)b|(?(2)(c?)|(a))){2,4}",
            "ab",
        ),
        c(
            "counted_iter2_empty_inf_lazy",
            r"(?(1)b|(?(2)(c?)|(a))){2,}?bb$",
            "abbb",
        ),
        c(
            "counted_iter2_empty_2_4_lazy",
            r"(?(1)b|(?(2)(c?)|(a))){2,4}?bb$",
            "abbb",
        ),
        c("counted_bt_1_3", r"(ab|a){1,3}b", "aab"),
        c("counted_bt_2_4", r"(ab|a){2,4}b", "aaab"),
        c("counted_bt_2_inf", r"(ab|a){2,}b", "aaab"),
        c("counted_bt_2_4_lazy", r"(a|ab){2,4}?c", "aabc"),
        c("counted_poss_1_2", r"(a|ab){1,2}+c", "abc"),
        c("counted_sub_call", r"((?:a){2,3})-(?1)", "aa-aaa"),
        c(
            "counted_nested_1_2",
            r"(?:(?:(?:(?:(?:a){1,2}){1,2}){1,2}){1,2}){1,2}",
            "aaaa",
        ),
        c(
            "counted_nested_2_inf_hit",
            r"(?:(?:(?:a){2,}){2,}){2,}",
            "aaaaaaaa",
        ),
        c(
            "counted_nested_2_inf_miss",
            r"(?:(?:(?:a){2,}){2,}){2,}",
            "aaaaaaa",
        ),
        // Inline `(*LIMIT_RECURSION=N)` and duplicate inline `(*LIMIT_*=N)` last-one-wins
        c(
            "limit_rec_2_err",
            r"(*NO_START_OPT)(*LIMIT_RECURSION=2)(a|a)+b",
            "aaaaaaac",
        ),
        c(
            "limit_rec_dup_hi",
            r"(*NO_START_OPT)(*LIMIT_RECURSION=2)(*LIMIT_RECURSION=200)(a|a)+b",
            "aaaaaaac",
        ),
        c(
            "limit_rec_dup_lo",
            r"(*NO_START_OPT)(*LIMIT_RECURSION=200)(*LIMIT_RECURSION=2)(a|a)+b",
            "aaaaaaac",
        ),
        c(
            "limit_depth_rec_mix",
            r"(*NO_START_OPT)(*LIMIT_DEPTH=2)(*LIMIT_RECURSION=200)(a|a)+b",
            "aaaaaaac",
        ),
        c(
            "limit_match_dup_hi",
            r"(*NO_START_OPT)(*LIMIT_MATCH=5)(*LIMIT_MATCH=20000)(a+)+b",
            "aaaaaaaaac",
        ),
        c(
            "limit_match_dup_lo",
            r"(*NO_START_OPT)(*LIMIT_MATCH=20000)(*LIMIT_MATCH=5)(a+)+b",
            "aaaaaaaaac",
        ),
    ];

    // Build a single Erlang expression evaluating every case and printing `idx:Result\n`.
    let mut erl_items = Vec::with_capacity(cases.len());
    for (idx, tc) in cases.iter().enumerate() {
        let pat_bin = erlang_binary_literal(tc.pattern.as_bytes());
        let sub_bin = erlang_binary_literal(tc.subject.as_bytes());
        let mut opts = Vec::new();
        if tc.utf {
            opts.push("unicode");
        }
        if tc.ucp {
            opts.push("ucp");
        }
        if tc.caseless {
            opts.push("caseless");
        }
        if tc.multiline {
            opts.push("multiline");
        }
        if tc.dotall {
            opts.push("dotall");
        }
        opts.push(match tc.newline {
            Newline::Cr => "{newline, cr}",
            Newline::Lf => "{newline, lf}",
            Newline::CrLf => "{newline, crlf}",
            Newline::Any => "{newline, any}",
            Newline::AnyCrLf => "{newline, anycrlf}",
            Newline::Nul => "{newline, lf}",
        });
        opts.push(match tc.bsr {
            Bsr::Unicode => "bsr_unicode",
            Bsr::AnyCrLf => "bsr_anycrlf",
        });
        erl_items.push(format!(
            "{{{idx}, {pat_bin}, {sub_bin}, [{}]}}",
            opts.join(", ")
        ));
    }

    let eval_src = format!(
        "Cases = [{}], \
         lists:foreach(fun({{Idx, Pat, Sub, Opts}}) -> \
           {{ok, MP}} = re:compile(Pat, Opts), \
           Res = re:run(Sub, MP, [report_errors, {{capture, all, index}}]), \
           io:format(\"~p:~p~n\", [Idx, Res]) \
         end, Cases), \
         halt().",
        erl_items.join(", ")
    );

    let mut cmd = Command::new(otp.executable("erl").expect("erl executable"));
    cmd.args(["-noshell", "-eval", &eval_src])
        .env("ERL_CRASH_DUMP", "/dev/null");
    let output = output_bounded(&mut cmd, Duration::from_secs(30));
    assert!(
        output.status.success(),
        "erl failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.len(),
        cases.len(),
        "expected one output line per case"
    );

    for (idx, tc) in cases.iter().enumerate() {
        let mut copts = CompileOptions::EMPTY;
        if tc.utf {
            copts |= CompileOptions::UTF;
        }
        if tc.ucp {
            copts |= CompileOptions::UCP;
        }
        if tc.caseless {
            copts |= CompileOptions::CASELESS;
        }
        if tc.multiline {
            copts |= CompileOptions::MULTILINE;
        }
        if tc.dotall {
            copts |= CompileOptions::DOTALL;
        }
        let code = Code::compile(tc.pattern.as_bytes(), copts, tc.newline, tc.bsr)
            .unwrap_or_else(|e| panic!("case `{}` compile failed: {e}", tc.name));
        let (res, _) = run_budget(
            &code,
            tc.subject.as_bytes(),
            0,
            MatchOptions::EMPTY,
            Limits::default(),
            7,
        );
        let ours_formatted = match res {
            Ok(None) => format!("{idx}:nomatch"),
            Ok(Some((caps, _))) => {
                // OTP trims trailing `{-1, 0}` unset captures from `{capture, all, index}`.
                let mut trimmed = caps.clone();
                while trimmed.len() > 1 && trimmed.last() == Some(&None) {
                    trimmed.pop();
                }
                let tuples: Vec<String> = trimmed
                    .into_iter()
                    .map(|slot| match slot {
                        Some((s, e)) => format!("{{{s},{}}}", e - s),
                        None => "{-1,0}".to_owned(),
                    })
                    .collect();
                format!("{idx}:{{match,[{}]}}", tuples.join(","))
            }
            Err(MatchError::MatchLimit) => format!("{idx}:{{error,match_limit}}"),
            Err(MatchError::DepthLimit) => format!("{idx}:{{error,match_limit_recursion}}"),
            Err(e) => panic!("case `{}` unexpected err: {e}", tc.name),
        };

        assert_eq!(
            ours_formatted, lines[idx],
            "OTP 29.1.2 differential mismatch on case `{}` (pat=`{}`, sub=`{}`)",
            tc.name, tc.pattern, tc.subject
        );
    }
}

fn erlang_binary_literal(bytes: &[u8]) -> String {
    let nums: Vec<String> = bytes.iter().map(|b| b.to_string()).collect();
    format!("<<{}>>", nums.join(","))
}

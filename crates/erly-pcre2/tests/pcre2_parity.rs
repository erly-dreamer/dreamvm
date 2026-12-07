//! PCRE2 10.47 & OTP 29.1.2 parity tests:
//! - `re_oracle.toml` differential vectors
//! - `earmark_parser` `(?|...)` branch-reset patterns
//! - Unicode 16.0.0 `\p`/`\P`/`\X` + UCP shorthands + caseless/Turkish/restrict
//! - `DUPNAMES` vs inline `(?J)` option-reflection contract
//! - All 6 `Newline` modes and both `Bsr` modes
//! - Raw non-UTF byte mode & `NEVER_UTF`
//! - Lookbehinds, conditionals, escapes, and error diagnostics

use erly_pcre2::{Bsr, Code, CompileOptions, Limits, MatchOptions, MatchState, Newline, Step};

fn find(
    pattern: &[u8],
    subject: &[u8],
    compile_opts: CompileOptions,
    newline: Newline,
    bsr: Bsr,
    match_opts: MatchOptions,
    offset: usize,
) -> Option<Vec<Option<(usize, usize)>>> {
    let code = Code::compile(pattern, compile_opts, newline, bsr)
        .unwrap_or_else(|e| panic!("compile `{}` failed: {e}", String::from_utf8_lossy(pattern)));
    find_code(&code, subject, match_opts, offset)
}

fn find_code(
    code: &Code,
    subject: &[u8],
    match_opts: MatchOptions,
    offset: usize,
) -> Option<Vec<Option<(usize, usize)>>> {
    let mut state = MatchState::new(code.capture_count() + 1);
    state.reset(code, offset, match_opts, Limits::default());
    loop {
        match state.step(code, subject, 100_000) {
            Step::Match { .. } => {
                return Some(
                    state.captures().as_slice()[..=code.capture_count() as usize].to_vec(),
                );
            }
            Step::NoMatch { .. } => return None,
            Step::Yielded { .. } => continue,
            Step::Error(e, _) => panic!("unexpected match error: {e}"),
        }
    }
}

fn find_all(code: &Code, subject: &[u8]) -> Vec<Vec<Option<(usize, usize)>>> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    let mut extra = MatchOptions::EMPTY;
    while offset <= subject.len() {
        let Some(caps) = find_code(code, subject, extra, offset) else {
            break;
        };
        let (s, e) = caps[0].expect("group 0 always set");
        out.push(caps);
        if s == e {
            if e >= subject.len() {
                break;
            }
            // Match OTP/PCRE2 global loop: retry at same offset with NOTEMPTY_ATSTART,
            // or advance by one char if no non-empty match exists there.
            if let Some(non_empty) = find_code(
                code,
                subject,
                MatchOptions::NOTEMPTY_ATSTART | MatchOptions::ANCHORED,
                e,
            ) {
                let (_, ne_end) = non_empty[0].expect("group 0");
                out.push(non_empty);
                offset = ne_end;
                extra = MatchOptions::EMPTY;
                continue;
            }
            offset = e + 1;
            if code.options().contains(CompileOptions::UTF) {
                while offset < subject.len() && (subject[offset] & 0xC0) == 0x80 {
                    offset += 1;
                }
            }
            extra = MatchOptions::EMPTY;
        } else {
            offset = e;
            extra = MatchOptions::EMPTY;
        }
    }
    out
}

#[test]
fn version_matches_otp_29_pcre2() {
    assert_eq!(erly_pcre2::version(), "10.47 2025-10-21");
}

#[test]
fn re_oracle_toml_vectors_match_otp_29() {
    let def = |pat: &str, sub: &str| {
        find(
            pat.as_bytes(),
            sub.as_bytes(),
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0,
        )
    };

    // Lookahead
    assert_eq!(def("foo(?=bar)", "foobar"), Some(vec![Some((0, 3))]));
    assert_eq!(def("foo(?=bar)", "foobaz"), None);
    assert_eq!(def("foo(?!bar)", "foobaz"), Some(vec![Some((0, 3))]));

    // Lookbehind
    assert_eq!(def("(?<=foo)bar", "foobar"), Some(vec![Some((3, 6))]));
    assert_eq!(def("(?<!x)bar", "foobar"), Some(vec![Some((3, 6))]));

    // Backreferences
    assert_eq!(
        def(r"(\w+)\s\1", "hello hello"),
        Some(vec![Some((0, 11)), Some((0, 5))])
    );
    assert_eq!(def(r"(\w+)\s\1", "hello world"), None);

    // Named groups
    let code_y = Code::compile(
        br"(?<y>\d{4})",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("compile");
    let mut st = MatchState::new(2);
    st.reset(&code_y, 0, MatchOptions::EMPTY, Limits::default());
    assert!(matches!(
        st.step(&code_y, b"year2024", 10_000),
        Step::Match { .. }
    ));
    assert_eq!(st.captures().get_by_name(&code_y, "y"), Some((4, 8)));

    // Global + lookaround
    let code_g1 = Code::compile(br"a.b", CompileOptions::EMPTY, Newline::Lf, Bsr::Unicode).unwrap();
    assert_eq!(find_all(&code_g1, b"aXbYb"), vec![vec![Some((0, 3))]]);

    let code_g2 = Code::compile(
        br"a(?=\d)",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    assert_eq!(
        find_all(&code_g2, b"a1a2a3"),
        vec![vec![Some((0, 1))], vec![Some((2, 3))], vec![Some((4, 5))],]
    );
    assert_eq!(def("abc(?=abc)", "abcabc"), Some(vec![Some((0, 3))]));

    // POSIX classes
    assert_eq!(def("[[:alpha:]]+", "abc123"), Some(vec![Some((0, 3))]));
    assert_eq!(def("[[:digit:]]+", "abc123"), Some(vec![Some((3, 6))]));
    assert_eq!(def("[[:^alpha:]]+", "abc123"), Some(vec![Some((3, 6))]));
    assert_eq!(
        def("[[:alpha:][:digit:]]+", "ab12!"),
        Some(vec![Some((0, 4))])
    );

    // \Q...\E quoting
    assert_eq!(def(r"a\Q.\Eb", "a.b"), Some(vec![Some((0, 3))]));
    assert_eq!(def(r"\Qa.+b\E", "a.+b"), Some(vec![Some((0, 4))]));
    assert_eq!(def(r"a\Q.b", "a.b"), Some(vec![Some((0, 3))]));
    assert_eq!(def(r"\Q*\E", "x*y"), Some(vec![Some((1, 2))]));
    assert_eq!(def(r"\Q(?R)\E", "(?R)"), Some(vec![Some((0, 4))]));

    // Atomic groups & possessive quantifiers
    assert_eq!(def("(?>a)bc", "abc"), Some(vec![Some((0, 3))]));
    assert_eq!(def("a++", "aaa"), Some(vec![Some((0, 3))]));
    assert_eq!(def("a*+b", "aaab"), Some(vec![Some((0, 4))]));
    assert_eq!(def("a++a", "aaa"), None);
    assert_eq!(def("(a|ab)++c", "abc"), None);

    // Conditionals
    assert_eq!(
        def("(a)(?(1)b|c)", "ab"),
        Some(vec![Some((0, 2)), Some((0, 1))])
    );

    // \K
    assert_eq!(def(r"foo\Kbar", "foobar"), Some(vec![Some((3, 6))]));

    // Unicode properties
    assert_eq!(
        find(
            br"\p{L}+",
            b"abc123",
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            br"\p{N}+",
            b"abc123",
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((3, 6))])
    );

    // Named backreferences
    assert_eq!(
        def(r"(?<n>foo)\k<n>", "foofoo"),
        Some(vec![Some((0, 6)), Some((0, 3))])
    );
    assert_eq!(
        def(r"(?P<n>foo)(?P=n)", "foofoo"),
        Some(vec![Some((0, 6)), Some((0, 3))])
    );
    assert_eq!(
        def(r"(?'n'foo)\k'n'\k{n}\g{n}", "foofoofoofoo"),
        Some(vec![Some((0, 12)), Some((0, 3))])
    );

    // Inline flags & comments
    assert_eq!(def("(?i)foo", "FOO"), Some(vec![Some((0, 3))]));
    assert_eq!(def("(?i:foo)bar", "FOObar"), Some(vec![Some((0, 6))]));
    assert_eq!(def("(?i:foo)bar", "FOOBAR"), None);
    assert_eq!(def("a(?#comment)b", "ab"), Some(vec![Some((0, 2))]));
}

#[test]
fn earmark_parser_branch_reset_patterns() {
    // Earmark-style link/reference title matching with branch reset `(?|...)`:
    // both double-quoted, single-quoted, and parenthesized titles land in group 1.
    let title_pat = br#"^(?|"(?<t>[^"]*)"|'(?<t>[^']*)'|\((?<t>[^)]*)\))$"#;
    let code = Code::compile(title_pat, CompileOptions::UTF, Newline::Lf, Bsr::Unicode)
        .expect("branch-reset identical name on same group number compiles without DUPNAMES");
    assert_eq!(code.capture_count(), 1);
    assert_eq!(
        find_code(&code, br#""hello""#, MatchOptions::EMPTY, 0),
        Some(vec![Some((0, 7)), Some((1, 6))])
    );
    assert_eq!(
        find_code(&code, b"'world'", MatchOptions::EMPTY, 0),
        Some(vec![Some((0, 7)), Some((1, 6))])
    );
    assert_eq!(
        find_code(&code, b"(paren)", MatchOptions::EMPTY, 0),
        Some(vec![Some((0, 7)), Some((1, 6))])
    );

    // Asymmetric branch counts inside `(?|...)`: following group gets `max` + 1.
    let asym = Code::compile(
        br"(?|(a)(b)|(c))(d)",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("compile");
    assert_eq!(asym.capture_count(), 3);
    assert_eq!(
        find_code(&asym, b"abd", MatchOptions::EMPTY, 0),
        Some(vec![Some((0, 3)), Some((0, 1)), Some((1, 2)), Some((2, 3))])
    );
    assert_eq!(
        find_code(&asym, b"cd", MatchOptions::EMPTY, 0),
        Some(vec![Some((0, 2)), Some((0, 1)), None, Some((1, 2))])
    );
}

#[test]
fn dupnames_option_vs_inline_j_flag() {
    // Without DUPNAMES or (?J), duplicate names on different group numbers fail.
    assert!(
        Code::compile(
            br"(?<a>x)|(?<a>y)",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode
        )
        .is_err()
    );

    // Inline `(?J)` allows duplicate names, but MUST NOT set `CompileOptions::DUPNAMES`
    // on `Code::options()` (so OTP `re:inspect/2` semantics match).
    let code_j = Code::compile(
        br"(?J)(?<a>x)|(?<a>y)",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("(?J) compiles");
    assert!(!code_j.options().contains(CompileOptions::DUPNAMES));
    let names_j: Vec<(&str, u32)> = code_j.names().iter().collect();
    assert_eq!(names_j, vec![("a", 1), ("a", 2)]);

    // Explicit `CompileOptions::DUPNAMES` sets the flag on `Code::options()`.
    let code_dup = Code::compile(
        br"(?<a>x)|(?<a>y)",
        CompileOptions::DUPNAMES,
        Newline::Lf,
        Bsr::Unicode,
    )
    .expect("DUPNAMES compiles");
    assert!(code_dup.options().contains(CompileOptions::DUPNAMES));
    let mut state = MatchState::new(code_dup.capture_count() + 1);
    state.reset(&code_dup, 0, MatchOptions::EMPTY, Limits::default());
    assert!(matches!(
        state.step(&code_dup, b"y", 10_000),
        Step::Match { .. }
    ));
    assert_eq!(state.captures().get_by_name(&code_dup, "a"), Some((0, 1)));
}

#[test]
fn unicode_16_properties_ucp_and_grapheme_clusters() {
    let utf_ucp = CompileOptions::UTF | CompileOptions::UCP;

    // General Categories, Scripts, Script Extensions, Bidi_Class, Binary properties.
    assert!(
        find(
            br"\p{Lu}",
            "Ä".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"\p{L&}",
            "ǅ".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    ); // Titlecase Lt
    assert!(
        find(
            br"\p{Emoji}",
            "😀".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"\p{Extended_Pictographic}",
            "🚀".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"\p{Bidi_Class:R}",
            "א".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"\p{bc=AL}",
            "ب".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"\p{InCB}",
            "\u{094D}".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );

    // Bare `\p{Greek}` uses Script_Extensions (`scx`); `\p{sc:Greek}` uses Script (`sc`).
    // U+0342 COMBINING GREEK PERISPOMENI has sc=Inherited, scx={Grek}.
    let perispomeni = "\u{0342}".as_bytes();
    assert!(
        find(
            br"\p{Greek}",
            perispomeni,
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"\p{scx:Greek}",
            perispomeni,
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"\p{sc:Greek}",
            perispomeni,
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_none()
    );

    // PCRE2 10.47 shorthand rules:
    // - \h includes U+180E
    assert!(
        find(
            br"\h",
            "\u{180E}".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    // - \s under UCP includes U+180E, VT (0x0B), NEL (U+0085), U+2028
    for s in ["\u{000B}", "\u{0085}", "\u{180E}", "\u{2028}"] {
        assert!(
            find(
                br"\s",
                s.as_bytes(),
                utf_ucp,
                Newline::Lf,
                Bsr::Unicode,
                MatchOptions::EMPTY,
                0
            )
            .is_some()
        );
    }
    // - \w under UCP includes L | N | Mn | Pc (e.g., U+0300 Mn, U+203F Pc, U+0660 Nd)
    for s in ["é", "\u{0300}", "\u{203F}", "\u{0660}"] {
        assert!(
            find(
                br"\w",
                s.as_bytes(),
                utf_ucp,
                Newline::Lf,
                Bsr::Unicode,
                MatchOptions::EMPTY,
                0
            )
            .is_some()
        );
    }
    // - \d under UCP matches Arabic-Indic digit U+0660 (Nd), NOT ASCII-only without UCP.
    assert!(
        find(
            br"\d",
            "\u{0660}".as_bytes(),
            utf_ucp,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"\d",
            "\u{0660}".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_none()
    );
    // - [[:xdigit:]] under UCP matches fullwidth 0 (U+FF10), [[:punct:]] matches `+`
    assert!(
        find(
            br"[[:xdigit:]]",
            "\u{FF10}".as_bytes(),
            utf_ucp,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"[[:punct:]]",
            b"+",
            utf_ucp,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );

    // \X UAX #29 Extended Grapheme Clusters:
    let x_code = Code::compile(br"\X", CompileOptions::UTF, Newline::Lf, Bsr::Unicode).unwrap();
    // 1. ZWJ family emoji (25 UTF-8 bytes) = 1 cluster
    let family = "👨‍👩‍👧‍👦".as_bytes();
    assert_eq!(
        find_code(&x_code, family, MatchOptions::EMPTY, 0),
        Some(vec![Some((0, family.len()))])
    );
    // 2. Devanagari Ka + Virama + Ka: PCRE2 10.47 (OTP 29.1.2) matches Ka + Virama (6 bytes)
    //    because PCRE2 10.47's \X implements UAX #29 without GB9c.
    let conjunct = "\u{0915}\u{094D}\u{0915}".as_bytes();
    assert_eq!(
        find_code(&x_code, conjunct, MatchOptions::EMPTY, 0),
        Some(vec![Some((0, 6))])
    );
    // 3. Regional Indicator pairs: two flags = 2 clusters of 8 bytes each
    let flags = "🇺🇸🇬🇧".as_bytes();
    assert_eq!(
        find_all(&x_code, flags),
        vec![vec![Some((0, 8))], vec![Some((8, 16))]]
    );
    // 4. Hangul Jamo L + V + T = 1 cluster
    let hangul = "\u{1100}\u{1161}\u{11A8}".as_bytes();
    assert_eq!(
        find_code(&x_code, hangul, MatchOptions::EMPTY, 0),
        Some(vec![Some((0, hangul.len()))])
    );
    // 5. CRLF = 1 cluster
    assert_eq!(
        find_code(&x_code, b"\r\na", MatchOptions::EMPTY, 0),
        Some(vec![Some((0, 2))])
    );
}

#[test]
fn caseless_unicode_restrict_and_turkish() {
    let utf_i = CompileOptions::UTF | CompileOptions::CASELESS;

    // Kelvin sign U+212A matches ASCII 'k' normally
    assert!(
        find(
            br"k",
            "\u{212A}".as_bytes(),
            utf_i,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    // Greek sigma: Σ, σ, ς all match caselessly
    assert!(
        find(
            "Σ".as_bytes(),
            "ς".as_bytes(),
            utf_i,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );

    // (*CASELESS_RESTRICT) blocks cross-ASCII/non-ASCII folding
    assert!(
        find(
            br"(*CASELESS_RESTRICT)k",
            "\u{212A}".as_bytes(),
            utf_i,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_none()
    );
    assert!(
        find(
            br"(*CASELESS_RESTRICT)k",
            b"K",
            utf_i,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );

    // (*TURKISH_CASING): I <-> ı (U+0131), i <-> İ (U+0130), and I != i
    assert!(
        find(
            br"(*TURKISH_CASING)I",
            "\u{0131}".as_bytes(),
            utf_i,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"(*TURKISH_CASING)i",
            "\u{0130}".as_bytes(),
            utf_i,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_some()
    );
    assert!(
        find(
            br"(*TURKISH_CASING)I",
            b"i",
            utf_i,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .is_none()
    );
}

#[test]
fn newline_and_bsr_modes() {
    // Newline::CrLf strict: `.` matches bare CR and bare LF, rejects CRLF pair,
    // and unanchored bump-along skips CRLF as one unit.
    assert_eq!(
        find(
            br".",
            b"\r",
            CompileOptions::EMPTY,
            Newline::CrLf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 1))])
    );
    assert_eq!(
        find(
            br".",
            b"\n",
            CompileOptions::EMPTY,
            Newline::CrLf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 1))])
    );
    assert_eq!(
        find(
            br".",
            b"\r\n",
            CompileOptions::EMPTY,
            Newline::CrLf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        None
    );
    assert_eq!(
        find(
            br".",
            b"\r\n",
            CompileOptions::EMPTY,
            Newline::CrLf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            1
        ),
        Some(vec![Some((1, 2))])
    );

    // Newline::Cr
    assert_eq!(
        find(
            br"^b",
            b"a\rb",
            CompileOptions::MULTILINE,
            Newline::Cr,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((2, 3))])
    );
    assert_eq!(
        find(
            br"^b",
            b"a\nb",
            CompileOptions::MULTILINE,
            Newline::Cr,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        None
    );

    // Newline::Nul
    assert_eq!(
        find(
            br"^b",
            b"a\0b",
            CompileOptions::MULTILINE,
            Newline::Nul,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((2, 3))])
    );
    assert_eq!(
        find(
            br".",
            b"\0",
            CompileOptions::EMPTY,
            Newline::Nul,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        None
    );

    // Newline::Any with U+2028 LINE SEPARATOR
    assert_eq!(
        find(
            br"^b",
            "a\u{2028}b".as_bytes(),
            CompileOptions::UTF | CompileOptions::MULTILINE,
            Newline::Any,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((4, 5))])
    );

    // Bsr::Unicode vs Bsr::AnyCrLf for \R
    assert_eq!(
        find(
            br"\R",
            b"\x0B",
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 1))])
    );
    assert_eq!(
        find(
            br"\R",
            b"\x0B",
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::AnyCrLf,
            MatchOptions::EMPTY,
            0
        ),
        None
    );
    assert_eq!(
        find(
            br"(*BSR_ANYCRLF)\R",
            b"\r\n",
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 2))])
    );

    // Leading newline verbs
    let code_cr = Code::compile(
        br"(*CR)^b",
        CompileOptions::MULTILINE,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    assert_eq!(code_cr.newline(), Newline::Cr);
    assert_eq!(
        find_code(&code_cr, b"a\rb", MatchOptions::EMPTY, 0),
        Some(vec![Some((2, 3))])
    );
}

#[test]
fn raw_non_utf_bytes_and_never_utf() {
    // Raw non-UTF mode matches arbitrary bytes 0x80..=0xFF verbatim without UTF-8 validation.
    let raw_subject = [0x80u8, 0xFE, 0xFF, b'A'];
    assert_eq!(
        find(
            br"\xfe\xff",
            &raw_subject,
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((1, 3))])
    );
    assert_eq!(
        find(
            br"[\x80-\xff]+",
            &raw_subject,
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );

    // NEVER_UTF rejects CompileOptions::UTF at offset 0 and (*UTF)/(*UTF8) with
    // PCRE2's early error 174 at the offset just past the directive.
    for (pattern, options, offset) in [
        (
            &br"a"[..],
            CompileOptions::NEVER_UTF | CompileOptions::UTF,
            0,
        ),
        (&br"(*UTF)a"[..], CompileOptions::NEVER_UTF, 6),
        (&br"(*UTF8)a"[..], CompileOptions::NEVER_UTF, 7),
    ] {
        let err = Code::compile(pattern, options, Newline::Lf, Bsr::Unicode)
            .expect_err("NEVER_UTF forbids UTF");
        assert_eq!(
            (err.code, err.offset, err.message.as_str()),
            (174, offset, "using UTF is disabled by the application")
        );
    }
}

#[test]
fn lookbehind_branches_variable_length_and_limits() {
    // Variable-length lookbehind tries leftmost/longest first (matching PCRE2 10.47 / OTP 29.1.2).
    assert_eq!(
        find(
            br"(?<=(ba|a))c",
            b"bac",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((2, 3)), Some((0, 2))])
    );
    assert_eq!(
        find(
            br"(?<=(a|ba))c",
            b"bac",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((2, 3)), Some((0, 2))])
    );

    // Bounded variable-length lookbehind (including subjects shorter than max_chars)
    assert_eq!(
        find(
            br"(?<=(a{1,3}))b",
            b"aaab",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((3, 4)), Some((0, 3))])
    );
    assert_eq!(
        find(
            br"(?<=(a{1,3}))b",
            b"aab",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((2, 3)), Some((0, 2))])
    );
    assert_eq!(
        find(
            br"(?<=ab?)c",
            b"ac",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((1, 2))])
    );
    assert_eq!(
        find(
            br"(?<=ab?)c",
            b"abc",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((2, 3))])
    );

    // max_lookbehind metadata
    let lb_code = Code::compile(
        br"(?<=a{1,5})b",
        CompileOptions::UTF,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    assert_eq!(lb_code.max_lookbehind(), 5);

    // Unbounded lookbehind fails cleanly at compile time; fixed-length lookbehinds allow up to
    // 65,535 chars (matching PCRE2 10.47), while variable-length lookbehinds cap branches at 255.
    assert!(
        Code::compile(
            br"(?<=a+)b",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode
        )
        .is_err()
    );
    let fixed_256 = Code::compile(
        br"(?<=a{256})b",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    assert_eq!(fixed_256.max_lookbehind(), 256);
    let mut sub_256 = vec![b'a'; 256];
    sub_256.push(b'b');
    assert_eq!(
        find(
            br"(?<=a{256})b",
            &sub_256,
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((256, 257))])
    );
    let mut sub_256_c = vec![b'a'; 256];
    sub_256_c.push(b'c');
    assert_eq!(
        find(
            br"(?<=a{256}|b)c",
            &sub_256_c,
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((256, 257))])
    );
    let var_err = Code::compile(
        br"(?<=a{256,257})b",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap_err();
    assert_eq!(
        var_err.message,
        "branch too long in variable-length lookbehind assertion"
    );
    let mixed_var_err = Code::compile(
        br"(?<=a{256}|a{1,2})c",
        CompileOptions::EMPTY,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap_err();
    assert_eq!(
        mixed_var_err.message,
        "branch too long in variable-length lookbehind assertion"
    );

    // Lookbehind at offset > 0 with UTF-8 multi-byte chars preceding start_offset
    assert_eq!(
        find(
            "(?<=é)x".as_bytes(),
            "éx".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            2
        ),
        Some(vec![Some((2, 3))])
    );
}

#[test]
fn conditionals_and_honest_phase2_errors() {
    // Conditional on assertion (positive & negative lookahead / lookbehind)
    assert_eq!(
        find(
            br"(?(?=foo)foobar|baz)",
            b"foobar",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 6))])
    );
    assert_eq!(
        find(
            br"(?(?=foo)foobar|baz)",
            b"baz",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            br"(?(?!foo)bar|foo)",
            b"bar",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            br"(?(?!foo)bar|foo)",
            b"foo",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            br"(?<a>x)?(?(<a>)y|z)",
            b"z",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 1)), None])
    );
    assert_eq!(
        find(
            br"(?<a>x)?(?(<a>)y|z)",
            b"xy",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 2)), Some((0, 1))])
    );

    // Unsupported PCRE2 escape sequences still return honest CompileErrors.
    for pat in [b"\\u0041".as_slice(), b"\\L", b"\\U", b"\\N{SPACE}"] {
        assert!(
            Code::compile(pat, CompileOptions::UTF, Newline::Lf, Bsr::Unicode).is_err(),
            "pattern `{}` should return an honest CompileError",
            String::from_utf8_lossy(pat)
        );
    }
}

#[test]
fn extended_and_extended_more_and_escapes() {
    assert_eq!(
        find(
            b"a b # comment\n c",
            b"abc",
            CompileOptions::EXTENDED,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            b"[a b]+",
            b"a b",
            CompileOptions::EXTENDED,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            b"[a b]+",
            b"a b",
            CompileOptions::EXTENDED_MORE,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 1))])
    );

    // Escapes: \xHH, \x{...}, \o{...}, \cA, \0, \a\e\f\n\r\t
    assert_eq!(
        find(
            br"\x41\x{3B1}\o{102}\cA\a\e\f\n\r\t",
            "AαB\x01\x07\x1B\x0C\n\r\t".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 11))])
    );

    // Unescaped `[` inside character class is literal in PCRE2 (used by OTP prim_tty).
    assert_eq!(
        find(
            br"[[a]+",
            b"[a[",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    // Literal leading `]` and `-` in character class
    assert_eq!(
        find(
            br"[]-]+",
            b"]-]",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    // \Q...\E inside character classes
    assert_eq!(
        find(
            br"[\Qa-z\E]+",
            b"a-z",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            br"[\Qa-z\E]",
            b"b",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        None
    );
    assert_eq!(
        find(
            br"[\Qa\E-\Qz\E]",
            b"m",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 1))])
    );
}

#[test]
fn anchors_word_boundaries_flags_and_backref_octal_disambiguation() {
    // Anchors: \A, \z, \Z, \G, NOTBOL, NOTEOL, DOLLAR_ENDONLY
    assert_eq!(
        find(
            br"\Afoo",
            b"foo",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::NOTBOL,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            br"^foo",
            b"foo",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::NOTBOL,
            0
        ),
        None
    );
    assert_eq!(
        find(
            br"foo$",
            b"foo\n",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            br"foo$",
            b"foo\n",
            CompileOptions::DOLLAR_ENDONLY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        None
    );
    assert_eq!(
        find(
            br"foo\Z",
            b"foo\n",
            CompileOptions::DOLLAR_ENDONLY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::NOTEOL,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            br"foo\z",
            b"foo\n",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        None
    );
    assert_eq!(
        find(
            br"\Gbar",
            b"foobar",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            3
        ),
        Some(vec![Some((3, 6))])
    );
    assert_eq!(
        find(
            br"\Gbar",
            b"foobar",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        None
    );

    // Word boundaries under ASCII vs UCP
    assert_eq!(
        find(
            br"\bcaf\x{e9}\b",
            "café!".as_bytes(),
            CompileOptions::UTF | CompileOptions::UCP,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 5))])
    );
    assert_eq!(
        find(
            br"\bcaf\x{e9}\b",
            "café!".as_bytes(),
            CompileOptions::UTF,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        None // Without UCP, 'é' and '!' are both non-ASCII-word, so no boundary between them!
    );

    // UNGREEDY swaps greedy/lazy but leaves possessive possessive
    assert_eq!(
        find(
            br"a+",
            b"aaa",
            CompileOptions::UNGREEDY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 1))])
    );
    assert_eq!(
        find(
            br"a+?",
            b"aaa",
            CompileOptions::UNGREEDY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );
    assert_eq!(
        find(
            br"a++",
            b"aaa",
            CompileOptions::UNGREEDY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 3))])
    );

    // NO_AUTO_CAPTURE: unnamed groups don't capture, named groups still do
    let nac = Code::compile(
        br"(foo)(?<x>bar)",
        CompileOptions::NO_AUTO_CAPTURE,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    assert_eq!(nac.capture_count(), 1);
    assert_eq!(
        find_code(&nac, b"foobar", MatchOptions::EMPTY, 0),
        Some(vec![Some((0, 6)), Some((3, 6))])
    );

    // Relative backrefs \g{-1} and \g-1
    assert_eq!(
        find(
            br"(a)(b)\g{-1}\g{-2}",
            b"abba",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 4)), Some((0, 1)), Some((1, 2))])
    );

    // \10 disambiguation: octal 010 (0x08) when < 10 groups, backref to group 10 when >= 10 groups
    assert_eq!(
        find(
            br"\10",
            b"\x08",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        ),
        Some(vec![Some((0, 1))])
    );
    assert_eq!(
        find(
            br"(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)\10",
            b"abcdefghijj",
            CompileOptions::EMPTY,
            Newline::Lf,
            Bsr::Unicode,
            MatchOptions::EMPTY,
            0
        )
        .map(|v| v[0]),
        Some(Some((0, 11)))
    );

    // NO_START_OPTIMIZE & metadata accessors
    let no_opt = Code::compile(
        br"needle",
        CompileOptions::NO_START_OPTIMIZE,
        Newline::Lf,
        Bsr::Unicode,
    )
    .unwrap();
    assert!(no_opt.byte_size() > 0);
    assert_eq!(no_opt.bsr(), Bsr::Unicode);
    assert_eq!(no_opt.newline(), Newline::Lf);
    assert_eq!(
        find_code(&no_opt, b"xxneedle", MatchOptions::EMPTY, 0),
        Some(vec![Some((2, 8))])
    );
    let st = MatchState::new(4);
    assert!(st.frame_bytes() > 0);
}

//! `re:` module BIFs.
//!
//! OTP's `re` is a PCRE2 wrapper. Its public NIF entry points in `re.beam`
//! retain `erlang:nif_error(undef)` stub bodies, so DREAM supplies those
//! entries through its own native BIFs.
//!
//! DREAM backs `re` with the pure-Rust `fancy-regex` crate. `fancy-regex`
//! delegates the RE2-expressible parts of a pattern to the `regex` crate's
//! fast path and runs its own backtracking VM only for the PCRE-only
//! constructs (lookahead, lookbehind, backreferences, conditionals).
//!
//! Behaviour vs OTP's PCRE2:
//!
//! - **Compiled patterns retain match-time options.** `anchored` starts at
//!   the requested offset and applies again at each global continuation.
//!   `notbol` and `noteol` apply to compiled patterns. Runtime newline and
//!   BSR conventions must agree with their compile-time settings; conflicting
//!   conventions and compile-only options raise `badarg`.
//! - **Nonempty matching retries alternatives at the same position.**
//!   `re:run("cat", "(|at)", [notempty])` captures `at`. The option
//!   `notempty_atstart` permits an empty match after the initial search offset;
//!   global matching uses this distinction to progress through empty matches.
//! - **Lookahead / lookbehind / backreferences / named groups work** --
//!   the PCRE constructs OTP code in the wild exercises are supported.
//! - **Subject is interpreted as UTF-8 when valid** (what OTP's `unicode`
//!   mode requires); `index`-capture offsets are byte offsets into the
//!   UTF-8 string, equal to byte offsets into the original binary. Non-
//!   UTF-8 subjects are decoded latin1 (byte == codepoint) and capture
//!   offsets are remapped back to byte offsets so `{Start, Length}` stays
//!   byte-accurate (matching OTP's non-`unicode` byte semantics).
//! - **`ucp` is honoured**: by default `\w`/`\d`/`\s` are ASCII-only (OTP's
//!   PCRE2 default, even under `unicode`); `ucp` widens them to the Unicode-
//!   property classes. DREAM ASCII-fies the classes unless `ucp` is set
//!   (`translate_ascii_classes`), matching OTP.
//! - **PCRE backreference spellings are translated**: `\g{name}`, `\k{name}`,
//!   `\g{N}`, `\g{-N}` -> `fancy-regex`'s delimited `\k<...>`
//!   (`translate_backrefs`); `\g<name>` subroutine calls and `(?P=name)`
//!   already round-trip.
//! - **`\R` (any-newline) is native and matches OTP's default `bsr_unicode`**
//!   set (CR, LF, CRLF, VT, FF, NEL, LS, PS) with no rewrite. `bsr_anycrlf`
//!   restricts it to CR/LF/CRLF via a pattern rewrite to `(?>\r\n|[\r\n])`
//!   (`translate_bsr_anycrlf`); `bsr_unicode` is the default.
//! - **Bare `$` and `\Z` follow PCRE2's default end-anchor semantics** ("end of
//!   subject, or immediately before a single trailing newline"). `fancy-regex`'s
//!   non-multiline `$` is `\z` (absolute end) and it has no `\Z`, so DREAM
//!   rewrites both to the zero-width lookahead `(?=\n?\z)`
//!   (`translate_dollar_anchors`). `dollar_endonly` restricts `$` to the
//!   absolute end (the rewrite is suppressed); `multiline` line-anchoring is
//!   untouched.
//! - **`dupnames` is honoured on the default path.** `fancy-regex` stores
//!   named groups in a map and drops the name from every duplicate but the
//!   last, so its own name table cannot answer the lookup -- but both groups
//!   are compiled and match exactly as PCRE2 does. DREAM parses the pattern
//!   for its own index->name table ([`pattern_group_names`]) and resolves a
//!   by-name capture to the first group of that name which PARTICIPATED in the
//!   match, which is `pcre2_substring_get_byname`'s rule.
//! - **PCRE character-class quirk `[` inside a class is translated.**
//!   PCRE treats `[` as always literal inside a class; `fancy-regex`
//!   (via the `regex` crate) reads `[[` as a nested set and rejects it.
//!   `translate_pcre_quirks` escapes bare `[` inside a class (and the
//!   redundant-but-harmless `]`-after-`[` case) before the engine sees
//!   the pattern. Needed for OTP's `prim_tty:ANSI_REGEXP`. A POSIX class
//!   `[:name:]` (e.g. `[[:alpha:]]`) is carved out (`posix_class_end`):
//!   `fancy-regex` supports POSIX classes natively, so escaping the inner
//!   `[` there would silently turn the class into a literal and `nomatch`.
//! - **`\Q...\E` quoting is expanded** (`translate_quote_blocks`).
//!   `fancy-regex` parse-errors on `\Q`; the quoted run is re-emitted as
//!   escaped literals so OTP/PCRE quoting (`\Qa.+b\E` matches `a.+b`
//!   literally) works. Runs before every pass that reads pattern syntax
//!   (only `extended` stripping, which copies quoted runs, runs earlier);
//!   recognises `\Q` inside character classes too, but not inside comments.
//!
//! ## The `c-pcre2` feature (default OFF) closes the C-only tail
//!
//! Everything in the unsupported-construct list below is the DEFAULT (pure-Rust
//! `fancy-regex`) behaviour. The opt-in `c-pcre2` Cargo feature routes the
//! genuinely C-only tail, namely `{newline, cr|any}`, strict `{newline, crlf}`,
//! `\X`, `(?R)`/`(?0)` recursion, subroutine/`(?(DEFINE)...)` calls, and
//! `dupnames`, to the same libpcre2 engine OTP's `re` is built on, matching OTP
//! byte for byte (see `re_pcre2.rs` and [`compile_engine`]). Everything
//! `fancy-regex` accepts (already oracle-verified identical to OTP) keeps the
//! fast pure-Rust path even with the feature on. The feature is FFI behind a
//! per-crate gate; the default build is unchanged. The paragraphs below
//! describe the default build's unsupported boundary.
//!
//! ## Unsupported-construct boundary (PCRE2 features the engine cannot do)
//!
//! `fancy-regex` covers most PCRE constructs OTP code exercises (lookaround,
//! backreferences, named groups, conditionals, atomic groups, possessive
//! quantifiers, `\K`, `\R`, POSIX classes, `\p{...}`, inline flags, comments,
//! all verified against OTP 29.1.2 in `tests/oracles/re_oracle.toml`). The
//! constructs it cannot do are surfaced as typed errors (`{error, _}` /
//! `badarg`), never a silent mismatch:
//!
//! - **`\X` (extended grapheme cluster)** needs the full UAX #29 segmentation
//!   algorithm (base + combining marks, ZWJ emoji, regional indicators, Hangul),
//!   which no pure-Rust regex engine expresses as a match construct. A partial
//!   base+marks approximation would silently diverge on emoji/RI/Hangul, so `\X`
//!   stays a `fancy-regex` parse error surfaced as `{error, _}` / `badarg`.
//! - **`{newline, cr}` and `{newline, any}`** -- see the `{newline, Type}` note.
//! - **PCRE2 recursion `(?R)`/`(?0)` and subroutine/DEFINE calls** -- below.
//!
//! The two whole-pattern constructs it cannot do honestly:
//!
//! - **Whole-pattern recursion `(?R)` / `(?0)` raises an HONEST compile
//!   error** (`reject_unsupported_pcre`). `fancy-regex` PARSES `(?R)` but does
//!   NOT recurse, so a balanced-paren pattern matches the WRONG span -- a
//!   silent wrong answer (the worst case). DREAM rejects it at compile time
//!   (`{error, {Reason, Pos}}`); on the inline run path it raises `badarg`,
//!   never a plausible but wrong `nomatch`. Probed OTP 29.0.5:
//!   `re:run("(a(b)c)","\\((?:[^()]|(?R))*\\)")` -> `{match,[{0,7}]}`.
//! - **Subroutine calls `(?1)`, `(?+1)`, `(?-1)`, `(?&name)`, `(?P>name)`
//!   fail to compile** (an honest `fancy-regex` parse error surfaced as
//!   `{error, _}`). OTP supports them; DREAM does not. This is a bounded gap,
//!   not a silent-mismatch risk -- no extra guard needed.
//!
//! ## Bounded known divergences (probed OTP 29.0.5, fixed where tractable)
//!
//! - **Named backref in a `re:replace` REPLACEMENT (`\g{name}`).** OTP's
//!   replacement grammar (`re.erl::precomp_repl`) accepts ONLY numeric group
//!   references; a named `\g{name}` drives `pick_int` into a `badmatch` and
//!   CRASHES (`re:replace("xy","(?<a>x)","\\g{a}",[...])` raises
//!   `{badmatch,...}`). DREAM does not crash -- it passes the unrecognised
//!   template through literally. This is an additive resilience divergence
//!   (a defined value rather than an internal crash); numeric refs in
//!   replacements behave identically to OTP.
//!
//! Compiled patterns match OTP's `mp()` shape: the 5-tuple
//! `{re_pattern, NumSubpatterns, Unicode, _, MagicRef}` where the 5th element
//! is a MAGIC reference (`is_reference/1`-true, ref-ordered) carrying the
//! compiled [`CompiledRegex`] (`Arc<Regex>`) as its opaque program. OTP holds a
//! PCRE2 magic binary there; DREAM holds the Rust engine. A caller that
//! pattern-matches `is_tuple(MP) andalso element(1, MP) == re_pattern` (e.g.
//! `Elixir.Regex.safe_run/3`) sees the expected shape, and `is_reference(
//! element(5, MP))` is true, as in OTP. The compiled engine has no faithful
//! Erlang-term encoding, so a `term_to_binary`/`binary_to_term` round-trip
//! stores the reference identity rather than a serialized engine. The owning
//! VM recovers the typed payload only while a live pattern or worker retains
//! it. A same-VM round-trip can therefore run a live pattern; stale serialized
//! bytes and capabilities belonging to another VM raise `badarg`. Moving a
//! live pattern to another process preserves its program after the compiling
//! process exits. `re:replace` and `re:split` execute the pinned OTP BEAM
//! wrappers over the selected compile, run, import, and inspect providers.
//!
//! ## Option coverage (OTP 29)
//!
//! | OTP option            | Mapping                                              |
//! |-----------------------|------------------------------------------------------|
//! | `caseless`            | inline `(?i)` flag prefix                            |
//! | `multiline`           | `RegexBuilder::multi_line(true)`                     |
//! | `dotall`              | `RegexBuilder::dot_matches_new_line(true)`           |
//! | `extended`            | `RegexBuilder::ignore_whitespace(true)`              |
//! | `unicode`             | `RegexBuilder::unicode_mode(true)` (already default) |
//! | `ungreedy`            | inline `(?U)` flag prefix (no builder setter)        |
//! | `anchored`            | require the current search offset at match time    |
//! | `no_auto_capture`     | rewrite unnamed `(` to `(?:` non-capturing form      |
//! | `firstline`           | matcher bounds starts to the first line's newline    |
//! | `{newline, lf}`       | default -- `\n` is the line terminator               |
//! | `{newline, anycrlf}`  | `RegexBuilder::crlf(true)` -- `\r\n`, `\r`, `\n`    |
//! | `{newline, crlf}`     | `RegexBuilder::crlf(true)` (approx; see module note) |
//! | `{newline, cr}`       | `notsup`: no CR-only mode in the engine              |
//! | `{newline, any}`      | `notsup`: no Unicode line-sep mode                    |
//! | `dupnames`            | honoured: own name table, first participating group |
//! | `dollar_endonly`      | suppress the default `$` before-final-newline rewrite|
//! | `bsr_anycrlf`         | rewrite `\R` -> `(?>\r\n\|[\r\n])` (CR/LF/CRLF only) |
//! | `bsr_unicode`         | default -- `\R` = full Unicode newline set (no-op)   |
//! | `ucp`                 | widen `\w`/`\d`/`\s` to Unicode (else ASCII-only)    |
//! | `\R` (in pattern)     | native `fancy-regex` any-newline; BSR-mode aware     |
//! | `$` / `\Z`            | rewrite to `(?=\n?\z)` (end-or-before-final-newline) |
//!
//! ## `{newline, Type}` option
//!
//! OTP PCRE2 supports five newline conventions that control (a) what `.`
//! excludes and (b) where `^`/`$` anchor in multiline mode:
//!
//! | Convention | Line terminator(s)          | `.` excludes   |
//! |------------|-----------------------------|----------------|
//! | `lf`       | `\n` (default)              | `\n`           |
//! | `cr`       | `\r`                        | `\r`           |
//! | `crlf`     | `\r\n` PAIR only            | `\r\n` pair    |
//! | `anycrlf`  | `\r\n`, `\r`, or `\n`       | `\r` and `\n`  |
//! | `any`      | anycrlf + Unicode line seps | all the above  |
//!
//! DREAM maps `{newline, anycrlf}` to the engine's `crlf` builder flag,
//! which makes `^`/`$` anchor at `\r\n`, `\r`, or `\n` (never between them)
//! and makes `.` not match `\r` or `\n`. This is an EXACT match for the OTP
//! `anycrlf` semantics.
//!
//! `{newline, crlf}` (strict: ONLY `\r\n` is a terminator) is approximated
//! by the same engine flag. The approximation is CORRECT for well-formed
//! Windows text (where lines are terminated by `\r\n` only). The residual
//! gap: the engine treats bare `\r` or bare `\n` as additional line
//! terminators, so `(?m)^` may fire after a bare `\r` or `\n` when OTP
//! would not. For real-world subjects (Windows files, HTTP headers) this
//! does not arise. The `.` behaviour for `crlf` strict also differs from
//! OTP: OTP's `.` matches bare `\r` and bare `\n` (only the `\r\n` PAIR
//! is excluded), whereas DREAM's engine `.` excludes both `\r` and `\n`
//! unconditionally. This is a second documented residual gap for `crlf`.
//!
//! `{newline, cr}` and `{newline, any}` raise `notsup`: the engine has no
//! CR-only mode and no Unicode-line-separator mode respectively. A wrong match
//! is worse than a typed error, so these conventions raise `error:badarg` at
//! compile time (and at `re:run` inline-pattern time). An already-compiled MP
//! created via other means would not carry the convention in the resource, so
//! these only fire on new compilations.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use fancy_regex::{Captures, Regex};

/// Opt-in libpcre2 backend for the C-only `re` tail (`c-pcre2` feature, default
/// OFF). See `re_pcre2.rs`. A submodule of `re` so it can reuse the private
/// option/capture/segment types without widening their visibility.
#[cfg(feature = "c-pcre2")]
#[path = "re_pcre2.rs"]
mod re_pcre2;

#[path = "re_selected.rs"]
pub(crate) mod selected;

/// The compiled engine backing an `re` MP.
///
/// The default -- and, without the `c-pcre2` feature, the only -- engine is the
/// pure-Rust `fancy-regex` backtracker. With `c-pcre2` on, the genuinely C-only
/// tail (see [`compile_engine`]) compiles to libpcre2 instead: the same engine
/// OTP's `re` is built on, so those patterns match OTP byte-for-byte. Everything
/// `fancy-regex` accepts (already oracle-verified identical to OTP) keeps the
/// fast pure-Rust path.
pub(crate) enum Engine {
    Fancy(Regex),
    #[cfg(feature = "c-pcre2")]
    Pcre2(re_pcre2::Pcre2Program),
}

impl Engine {
    /// The `mp()` `NumSubpatterns` field: capture-group count excluding group 0.
    pub(crate) fn nsub(&self) -> i64 {
        match self {
            Engine::Fancy(r) => r.captures_len().saturating_sub(1) as i64,
            #[cfg(feature = "c-pcre2")]
            Engine::Pcre2(p) => p.nsub(),
        }
    }

    pub(crate) fn newline(&self, fallback: NewlineConvention) -> Option<NewlineConvention> {
        match self {
            Self::Fancy(_) => Some(fallback),
            #[cfg(feature = "c-pcre2")]
            Self::Pcre2(program) => program.newline(),
        }
    }

    /// Whether the program matches in UTF mode: `fallback` (the `unicode`
    /// option) or, for a PCRE2 program, a leading `(*UTF)` too.
    pub(crate) fn unicode(&self, fallback: bool) -> bool {
        match self {
            Self::Fancy(_) => fallback,
            #[cfg(feature = "c-pcre2")]
            Self::Pcre2(program) => program.unicode(),
        }
    }

    pub(crate) fn crlf(&self, fallback: NewlineConvention) -> bool {
        matches!(
            self.newline(fallback),
            Some(NewlineConvention::CrLf | NewlineConvention::AnyCrLf | NewlineConvention::Any)
        )
    }

    pub(crate) fn sorted_names(&self) -> Vec<String> {
        match self {
            Self::Fancy(regex) => sorted_group_names(regex),
            #[cfg(feature = "c-pcre2")]
            Self::Pcre2(program) => program.sorted_names(),
        }
    }
}

/// Compile `pattern_str` under `flags`, choosing the engine.
///
/// Without the `c-pcre2` feature this is exactly the fancy-regex path. With it,
/// the genuinely C-only tail is routed to libpcre2: options `fancy-regex` cannot
/// express faithfully ([`re_pcre2::flags_need_pcre2`] -- `{newline, cr|any}`,
/// strict `{newline, crlf}`, `dupnames`) go straight to PCRE2, and any pattern
/// `fancy-regex` REJECTS (`\X`, `(?R)`/`(?0)`, subroutine/DEFINE calls, and the
/// honest `Unsupported` rejections) falls back to PCRE2. Everything else keeps
/// the fast pure-Rust path unchanged.
pub(crate) fn compile_engine(
    pattern_str: &str,
    flags: &CompileFlags,
) -> Result<Engine, RegexError> {
    #[cfg(feature = "c-pcre2")]
    {
        if re_pcre2::flags_need_pcre2(flags) {
            return re_pcre2::compile(pattern_str, flags).map(Engine::Pcre2);
        }
        match build_regex_with_flags(pattern_str, flags) {
            Ok(re) => Ok(Engine::Fancy(re)),
            Err(error) if error.never_matches() => Err(error),
            // fancy-regex could not build it faithfully (parse error or an honest
            // `Unsupported` reject). Retry on libpcre2 -- the C-only tail.
            Err(_) => re_pcre2::compile(pattern_str, flags).map(Engine::Pcre2),
        }
    }
    #[cfg(not(feature = "c-pcre2"))]
    {
        build_regex_with_flags(pattern_str, flags).map(Engine::Fancy)
    }
}

/// Cache key for match-time variant programs derived from a compiled regex.
type VariantKey = (bool, bool, bool, bool, Option<u32>, Option<u32>);

/// One `(notbol, noteol, notempty, anchored, match_limit, match_limit_recursion)`
/// variant. `None` records an engine-proven impossible nonempty match; `Err`
/// records a refused variant.
type VariantProgram = Result<Option<Arc<Engine>>, ()>;

const MAX_VARIANT_CACHE_ENTRIES: usize = 16;

/// Compiled-regex program carried by the MAGIC reference at `element(5, MP)` of
/// `re:compile/2`'s `{re_pattern, ...}` output.
pub(crate) struct CompiledRegex {
    pub(crate) engine: Engine,
    /// The pattern source and the options it was compiled under.
    ///
    /// `re:run/3` may carry match-time options the pattern was not compiled
    /// with. PCRE2 hands `PCRE2_NOTBOL` / `PCRE2_NOTEOL` to `pcre2_match`, so a
    /// compiled pattern honours them without recompiling; DREAM's backend has
    /// no per-match flag and expresses them in the pattern, so the source is
    /// kept here and a variant program is derived on demand
    /// ([`CompiledRegex::with_variant`]). The compile-time `newline` / `bsr`
    /// conventions are read back from `flags` to reproduce OTP's refusal when
    /// `re:run/3` is handed one that contradicts them.
    pub(crate) source: String,
    pub(crate) flags: CompileFlags,
    /// Programs derived from `source` for match-time flags and limits, built
    /// once and reused across calls (including `global` loops). Flags matching
    /// the original engine reuse it directly. `Err` records a variant that
    /// would not compile, so a pattern whose rewrite the backend rejects is not
    /// recompiled on every call.
    variants: Mutex<HashMap<VariantKey, VariantProgram>>,
}

impl CompiledRegex {
    pub(crate) fn new(engine: Engine, source: String, flags: CompileFlags) -> Arc<Self> {
        Arc::new(Self {
            engine,
            source,
            flags,
            variants: Mutex::new(HashMap::new()),
        })
    }

    /// Whether the pattern uses `\K`, which can report a match start past
    /// the candidate start a `firstline` bound applies to.
    pub(crate) fn keeps_out(&self) -> bool {
        let extended = self.flags.ignore_whitespace.then_some(self.flags.newline);
        lexemes(&self.source, extended).any(|(_, lexeme)| lexeme == r"\K")
    }

    /// Run `f` against the program for these match flags and limits, building
    /// and caching it on first use. `None` means a nonempty match is
    /// impossible. Capacity rejection is a resource failure; an unsupported
    /// variant raises `badarg`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn with_variant<R>(
        &self,
        notbol: bool,
        noteol: bool,
        notempty: bool,
        anchored: bool,
        match_limit: Option<u32>,
        match_limit_recursion: Option<u32>,
        f: impl FnOnce(Option<&Engine>) -> R,
    ) -> Result<R, selected::WorkerFailure> {
        let anchored = anchored || self.flags.anchored;
        // PCRE2 counts every limit itself, zero included; fancy-regex
        // short-circuits a zero limit at match time.
        let eff_ml = match_limit;
        // Without `c-pcre2`, `match_limit_recursion` does not affect the
        // `fancy-regex` engine, so normalize it out of the cache key.
        #[cfg(feature = "c-pcre2")]
        let eff_mlr = match_limit_recursion;
        #[cfg(not(feature = "c-pcre2"))]
        let eff_mlr = {
            let _ = match_limit_recursion;
            None
        };
        if eff_ml == self.flags.match_limit
            && eff_mlr == self.flags.match_limit_recursion
            && !notbol
            && !noteol
            && !notempty
            && anchored == self.flags.anchored
        {
            return Ok(f(Some(&self.engine)));
        }
        let key = (notbol, noteol, notempty, anchored, eff_ml, eff_mlr);
        let cached = {
            let table = self.variants.lock().expect("re variant table poisoned");
            table.get(&key).cloned()
        };
        let program = if let Some(cached) = cached {
            cached
        } else {
            let mut flags = self.flags.clone();
            flags.notbol = notbol;
            flags.noteol = noteol;
            flags.notempty = notempty;
            flags.anchored |= anchored;
            flags.match_limit = eff_ml;
            flags.match_limit_recursion = eff_mlr;
            let compiled = match compile_engine(&self.source, &flags) {
                Ok(engine) => Ok(Some(Arc::new(engine))),
                Err(error) if error.never_matches() => Ok(None),
                #[cfg(feature = "c-pcre2")]
                Err(RegexError::Allocation) => {
                    return Err(selected::WorkerFailure::SystemLimit);
                }
                Err(_) => Err(()),
            };
            let mut table = self.variants.lock().expect("re variant table poisoned");
            if let Some(existing) = table.get(&key) {
                existing.clone()
            } else {
                if table.len() < MAX_VARIANT_CACHE_ENTRIES && table.try_reserve(1).is_ok() {
                    table.insert(key, compiled.clone());
                }
                compiled
            }
        };
        program
            .map(|engine| f(engine.as_deref()))
            .map_err(|_| selected::WorkerFailure::Badarg)
    }
}

struct Subject<'a> {
    text: Cow<'a, str>,
    /// `None` => identity (UTF-8 path). `Some(map)` => `map[str_off]`
    /// gives the original-binary byte offset; indexed by str byte offset,
    /// length `text.len() + 1` so the end-of-string offset maps too.
    remap: Option<Vec<usize>>,
    /// Byte offset of `text`'s first byte within the *full* original subject.
    /// Non-zero only when `re:run` is given `{offset, N}`: the search runs on
    /// `subject_bytes[N..]`, so reported offsets must add `base` back to stay
    /// absolute into the full subject (OTP byte semantics).
    base: usize,
}

impl<'a> Subject<'a> {
    /// Map a byte offset in `self.text` back to a byte offset in the
    /// full original subject (folding in any `{offset, N}` base).
    fn orig_offset(&self, str_off: usize) -> usize {
        let local = match &self.remap {
            None => str_off,
            Some(map) => map.get(str_off).copied().unwrap_or(str_off),
        };
        self.base + local
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum NewlineConvention {
    /// `\n` is the line terminator. Default OTP behaviour. No engine change
    /// needed (the `regex`/`fancy-regex` default already uses `\n`).
    #[default]
    Lf,
    /// `\r\n`, `\r`, or `\n` are line terminators. Mapped to
    /// `RegexBuilder::crlf(true)` -- an exact fit for the OTP semantics.
    AnyCrLf,
    /// Only the `\r\n` PAIR is a line terminator. Approximated by
    /// `RegexBuilder::crlf(true)` (residual gap: bare `\r` and bare `\n`
    /// are also treated as terminators by the engine; `.` excludes `\r` and
    /// `\n` unconditionally rather than only the pair). Correct for
    /// well-formed Windows text.
    CrLf,
    /// `\r` is the line terminator. HONEST `notsup`: the engine has no
    /// CR-only mode. Compile raises `{error, ...}` / run raises `badarg`.
    Cr,
    /// Any Unicode line separator. HONEST `notsup`: the engine has no
    /// Unicode-line-separator mode. Compile raises `{error, ...}` / run raises
    /// `badarg`.
    Any,
}

impl NewlineConvention {
    /// Parse an atom value (the second element of `{newline, Atom}`) into the
    /// convention. Returns `None` for an unrecognised atom (caller raises
    /// `badarg`).
    pub(crate) fn from_atom(s: &str) -> Option<Self> {
        match s {
            "lf" => Some(Self::Lf),
            "cr" => Some(Self::Cr),
            "crlf" => Some(Self::CrLf),
            "anycrlf" => Some(Self::AnyCrLf),
            "any" => Some(Self::Any),
            _ => None,
        }
    }

    /// Returns `true` when the engine's CRLF builder flag should be set.
    /// Both `crlf` and `anycrlf` use this flag (with the documented residual
    /// gap for strict `crlf` semantics).
    fn needs_crlf_flag(self) -> bool {
        matches!(self, Self::CrLf | Self::AnyCrLf)
    }

    /// Returns `true` when this convention cannot be expressed by the engine
    /// and the caller must raise an honest error.
    fn is_notsup(self) -> bool {
        matches!(self, Self::Cr | Self::Any)
    }

    /// The byte length of the newline sequence this convention recognises at
    /// the start of `rest`, if any (PCRE2's `IS_NEWLINE`). `utf8` says
    /// whether NEL, LS and PS are UTF-8 sequences or NEL is the byte `0x85`.
    fn len_at(self, rest: &[u8], utf8: bool) -> Option<usize> {
        let first = *rest.first()?;
        let crlf = rest.starts_with(b"\r\n").then_some(2);
        let single = |set: &[u8]| set.contains(&first).then_some(1);
        match self {
            Self::Lf => single(b"\n"),
            Self::Cr => single(b"\r"),
            Self::CrLf => crlf,
            Self::AnyCrLf => crlf.or_else(|| single(b"\r\n")),
            Self::Any => crlf.or_else(|| single(b"\n\x0b\x0c\r")).or_else(|| {
                if utf8 {
                    [&b"\xc2\x85"[..], b"\xe2\x80\xa8", b"\xe2\x80\xa9"]
                        .into_iter()
                        .find(|sequence| rest.starts_with(sequence))
                        .map(<[u8]>::len)
                } else {
                    single(b"\x85")
                }
            }),
        }
    }
}

/// The byte width of the UTF-8 character that starts `bytes`, read from its
/// lead byte, or `None` when `bytes` is empty.
pub(crate) fn utf8_lead_width(bytes: &[u8]) -> Option<usize> {
    Some(match *bytes.first()? {
        0xf0.. => 4,
        0xe0.. => 3,
        0xc0.. => 2,
        _ => 1,
    })
}

/// The last byte offset a `firstline` match may start at: the start of the
/// first newline at or after the search `offset`, or the subject's end. PCRE2
/// bounds its candidate starts there (`pcre2_match.c`); the match itself may
/// continue past it. `newline` is `None` for the `(*NUL)` convention.
pub(crate) fn firstline_limit(
    subject: &[u8],
    offset: usize,
    newline: Option<NewlineConvention>,
    unicode: bool,
) -> usize {
    (offset..subject.len())
        .find(|&at| match newline {
            Some(newline) => newline.len_at(&subject[at..], unicode).is_some(),
            None => subject[at] == 0,
        })
        .unwrap_or(subject.len())
}

/// `\R` (`BSR`) convention -- what the `\R` any-newline escape matches.
///
/// PCRE2 controls this independently of the `{newline, Type}` convention, via
/// the `bsr_anycrlf` / `bsr_unicode` compile options (`erl_bif_re.c`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) enum BsrMode {
    /// PCRE2 default (`BSR_UNICODE`): `\R` matches CR, LF, the CRLF pair, plus
    /// VT, FF, NEL, and (in Unicode mode) LS/PS. This is exactly what
    /// `fancy-regex`'s native `\R` (`Expr::GeneralNewline`) matches, so no
    /// pattern rewrite is needed -- the escape passes through unchanged.
    #[default]
    Unicode,
    /// `bsr_anycrlf`: `\R` is restricted to CR, LF, and the CRLF pair only
    /// (VT/FF/NEL/LS/PS are excluded). The engine has no per-`\R` BSR flag, so
    /// DREAM rewrites each `\R` to the atomic group `(?>\r\n|[\r\n])`
    /// (`translate_bsr_anycrlf`) -- the CRLF-first ordering matches PCRE2's
    /// atomic `\R` (a `\r\n` pair is never split into two matches).
    AnyCrLf,
}

/// Flags derived from `re:compile/2` options.  Builder-level flags map
/// directly onto `RegexBuilder` setters; pattern-prefix flags require a
/// source rewrite before building.
#[derive(Debug, Default, Clone)]
pub(crate) struct CompileFlags {
    // RegexBuilder setters
    pub(crate) case_insensitive: bool,
    pub(crate) multi_line: bool,
    pub(crate) dot_matches_new_line: bool,
    pub(crate) ignore_whitespace: bool,
    /// Accepted but a no-op: `fancy-regex` is Unicode-by-default and cannot
    /// disable Unicode mode. See the builder note in `the selected compiler`.
    pub(crate) unicode: bool,
    /// `ucp` -- make `\w` / `\d` / `\s` (and `\b`) Unicode-property-aware.
    /// PCRE2 keeps these classes ASCII-only by DEFAULT (even under `unicode`);
    /// only `ucp` widens them. `fancy-regex`/`regex` are the opposite (Unicode
    /// by default), so DREAM ASCII-fies the classes unless `ucp` is set. See
    /// [`translate_ascii_classes`].
    pub(crate) ucp: bool,
    pub(crate) swap_greed: bool,
    // Retained compile-time match policy, applied at each search offset.
    pub(crate) anchored: bool,
    // Pattern rewrites (applied before handing the string to RegexBuilder)
    pub(crate) no_auto_capture: bool, // rewrite unnamed `(` to `(?:`
    // Retained match policy: the matcher bounds match starts to the first
    // newline at or after the search offset (`firstline_limit`).
    pub(crate) firstline: bool,
    /// `{newline, Type}` convention. Default is `Lf` (the OTP default).
    pub(crate) newline: NewlineConvention,
    /// `\R` (`BSR`) convention. Default is `Unicode` (the OTP default); set to
    /// `AnyCrLf` by the `bsr_anycrlf` option.
    pub(crate) bsr: BsrMode,
    /// `dupnames` -- allow duplicate named groups. Honoured on the default
    /// path: `fancy-regex` compiles both groups correctly but drops the name
    /// from all but the last, so capture resolution consults DREAM's own
    /// pattern-derived name table and returns the first group of that name
    /// which participated in the match, matching
    /// `pcre2_substring_get_byname`. Under `c-pcre2` the pattern routes to
    /// libpcre2 ([`compile_engine`]) and the engine answers directly.
    pub(crate) dupnames: bool,
    /// `dollar_endonly` -- restrict bare `$` to the absolute end of the subject
    /// (no match before a trailing newline). Ignored under `multiline`, exactly
    /// like PCRE2. DREAM's engine already anchors non-multiline `$` at the
    /// absolute end (`\z`), so this flag is honoured by SUPPRESSING the default
    /// `$` -> "end or before a final newline" rewrite (see
    /// [`translate_dollar_anchors`]).
    pub(crate) dollar_endonly: bool,
    /// `export` -- return an exportable `{re_exported_pattern, ...}` tuple
    /// instead of a plain `mp()` resource. Elixir's `Regex.__escape__/1`
    /// (`lib/elixir/lib/regex.ex`) calls `:re.compile(source, [:export | opts])`
    /// at AST-escape time on OTP 28.1+, then re-materialises the pattern via
    /// `:re.import/1` at run time. See [`selected::start`] for the export path.
    pub(crate) export: bool,
    /// Optional `{match_limit, N}` cap, wired to `fancy-regex`'s
    /// `backtrack_limit` and `c-pcre2`'s `(*NO_JIT)(*LIMIT_MATCH=N)`.
    pub(crate) match_limit: Option<u32>,
    /// Optional `{match_limit_recursion, N}` cap, wired to
    /// `c-pcre2`'s `(*NO_JIT)(*LIMIT_DEPTH=N)` (not fed to `fancy-regex`'s
    /// horizontal `backtrack_limit`).
    pub(crate) match_limit_recursion: Option<u32>,
    /// `notbol` -- the subject's first character does not begin a line, so `^`
    /// must not match there. PCRE2 applies this at MATCH time
    /// (`PCRE2_NOTBOL`); DREAM's backend has no per-match flag, so it is a
    /// pattern rewrite ([`translate_bol_eol`]) and the compiled-pattern run
    /// path derives a variant program for it ([`CompiledRegex::with_variant`]).
    /// PCRE2 documents that it affects `^` only, never `\A`.
    pub(crate) notbol: bool,
    /// `noteol` -- the subject's end is not the end of a line, so `$` must not
    /// match there. Without `multiline` PCRE2 makes `$` never match at all;
    /// with it, `$` still matches before every newline (including a final
    /// one), just not at the very end. Affects `$` only, never `\Z` / `\z`.
    pub(crate) noteol: bool,
    /// Internal engine variant selected by either nonempty run option.
    pub(crate) notempty: bool,
}

/// Emit `c` as a literal for the `fancy-regex` engine (the literal side of a
/// `\Q...\E` quotation block). Regex metacharacters are backslash-escaped.
fn escape_regex_meta(c: char, out: &mut String) {
    // Rust `regex` metacharacters outside a character class.
    // Reference: https://docs.rs/regex/latest/regex/#syntax
    // Note: `&` and `~` are not regex metacharacters and are intentionally
    // omitted to avoid unnecessary noise in the generated pattern string.
    match c {
        '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' | '#'
        | '\\' => {
            out.push('\\');
            out.push(c);
        }
        _ => out.push(c),
    }
}

/// The pattern whitespace PCRE2's `extended` mode skips outside a class:
/// the C-locale space characters plus NEL, LRM, RLM, LS and PS
/// (`pcre2_compile.c`, "Skip over whitespace and # comments in extended mode").
fn is_extended_whitespace(c: char) -> bool {
    matches!(
        c,
        ' ' | '\t'
            | '\n'
            | '\r'
            | '\x0b'
            | '\x0c'
            | '\u{85}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// Translate PCRE `\Q...\E` quotation blocks into the equivalent escaped
/// literal run for the `fancy-regex` / `regex` engine, which does not support
/// `\Q...\E` (it parse-errors on `\Q`).
///
/// Everything between `\Q` and `\E` is a literal string in PCRE2/OTP (probed
/// The pinned OTP: `re:run("a.b","a\\Q.\\Eb",...)` -> `{match,[{0,3}]}`;
/// `re:run("a.+b","\\Qa.+b\\E",...)` -> `{match,[{0,4}]}`). Each quoted char is
/// re-emitted with metacharacter escaping (`escape_regex_meta`). An
/// unterminated `\Q` (no closing `\E`) quotes to end-of-pattern, matching PCRE.
///
/// It runs before the passes that read pattern syntax
/// (`translate_backrefs`, `translate_ascii_classes`, `translate_pcre_quirks`,
/// `rewrite_no_auto_capture`), so they never misread a quoted `[` / `\g{` /
/// `(` as a real metaconstruct. Only [`translate_extended`] runs earlier, and
/// it copies quotation blocks unchanged. PCRE recognises `\Q` inside a
/// character class too (probed OTP 29.0.5: `re:run("]","[\\Q]")` raises
/// because the `\Q` quotes the `]`, leaving the class unterminated), so quoted
/// class items are expanded as well. A `(?#...)` comment is one lexeme, so a
/// `\Q` inside it stays comment text.
fn translate_quote_blocks<'a>(pat: &'a str) -> Cow<'a, str> {
    if !pat.contains(r"\Q") {
        return Cow::Borrowed(pat);
    }
    // Quoted `-`, `&`, `~` inside a class are literal members, never range or
    // Rust `regex` character-class set operators (`--`, `&&`, `~~`, `||`).
    let expand = |quote: &str, in_class: bool, out: &mut String| {
        for c in quote_body(quote).chars() {
            if in_class && matches!(c, '-' | '&' | '~') {
                out.push('\\');
                out.push(c);
            } else {
                escape_regex_meta(c, out);
            }
        }
    };
    rewrite_lexemes(pat, None, |at, lexeme| {
        if lexeme.starts_with(r"\Q") {
            let mut out = String::with_capacity(lexeme.len() * 2);
            expand(lexeme, false, &mut out);
            Some(out)
        } else if lexeme.starts_with('[') && lexeme.contains(r"\Q") {
            let mut out = String::with_capacity(lexeme.len() * 2);
            for (_, item, kind) in class_items(pat, at) {
                match kind {
                    ClassItem::Quote => expand(item, true, &mut out),
                    _ => out.push_str(item),
                }
            }
            Some(out)
        } else {
            None
        }
    })
}

/// `no_auto_capture`: demote each bare capturing `(` to `(?:`. Named groups,
/// other `(?...` forms and `(*...` verbs pass through. `\Q...\E` blocks are
/// expanded earlier by [`translate_quote_blocks`], so they never reach here.
fn rewrite_no_auto_capture(pattern: &str) -> String {
    let bytes = pattern.as_bytes();
    rewrite_lexemes(pattern, None, |at, lexeme| {
        (lexeme == "(" && !matches!(bytes.get(at + 1), Some(b'?' | b'*'))).then_some("(?:")
    })
    .into_owned()
}

/// Translate PCRE character-class quirks the Rust `regex` crate rejects.
///
/// Rust's `regex` engine is RE2-shaped and follows a stricter character-class
/// grammar than PCRE2 in two specific places:
///
/// 1. `]` immediately after `[` (or `[^`) is **literal** in PCRE: it does
///    not close the class. Rust `regex` rejects this; we escape it to `\]`.
/// 2. `[` inside a character class is **always literal** in PCRE: there is
///    no nested-class syntax. Rust `regex` reads `[[` as the start of a
///    nested set ("character class set operations") and gets confused. We
///    escape every bare `[` inside a class to `\[`. A POSIX class `[:name:]`
///    (e.g. `[[:alpha:]]`) is supported natively by `fancy-regex` and passes
///    through verbatim (probed OTP 29.0.5:
///    `re:run("abc123","[[:alpha:]]+",...)` -> `{match,[{0,3}]}`).
///
/// Without this translation, OTP's `prim_tty` ANSI_REGEXP (`[[\\]()#;?]*`,
/// `kernel/src/prim_tty.erl:146`) fails to compile. Classes are found with
/// [`lexemes`], so a `[` inside a `(?#...)` comment never opens one.
fn is_single_char_class_escape(item: &str) -> bool {
    let Some(rest) = item.strip_prefix('\\') else {
        return false;
    };
    let Some(ch) = rest.chars().next() else {
        return false;
    };
    !matches!(
        ch,
        'd' | 'D' | 's' | 'S' | 'w' | 'W' | 'h' | 'H' | 'v' | 'V' | 'p' | 'P'
    )
}

fn is_range_endpoint_atom(kind: ClassItem, item: &str) -> bool {
    match kind {
        ClassItem::Char => true,
        ClassItem::Escape => is_single_char_class_escape(item),
        ClassItem::Open | ClassItem::Close | ClassItem::Posix | ClassItem::Quote => false,
    }
}

fn translate_pcre_quirks<'a>(pat: &'a str) -> Cow<'a, str> {
    if !pat.contains('[') {
        return Cow::Borrowed(pat);
    }
    rewrite_lexemes(pat, None, |at, lexeme| {
        if !lexeme.starts_with('[') {
            return None;
        }
        let items: Vec<(usize, &str, ClassItem)> = class_items(pat, at).collect();
        let mut out = String::with_capacity(lexeme.len() + 4);
        let mut can_start_range = false;
        let mut expecting_range_end = false;
        for (i, &(_, item, kind)) in items.iter().enumerate() {
            match (kind, item) {
                (ClassItem::Open, _) => {
                    out.push_str(item);
                    can_start_range = false;
                    expecting_range_end = false;
                }
                (ClassItem::Close, _) => {
                    out.push_str(item);
                    can_start_range = false;
                    expecting_range_end = false;
                }
                (ClassItem::Char, "-") => {
                    let next_is_atom = items
                        .get(i + 1)
                        .is_some_and(|&(_, n_item, n_kind)| is_range_endpoint_atom(n_kind, n_item));
                    if can_start_range && !expecting_range_end && next_is_atom {
                        // Genuine PCRE2 range operator (`a-z`, ` --b`, `[--b]`).
                        out.push('-');
                        can_start_range = false;
                        expecting_range_end = true;
                    } else {
                        // Literal `-` (leading, trailing, post-range, or range endpoint like
                        // the second `-` in `[a--b]`): escape so Rust `regex` never parses `--`
                        // as character-class set difference.
                        out.push_str(r"\-");
                        if expecting_range_end {
                            expecting_range_end = false;
                            can_start_range = false;
                        } else {
                            can_start_range = true;
                        }
                    }
                }
                (ClassItem::Char, "]") => {
                    out.push_str(r"\]");
                    if expecting_range_end {
                        expecting_range_end = false;
                        can_start_range = false;
                    } else {
                        can_start_range = true;
                    }
                }
                (ClassItem::Char, "[") => {
                    out.push_str(r"\[");
                    if expecting_range_end {
                        expecting_range_end = false;
                        can_start_range = false;
                    } else {
                        can_start_range = true;
                    }
                }
                (ClassItem::Char, "&") => {
                    out.push_str(r"\&");
                    if expecting_range_end {
                        expecting_range_end = false;
                        can_start_range = false;
                    } else {
                        can_start_range = true;
                    }
                }
                (ClassItem::Char, "~") => {
                    out.push_str(r"\~");
                    if expecting_range_end {
                        expecting_range_end = false;
                        can_start_range = false;
                    } else {
                        can_start_range = true;
                    }
                }
                (ClassItem::Char, "|") => {
                    out.push_str(r"\|");
                    if expecting_range_end {
                        expecting_range_end = false;
                        can_start_range = false;
                    } else {
                        can_start_range = true;
                    }
                }
                _ => {
                    out.push_str(item);
                    if expecting_range_end {
                        expecting_range_end = false;
                        can_start_range = false;
                    } else {
                        can_start_range = is_range_endpoint_atom(kind, item);
                    }
                }
            }
        }
        Some(out)
    })
}

/// If a POSIX character class `[:name:]` (optionally negated `[:^name:]`)
/// begins at byte offset `start` (which is on a `[`), return the byte offset
/// just past its closing `:]`. Otherwise return `None`.
///
/// PCRE2/OTP and `fancy-regex` both accept POSIX classes; only the
/// equivalence (`[=...=]`) and collating (`[....]`) forms differ, and those
/// are rejected by OTP too, so they are intentionally not special-cased here.
fn posix_class_end(bytes: &[u8], start: usize) -> Option<usize> {
    // Must be `[:` ...
    if bytes.get(start) != Some(&b'[') || bytes.get(start + 1) != Some(&b':') {
        return None;
    }
    let mut j = start + 2;
    // Optional negation.
    if bytes.get(j) == Some(&b'^') {
        j += 1;
    }
    // Class name: ASCII letters. An empty name is not a POSIX class.
    let name_start = j;
    while bytes.get(j).is_some_and(u8::is_ascii_alphabetic) {
        j += 1;
    }
    if j == name_start {
        return None;
    }
    // Must close with `:]`.
    if bytes.get(j) == Some(&b':') && bytes.get(j + 1) == Some(&b']') {
        Some(j + 2)
    } else {
        None
    }
}

/// One item of a character class, as [`class_items`] yields it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClassItem {
    /// The opening `[` or `[^`.
    Open,
    /// An escape ([`escape_end`]).
    Escape,
    /// A `\Q...\E` quotation block.
    Quote,
    /// A POSIX `[:name:]` item.
    Posix,
    /// One literal character, including a leading `]` and an inner `[`.
    Char,
    /// The closing `]`.
    Close,
}

impl ClassItem {
    /// Whether this item stands for a set of characters, which PCRE2 refuses
    /// as a range endpoint.
    fn is_set(self, item: &str) -> bool {
        match self {
            Self::Posix => true,
            Self::Escape => item
                .as_bytes()
                .get(1)
                .is_some_and(|c| b"dDsSwWhHvVpP".contains(c)),
            _ => false,
        }
    }
}

/// The items of the character class whose `[` is at `open`, with their byte
/// offsets, following PCRE2's class grammar: a `]` straight after `[` or `[^`
/// is a literal member, escapes and quotation blocks never close the class,
/// and a POSIX `[:name:]` item is consumed whole. An unterminated class runs
/// to the end of the pattern. Every pass that reads or rewrites class contents
/// walks these items, so they all agree on where a class ends.
fn class_items(pattern: &str, open: usize) -> impl Iterator<Item = (usize, &str, ClassItem)> {
    let bytes = pattern.as_bytes();
    let mut i = open;
    let mut closed = false;
    std::iter::from_fn(move || {
        if closed {
            return None;
        }
        let start = i;
        let kind = if start == open {
            i += 1 + usize::from(bytes.get(open + 1) == Some(&b'^'));
            ClassItem::Open
        } else {
            let after_open = start == open + 1 + usize::from(bytes.get(open + 1) == Some(&b'^'));
            match *bytes.get(start)? {
                b']' if after_open => {
                    i += 1;
                    ClassItem::Char
                }
                b']' => {
                    i += 1;
                    closed = true;
                    ClassItem::Close
                }
                b'\\' if bytes.get(start + 1) == Some(&b'Q') => {
                    i = quote_end(pattern, start);
                    ClassItem::Quote
                }
                b'\\' => {
                    i = escape_end(pattern, start);
                    ClassItem::Escape
                }
                b'[' if posix_class_end(bytes, start).is_some() => {
                    i = posix_class_end(bytes, start).expect("checked POSIX item");
                    ClassItem::Posix
                }
                _ => {
                    i += pattern[start..].chars().next()?.len_utf8();
                    ClassItem::Char
                }
            }
        };
        Some((start, &pattern[start..i], kind))
    })
}

/// The byte offset just past the character class whose `[` is at `open`
/// ([`class_items`]).
fn class_end(pattern: &str, open: usize) -> usize {
    class_items(pattern, open)
        .last()
        .map_or(pattern.len(), |(at, item, _)| at + item.len())
}

/// The byte offset just past the escape whose `\` is at `at`: the backslash
/// and the whole (possibly multi-byte) character it escapes, plus a braced
/// argument (`\g{..}`, `\k{..}`, `\x{..}`, `\o{..}`, `\p{..}`, `\N{..}`) or the
/// one-letter property of `\pL` / `\PL`.
fn escape_end(pattern: &str, at: usize) -> usize {
    let Some(escaped) = pattern[at + 1..].chars().next() else {
        return pattern.len();
    };
    let end = at + 1 + escaped.len_utf8();
    let rest = &pattern[end..];
    match escaped {
        'g' | 'k' | 'x' | 'o' | 'p' | 'P' | 'N' if rest.starts_with('{') => {
            rest.find('}').map_or(end, |close| end + close + 1)
        }
        'p' | 'P' => rest.chars().next().map_or(end, |c| end + c.len_utf8()),
        _ => end,
    }
}

/// The quoted text of a `\Q...\E` lexeme or class item.
fn quote_body(quote: &str) -> &str {
    let body = &quote[2..];
    body.strip_suffix(r"\E").unwrap_or(body)
}

/// The byte offset just past the `\Q...\E` quotation block whose `\Q` is at
/// `at`; an unterminated block runs to the end of the pattern.
fn quote_end(pattern: &str, at: usize) -> usize {
    pattern[at + 2..]
        .find(r"\E")
        .map_or(pattern.len(), |close| at + 2 + close + 2)
}

/// Split `pattern` into lexemes with their byte offsets: an escape
/// ([`escape_end`]), a `\Q...\E` quotation block, a whole character class
/// ([`class_items`]), a `(?#...)` comment group (which PCRE2 ends at the first
/// `)`), or one other character. With `extended` set to the compiled newline
/// convention, a `#` comment through the next newline is one lexeme too.
/// Passes that rewrite pattern syntax match on these, so an escaped, quoted,
/// in-class or commented metacharacter never looks like a construct.
fn lexemes(
    pattern: &str,
    extended: Option<NewlineConvention>,
) -> impl Iterator<Item = (usize, &str)> {
    let bytes = pattern.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        let start = i;
        let rest = &pattern[start..];
        i = match *bytes.get(start)? {
            b'\\' if rest.starts_with(r"\Q") => quote_end(pattern, start),
            b'\\' => escape_end(pattern, start),
            b'[' => class_end(pattern, start),
            b'(' if rest.starts_with("(?#") => rest
                .find(')')
                .map_or(pattern.len(), |close| start + close + 1),
            b'#' if extended.is_some() => {
                let newline = extended.expect("checked extended mode");
                let mut end = start + 1;
                while end < bytes.len() {
                    if let Some(len) = newline.len_at(&bytes[end..], true) {
                        end += len;
                        break;
                    }
                    end += pattern[end..].chars().next().map_or(1, char::len_utf8);
                }
                end
            }
            _ => start + rest.chars().next()?.len_utf8(),
        };
        Some((start, &pattern[start..i]))
    })
}

/// Replace each lexeme of `pattern` for which `replace` returns a
/// replacement, copying everything else; borrowed when nothing changes.
fn rewrite_lexemes<'a, R: AsRef<str>>(
    pattern: &'a str,
    extended: Option<NewlineConvention>,
    mut replace: impl FnMut(usize, &str) -> Option<R>,
) -> Cow<'a, str> {
    let mut out: Option<String> = None;
    let mut copied = 0;
    for (at, lexeme) in lexemes(pattern, extended) {
        if let Some(replacement) = replace(at, lexeme) {
            let out = out.get_or_insert_with(|| String::with_capacity(pattern.len() + 16));
            out.push_str(&pattern[copied..at]);
            out.push_str(replacement.as_ref());
            copied = at + lexeme.len();
        }
    }
    match out {
        Some(mut out) => {
            out.push_str(&pattern[copied..]);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(pattern),
    }
}

/// Apply PCRE2 `extended` (`/x`) whitespace + comment stripping, faithful to
/// `PCRE2_EXTENDED`. DREAM does this itself instead of using the `regex`
/// crate's `ignore_whitespace` flag, which diverges from PCRE in two ways: it
/// drops an ESCAPED space (`a\ b` becomes `ab`) and it rejects literal
/// whitespace inside a character class.
///
/// It runs first, on the caller's pattern, with [`lexemes`] reading PCRE2
/// `extended` syntax (`pcre2pattern(3)`, "EXTENDED PATTERN SYNTAX"):
/// - Unescaped pattern whitespace ([`is_extended_whitespace`]) outside a
///   character class is removed.
/// - A `#` comment, which ends after the next newline of the compiled
///   convention, is removed. A `\Q` inside it is comment text.
/// - Character classes, `\Q...\E` blocks and `(?#...)` comment groups are
///   copied verbatim; whitespace and `#` inside them are literal.
/// - `\ ` becomes the literal escape `\x20`; other escapes (`\#`, `\t`, `\d`,
///   `\1`, ...) pass through verbatim.
///
/// Probed OTP 29.1.2: `re:run("a b","a\\ b",[extended])` -> `{match,[{0,3}]}`;
/// `re:run("a b","a[ ]b",[extended])` -> `{match,[{0,3}]}`;
/// `re:run("ab","a # c\nb",[extended])` -> `{match,[{0,2}]}`;
/// `re:run("ab","a#c\rb",[extended,{newline,anycrlf}])` -> `{match,[{0,2}]}`.
fn translate_extended(pat: &str, newline: NewlineConvention) -> Cow<'_, str> {
    rewrite_lexemes(pat, Some(newline), |_, lexeme| {
        let mut chars = lexeme.chars();
        let first = chars.next()?;
        if lexeme == r"\ " {
            Some(r"\x20")
        } else if first == '#' || (chars.next().is_none() && is_extended_whitespace(first)) {
            Some("")
        } else {
            None
        }
    })
}

/// Translate PCRE backreference syntaxes that `fancy-regex` does not read as
/// backreferences into the `\k<...>` form it does.
///
/// PCRE2 (and thus OTP) accepts several backreference spellings
/// (`pcre2pattern(3)`, "Back references"):
///
/// | PCRE          | meaning                  | fancy-regex form |
/// |---------------|--------------------------|------------------|
/// | `\g{name}`    | named backref            | `\k<name>`       |
/// | `\k{name}`    | named backref            | `\k<name>`       |
/// | `\g{N}`       | numbered backref         | `\k<N>`          |
/// | `\g{-N}`/`+N` | relative numbered backref| `\k<-N>`/`<+N>`  |
///
/// `fancy-regex` natively reads `\k<name>`, `\k'name'`, numbered `\1`, and
/// relative `\k<-1>`; but `\g{...}` and `\k{...}` (brace forms) parse as a
/// malformed subroutine call and silently fail to match. `\g<name>`/`\g'name'`
/// are subroutine calls in BOTH PCRE and fancy-regex, so they are left alone.
/// `(?P=name)` is a backref both engines accept, so it too passes through.
///
/// Only the brace-delimited `\g{...}` / `\k{...}` escape lexemes are
/// rewritten, so one inside a class or comment, or after `\\`, is untouched.
fn translate_backrefs<'a>(pat: &'a str) -> Cow<'a, str> {
    if !pat.contains(r"\g{") && !pat.contains(r"\k{") {
        return Cow::Borrowed(pat);
    }
    rewrite_lexemes(pat, None, |_, lexeme| {
        // `\g{...}` accepts a name OR a number; `\k{...}` accepts a NAME only
        // (PCRE rejects `\k{N}` and OTP raises badarg), so a numeric `\k{N}`
        // body is left untranslated and surfaces as a compile error.
        let (allow_numeric, body) = match lexeme.get(..3)? {
            r"\g{" => (true, &lexeme[3..]),
            r"\k{" => (false, &lexeme[3..]),
            _ => return None,
        };
        rewrite_brace_backref(body.strip_suffix('}')?, allow_numeric)
    })
}

/// Rewrite the inside of a `\g{...}` / `\k{...}` backref to the delimited
/// `fancy-regex` form `\k<body>`, which reads a name, a number `N`, or a
/// relative `-N` / `+N`. The delimiters keep a following digit out of the
/// reference: `\g{1}0` is group 1 then a literal `0`, never `\10`.
/// `allow_numeric` is `false` for `\k{...}` (PCRE rejects a numeric `\k{N}`),
/// so a numeric body returns `None` and the source is left to fail compile.
/// Returns `None` for an unrecognised body (caller leaves the source as-is).
fn rewrite_brace_backref(body: &str, allow_numeric: bool) -> Option<String> {
    let digits = body.strip_prefix(['-', '+']).unwrap_or(body);
    let numeric = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    let name = !body.is_empty() && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    ((numeric && allow_numeric) || (name && !numeric)).then(|| format!("\\k<{body}>"))
}

/// ASCII-fy `\w` / `\d` / `\s` (and their negations) when `ucp` is NOT set.
///
/// PCRE2/OTP keep `\w`, `\d`, `\s`, `\W`, `\D`, `\S` ASCII-only by DEFAULT:
/// `\w` is `[0-9A-Za-z_]`, `\d` is `[0-9]`, `\s` is `[ \t\n\r\f\v]`, even
/// under the `unicode` option. Only `ucp` widens them to Unicode-property
/// classes. `fancy-regex`/`regex` default to the Unicode-aware versions, so to
/// match OTP without `ucp` we expand each escape to its explicit ASCII set
/// (probed OTP 29.0.5: `re:run("café","\\w+",[unicode])` ->
/// `{match,[<<"caf">>]}`, not `café`; `re:run("１２３","\\d+",[unicode])` ->
/// `nomatch`).
///
/// Escapes are [`lexemes`], so a literal `\\w` is untouched. Inside a
/// character class ([`class_items`]) each escape becomes its bare set body
/// (`0-9A-Za-z_`) rather than a nested `[...]`; a negated escape there
/// becomes the ranges of its ASCII complement, so `[\W]` still matches every
/// non-ASCII character as PCRE2 does without `ucp`. [`check_pattern`] has
/// already refused a set escape used as a range endpoint.
fn translate_ascii_classes<'a>(pat: &'a str) -> Cow<'a, str> {
    if !pat
        .as_bytes()
        .windows(2)
        .any(|w| w[0] == b'\\' && matches!(w[1], b'w' | b'd' | b's' | b'W' | b'D' | b'S'))
    {
        return Cow::Borrowed(pat);
    }
    rewrite_lexemes(pat, None, |at, lexeme| {
        if !lexeme.starts_with('[') {
            return ascii_class_for(lexeme, false).map(Cow::Borrowed);
        }
        let items: Vec<_> = class_items(pat, at).collect();
        // An unterminated class stays as it is, for the engine to refuse.
        if items
            .last()
            .is_none_or(|&(_, _, kind)| kind != ClassItem::Close)
        {
            return None;
        }
        let negated = items.first().is_some_and(|&(_, open, _)| open == "[^");
        // Members other than `\w` / `\W`, which stay in one class.
        let mut members = String::new();
        // `\w` / `\W` keep PCRE2's case-sensitive ASCII membership under
        // `caseless`: a caseless class of ASCII word characters would also
        // take in their Unicode case partners (the Kelvin sign for `k`, the
        // long s for `s`), so each becomes its own case-sensitive class.
        let mut word = Vec::new();
        for &(_, item, kind) in &items {
            match (kind, item) {
                (ClassItem::Open | ClassItem::Close, _) => {}
                (ClassItem::Escape, r"\w" | r"\W") => word.push(item),
                // A leading `^` member must not read as negation once the
                // class is rebuilt.
                (ClassItem::Char, "^") if members.is_empty() => members.push_str(r"\^"),
                _ => members.push_str(ascii_class_for(item, true).unwrap_or(item)),
            }
        }
        if word.is_empty() {
            let open = if negated { "[^" } else { "[" };
            return Some(Cow::Owned(format!("{open}{members}]")));
        }
        let mut alternatives: Vec<String> = word
            .iter()
            .filter_map(|escape| ascii_class_for(escape, false).map(str::to_owned))
            .collect();
        if !members.is_empty() {
            alternatives.push(format!("[{members}]"));
        }
        let union = alternatives.join("|");
        Some(Cow::Owned(if negated {
            format!(r"(?:(?!{union})[\s\S])")
        } else {
            format!("(?:{union})")
        }))
    })
}

/// The static ASCII expansion of a `\w`/`\d`/`\s` (or negated) escape, or
/// `None` for any other lexeme. `in_class` selects the bare set body for use
/// inside `[...]` over the standalone bracketed form; [`translate_ascii_classes`]
/// keeps `\w` / `\W` out of a class. The standalone `\w` / `\W` forms are
/// case-sensitive groups, so `caseless` never adds a Unicode case partner.
fn ascii_class_for(escape: &str, in_class: bool) -> Option<&'static str> {
    // OTP/PCRE `\s` = HT, LF, VT, FF, CR, space.
    Some(match (escape, in_class) {
        (r"\w", _) => "(?-i:[0-9A-Za-z_])",
        (r"\W", _) => "(?-i:[^0-9A-Za-z_])",
        (r"\d", false) => "[0-9]",
        (r"\d", true) => "0-9",
        (r"\D", false) => "[^0-9]",
        (r"\D", true) => r"\x00-\x2F\x3A-\x{10FFFF}",
        (r"\s", false) => r"[ \t\n\x0b\x0c\r]",
        (r"\s", true) => r" \t\n\x0b\x0c\r",
        (r"\S", false) => r"[^ \t\n\x0b\x0c\r]",
        (r"\S", true) => r"\x00-\x08\x0E-\x1F\x21-\x{10FFFF}",
        _ => return None,
    })
}

/// A regex-compile failure: either a real `fancy-regex` error, or an
/// HONEST rejection of a PCRE2 feature `fancy-regex` does not faithfully
/// support and would otherwise SILENTLY MISMATCH (the worst case -- a wrong
/// regex answer). The selected result continuation renders both as OTP's
/// `{MessageCharlist, Position}` shape.
pub(crate) enum RegexError {
    #[cfg(feature = "c-pcre2")]
    Allocation,
    Fancy(fancy_regex::Error),
    /// A pattern DREAM refuses before compiling: an unsupported PCRE2
    /// construct, or a PCRE2 syntax error it detects itself.
    /// `(message, byte_offset_in_pattern)`.
    Unsupported(&'static str, usize),
    /// A `unicode` pattern that is not valid UTF-8, with the byte offset of
    /// the first invalid byte.
    Utf8(usize),
    /// A genuine libpcre2 compile error `(message, byte_offset_in_pattern)`
    /// from the `c-pcre2` backend. Rendered as `{error, {Charlist, Position}}`
    /// like a fancy compile error; on the run path it raises `badarg`, as do
    /// typed unsupported-pattern rejections.
    #[cfg(feature = "c-pcre2")]
    Pcre2(String, usize),
}

impl RegexError {
    pub(crate) fn never_matches(&self) -> bool {
        matches!(
            self,
            Self::Fancy(fancy_regex::Error::CompileError(error))
                if matches!(error.as_ref(), fancy_regex::CompileError::PatternCanNeverMatch)
        )
    }
}

impl From<fancy_regex::Error> for RegexError {
    fn from(e: fancy_regex::Error) -> Self {
        RegexError::Fancy(e)
    }
}

/// Refuse, on the caller's pattern and at its byte offsets, the PCRE2
/// constructs this backend must not compile.
///
/// - Whole-pattern recursion `(?R)` (and the equivalent `(?0)`): `fancy-regex`
///   accepts `(?R)` as a token but does NOT recurse, so a balanced-paren
///   pattern like `\((?:[^()]|(?R))*\)` matches the wrong span (probed OTP
///   The pinned OTP: `re:run("(a(b)c)", "\\((?:[^()]|(?R))*\\)")` -> `{match,[{0,7}]}`;
///   fancy-regex yields `{2,3}`, a silent wrong answer). `(?0)` already fails
///   to compile in fancy-regex, but is rejected here too so the honest-error
///   boundary is explicit rather than incidental. Subroutine calls (`(?1)`,
///   `(?+1)`, `(?&name)`, `(?P>name)`) already fail to compile in fancy-regex,
///   so they need no extra guard.
/// - A set (`\d`, `\w`, `\s`, `\h`, `\v`, `\p{..}`, their negations, or a
///   POSIX `[:name:]`) used as a class range endpoint, which PCRE2 refuses
///   ("invalid range in character class"; probed OTP 29.1.2:
///   `re:compile("[\\D-9]")` -> `{error,{_,4}}`). A `-` first, last or
///   straight after a completed range is a literal.
///
/// [`lexemes`] reads `extended` syntax when it is set, so a construct inside
/// a quotation block, a comment or a class is not mistaken for one.
fn check_pattern(pat: &str, extended: Option<NewlineConvention>) -> Result<(), RegexError> {
    for (at, lexeme) in lexemes(pat, extended) {
        if lexeme == "(" && ["(?R)", "(?0)"].iter().any(|r| pat[at..].starts_with(r)) {
            return Err(RegexError::Unsupported(
                "recursion (?R) is not supported by the DREAM regex engine",
                at,
            ));
        }
        if !lexeme.starts_with('[') {
            continue;
        }
        // An empty `\Q\E` is no class member, so a range skips over it.
        let items: Vec<_> = class_items(pat, at)
            .filter(|&(_, item, kind)| !(kind == ClassItem::Quote && quote_body(item).is_empty()))
            .collect();
        // `start` is the item a pending `-` would make a range from.
        let mut start: Option<usize> = None;
        let mut index = 1;
        while index < items.len() {
            let (_, item, kind) = items[index];
            let next_closes = items
                .get(index + 1)
                .is_none_or(|&(_, _, next)| next == ClassItem::Close);
            if let Some(from) = start
                && (kind, item) == (ClassItem::Char, "-")
                && !next_closes
            {
                let (to_at, to, to_kind) = items[index + 1];
                let (_, from_item, from_kind) = items[from];
                if from_kind.is_set(from_item) || to_kind.is_set(to) {
                    return Err(RegexError::Unsupported(
                        "invalid range in character class",
                        to_at,
                    ));
                }
                start = None;
                index += 2;
                continue;
            }
            start = (kind != ClassItem::Close).then_some(index);
            index += 1;
        }
    }
    Ok(())
}

/// Rewrite each `\R` (any-newline) escape to the `bsr_anycrlf`-restricted form
/// `(?>\r\n|[\r\n])`: CR, LF, and the CRLF pair only (never VT/FF/NEL/LS/PS).
///
/// `fancy-regex`'s native `\R` matches the full Unicode newline set (PCRE2's
/// default `BSR_UNICODE`), so this pass only runs when `bsr_anycrlf` was
/// requested. The atomic group `(?>...)` with the CRLF alternative FIRST
/// mirrors PCRE2's atomic `\R`: once `\r\n` is consumed it is never split into
/// `\r` + `\n` on backtracking (probed OTP 29.0.5:
/// `re:run("\r\n","\\R",[bsr_anycrlf,{capture,all,index}])` -> `{match,[{0,2}]}`).
///
/// `\R` outside a character class is the only valid PCRE placement; an interior
/// `\R` (invalid in PCRE) is passed through untouched.
fn translate_bsr_anycrlf<'a>(pat: &'a str) -> Cow<'a, str> {
    if !pat.contains(r"\R") {
        return Cow::Borrowed(pat);
    }
    rewrite_lexemes(pat, None, |_, lexeme| {
        (lexeme == r"\R").then_some(r"(?>\r\n|[\r\n])")
    })
}

/// Does the pattern contain an inline flag group that toggles multiline (`m`)?
///
/// Scans for an unescaped `(?` outside a character class followed by an
/// option-letter run (`[imsxU-]`); a run containing `m` means the pattern
/// self-toggles multiline, so the caller cannot know statically whether a given
/// `$` is line-anchored. Used to conservatively suppress the default-`$`
/// rewrite in that (rare) case, preserving the engine's behaviour rather than
/// risking a wrong anchor.
fn has_inline_multiline_toggle(pat: &str) -> bool {
    lexemes(pat, None).any(|(at, lexeme)| {
        lexeme == "("
            && pat[at + 1..].strip_prefix('?').is_some_and(|options| {
                options
                    .bytes()
                    .take_while(|b| matches!(b, b'i' | b's' | b'x' | b'U' | b'-' | b'm'))
                    .any(|b| b == b'm')
            })
    })
}

/// Rewrite the end-anchors `$` and `\Z` to PCRE2's default "end of subject, or
/// immediately before a single trailing newline" semantics, which `fancy-regex`
/// does not provide (its non-multiline `$` is `\z`, the absolute end only; it
/// has no `\Z` at all). The faithful form is the zero-width lookahead
/// `(?=\n?\z)` (probed OTP 29.0.5: `re:run("a\n","a$")` -> `{match,[{0,1}]}`;
/// `re:run("a\n\n","a$")` -> `nomatch`; `re:run("a","a$")` -> `{match,[{0,1}]}`).
///
/// - `rewrite_dollar` rewrites bare `$`. The caller sets it only for the `lf`
///   convention with `multiline` off, `dollar_endonly` off, and no inline `m`
///   toggle -- the cases where a non-multiline `$` is unambiguously the default
///   end-anchor. With `dollar_endonly` the engine's `\z` is already correct, so
///   `$` is left untouched.
/// - `rewrite_bigz` rewrites `\Z` (independent of multiline in PCRE). Set for
///   the `lf` convention; otherwise `\Z` stays a `fancy-regex` parse error (an
///   honest bounded gap, never a silent mismatch).
///
/// `$`/`\Z` inside a character class or backslash-escaped (`\$`) are literal and
/// left untouched.
fn translate_dollar_anchors<'a>(
    pat: &'a str,
    rewrite_dollar: bool,
    rewrite_bigz: bool,
) -> Cow<'a, str> {
    if (!rewrite_dollar || !pat.contains('$')) && (!rewrite_bigz || !pat.contains(r"\Z")) {
        return Cow::Borrowed(pat);
    }
    const END: &str = "(?=\\n?\\z)";
    rewrite_lexemes(pat, None, |_, lexeme| match lexeme {
        r"\Z" if rewrite_bigz => Some(END),
        "$" if rewrite_dollar => Some(END),
        _ => None,
    })
}

/// Rewrite `^` / `$` for the match-time `notbol` / `noteol` options.
///
/// PCRE2 applies both at match time; DREAM's backend has no per-match flag, so
/// they become pattern rewrites and the compiled-pattern path builds a variant
/// program (see [`CompiledRegex::with_variant`]).
///
/// - `notbol` (`erl_bif_re.c` maps it to `PCRE2_NOTBOL`): `^` must not match at
///   the subject's start. `^` becomes `(?:^(?<=[\s\S]))` -- still the engine's
///   own start-of-line assertion, now additionally requiring a preceding
///   character. That is correct under every newline convention and under
///   `multiline` or not: without `multiline` the engine's `^` matches only at
///   position 0, where the lookbehind fails, which is PCRE2's documented
///   "causes circumflex never to match".
/// - `noteol` (`PCRE2_NOTEOL`): without `multiline`, `$` never matches, so it
///   becomes the never-matching class `[^\s\S]`. With `multiline`, `$` still
///   matches before every newline including a final one, so it becomes
///   `(?:$(?=[\s\S]))` -- the engine's end-of-line assertion plus a required
///   following character, which rules out the subject's end alone.
///
/// PCRE2 documents that `notbol` affects only `^` (never `\A`) and `noteol`
/// only `$` (never `\Z` or `\z`), so escaped anchors and the `\Z` rewrite in
/// [`translate_dollar_anchors`] are untouched. `^` / `$` inside a character
/// class or backslash-escaped are literal and left alone.
fn translate_bol_eol(pat: &str, notbol: bool, noteol: bool, multiline: bool) -> Cow<'_, str> {
    const BOL: &str = r"(?:^(?<=[\s\S]))";
    const EOL_MULTILINE: &str = r"(?:$(?=[\s\S]))";
    const NEVER: &str = r"[^\s\S]";
    // A leading `^` inside a character class is negation rather than an
    // anchor; classes are single lexemes, so they never reach the match.
    rewrite_lexemes(pat, None, |_, lexeme| match lexeme {
        "^" if notbol => Some(BOL),
        "$" if noteol => Some(if multiline { EOL_MULTILINE } else { NEVER }),
        _ => None,
    })
}

/// Whether two capturing groups in `pattern` carry the SAME name -- the
/// condition PCRE2 rejects unless `dupnames` is set.
fn has_duplicate_group_name(pattern: &str) -> bool {
    let mut names: Vec<String> = pattern_group_names(pattern).into_iter().flatten().collect();
    if names.len() < 2 {
        return false;
    }
    names.sort_unstable();
    names.windows(2).any(|w| w[0] == w[1])
}

/// Apply the [`CompileFlags`] pattern rewrites + `RegexBuilder` setters and
/// build the regex. Shared by `re:compile/{1,2}` and the Path-B raw-pattern
/// shape of `re:run/3`, `re:replace/4`, and `re:split/3` so that an inline
/// string pattern carrying compile options (`caseless`, `multiline`, ...)
/// behaves identically to a pre-compiled MP built from the same options.
///
/// OTP compiles a string pattern inside `re:run/replace/split` with the
/// compile options present in the same options list (erl_bif_re.c run path),
/// so the run-side Path B must honour them rather than compiling flag-free.
fn build_regex_with_flags(pattern_str: &str, flags: &CompileFlags) -> Result<Regex, RegexError> {
    let extended = flags.ignore_whitespace.then_some(flags.newline);
    // Honest-error guard, on the caller's pattern so its offsets are the
    // caller's: refuse whole-pattern recursion `(?R)`, which fancy-regex would
    // silently mismatch, and set escapes used as class range endpoints. A
    // quoted `\Q(?R)\E` or a commented one is not a group ([`lexemes`]).
    check_pattern(pattern_str, extended).map_err(|error| match error {
        // A byte pattern reaches here Latin-1 decoded; report input bytes.
        RegexError::Unsupported(message, at) if !flags.unicode => {
            RegexError::Unsupported(message, pattern_str[..at].chars().count())
        }
        error => error,
    })?;
    // `extended` (PCRE2 `PCRE2_EXTENDED`): strip unescaped whitespace and
    // `#` comments outside character classes and quotation blocks. DREAM does
    // this itself rather than via the engine's `ignore_whitespace` flag: the
    // `regex`-crate flag drops even an ESCAPED space (`a\ b` -> `ab`, a silent
    // mismatch) and rejects whitespace inside a class (`a[ ]b` -> compile
    // error), neither of which is PCRE behaviour (probed OTP 29.1.2:
    // `re:run("a b","a\\ b",[extended])` -> `{match,...}`;
    // `re:run("a b","a[ ]b",[extended])` -> `{match,...}`). It runs before
    // `\Q...\E` expansion, so a comment ends at its newline even after a `\Q`.
    let extended_cow = match extended {
        Some(newline) => translate_extended(pattern_str, newline),
        None => Cow::Borrowed(pattern_str),
    };
    // `\Q...\E` quotation blocks are expanded next so later passes never
    // misread the quoted literal text as metaconstructs. OTP/PCRE support
    // `\Q...\E`; fancy-regex parse-errors on `\Q`.
    let pattern_cow = translate_quote_blocks(&extended_cow);
    let pattern_str = pattern_cow.as_ref();
    // Duplicate subpattern names are a real ambiguity, which is why PCRE2 makes
    // the caller opt in with `dupnames` before it will resolve them
    // (`PCRE2_DUPNAMES`; without it the compile fails with "two named
    // subpatterns have the same name"). Accepting the pattern silently would
    // leave a later `{capture, ['FOO'], _}` resolving to whichever branch the
    // engine happens to prefer, so refuse it here as OTP does. `dupnames`
    // itself is already honoured, so this is only the missing refusal.
    if !flags.dupnames && has_duplicate_group_name(pattern_str) {
        return Err(RegexError::Unsupported(
            "two named subpatterns have the same name (dupnames not set)",
            0,
        ));
    }
    // Pattern rewrites apply no_auto_capture to the original source, then
    // line-anchor suppression, ungreedy and PCRE-quirks translation.
    // Inline and precompiled patterns share this order.
    let mut pat: Cow<'_, str> = if flags.no_auto_capture {
        Cow::Owned(rewrite_no_auto_capture(pattern_str))
    } else {
        Cow::Borrowed(pattern_str)
    };
    // Match-time `notbol` / `noteol` (PCRE2 applies these per match; DREAM
    // expresses them in the pattern).
    if flags.notbol || flags.noteol {
        let multiline = flags.multi_line || has_inline_multiline_toggle(&pat);
        if let Cow::Owned(s) = translate_bol_eol(&pat, flags.notbol, flags.noteol, multiline) {
            pat = Cow::Owned(s);
        }
    }
    // `firstline` bounds candidate start positions, not the pattern, so the
    // matcher enforces it ([`firstline_limit`]).
    if flags.swap_greed {
        pat = Cow::Owned(format!("(?U){pat}"));
    }
    // PCRE backref spellings fancy-regex does not read as backrefs
    // (`\g{name}`, `\k{name}`, `\g{N}`, `\g{-N}`) -> `\k<...>`.
    match translate_backrefs(&pat) {
        Cow::Borrowed(_) => {}
        Cow::Owned(s) => pat = Cow::Owned(s),
    }
    // `\w`/`\d`/`\s` are ASCII-only in OTP unless `ucp`; the regex crate
    // defaults to Unicode-aware, so ASCII-fy them when `ucp` is absent.
    if !flags.ucp {
        match translate_ascii_classes(&pat) {
            Cow::Borrowed(_) => {}
            Cow::Owned(s) => pat = Cow::Owned(s),
        }
    }
    match translate_pcre_quirks(&pat) {
        Cow::Borrowed(_) => {}
        Cow::Owned(s) => pat = Cow::Owned(s),
    }
    // `\R` (any-newline): `fancy-regex`'s native `\R` is PCRE2's default
    // `bsr_unicode` set exactly, so only `bsr_anycrlf` needs a rewrite.
    if flags.bsr == BsrMode::AnyCrLf {
        match translate_bsr_anycrlf(&pat) {
            Cow::Borrowed(_) => {}
            Cow::Owned(s) => pat = Cow::Owned(s),
        }
    }
    // End-anchors `$` / `\Z`: give bare `$` PCRE2's default "end or before a
    // final newline" meaning (the engine's non-multiline `$` is `\z`), and add
    // `\Z` support (the engine has none). Only under the `lf` convention; the
    // bare-`$` rewrite is suppressed under `multiline`, `dollar_endonly`, or an
    // inline `m` toggle -- the cases where `\z` is already correct or the anchor
    // is ambiguous. See [`translate_dollar_anchors`].
    let newline_is_lf = flags.newline == NewlineConvention::Lf;
    let rewrite_dollar = newline_is_lf
        && !flags.multi_line
        && !flags.dollar_endonly
        && !has_inline_multiline_toggle(&pat);
    if newline_is_lf {
        match translate_dollar_anchors(&pat, rewrite_dollar, newline_is_lf) {
            Cow::Borrowed(_) => {}
            Cow::Owned(s) => pat = Cow::Owned(s),
        }
    }
    // Honest-error for unsupported newline conventions. `cr` and `any` have
    // no engine equivalent; using the `lf` default would silently diverge,
    // which is worse than an honest error. Return `Unsupported` so:
    //   - `the selected compiler` surfaces a `{error, {Charlist, 0}}` tuple, and
    //   - `the selected matcher`'s inline-pattern path raises `error:badarg`.
    if flags.newline.is_notsup() {
        return Err(RegexError::Unsupported(
            "{newline, cr|any} is not supported by the DREAM regex engine; \
             use {newline, lf|crlf|anycrlf}",
            0,
        ));
    }
    // `caseless` is an inline `(?i)` rather than the builder setter, which
    // would override the case-sensitive `(?-i:...)` groups that keep `\w` /
    // `\W` ASCII-only ([`translate_ascii_classes`]).
    if flags.case_insensitive {
        pat = Cow::Owned(format!("(?i){pat}"));
    }
    let mut builder = fancy_regex::RegexBuilder::new(&pat);
    builder.multi_line(flags.multi_line);
    builder.dot_matches_new_line(flags.dot_matches_new_line);
    builder.find_not_empty(flags.notempty);
    if let Some(limit) = flags.match_limit {
        builder.backtrack_limit(limit as usize);
    }
    let _ = flags.match_limit_recursion;
    // `{newline, anycrlf}` / `{newline, crlf}` (approx): set the engine's
    // CRLF flag. This makes `.` skip `\r` and `\n`, and makes `^`/`$` in
    // multiline mode anchor at `\r\n`, `\r`, and `\n` (never between them).
    //
    // For `anycrlf` this is an exact match for OTP semantics.
    //
    // For strict `crlf` this is an approximation: OTP's strict CRLF mode
    // treats ONLY `\r\n` as a line terminator (bare `\r` or bare `\n` do
    // NOT act as anchors; `.` matches them). The engine's CRLF flag treats
    // bare `\r` and bare `\n` as additional terminators (same as `anycrlf`).
    // This is a documented residual gap -- correct for well-formed Windows
    // text (where every line ends with `\r\n`). See the module-level note.
    if flags.newline.needs_crlf_flag() {
        builder.crlf(true);
    }
    // `extended` is handled by `translate_extended` above (the engine's
    // `ignore_whitespace` flag diverges from PCRE), so it is NOT set here.
    // `unicode` is the default and a no-op (see `the selected compiler`).
    let _ = flags.unicode;
    // `dupnames` is handled by engine routing (`compile_engine`), never by the
    // fancy builder; read it here so the field is not dead in a default build.
    let _ = flags.dupnames;
    if flags.anchored {
        // Validate before grouping so an invalid original cannot consume our
        // group delimiters. Native \G tests the candidate before \K changes
        // its reported span. The final mode change and newline also preserve
        // an extended-mode comment at the original pattern's end.
        drop(builder.build().map_err(RegexError::from)?);
        builder.pattern(format!("\\G(?:{pat}(?x)\n)"));
    }
    builder.build().map_err(RegexError::from)
}

/// Collect named captures in the sorted order exposed by `re:inspect/2`.
fn sorted_group_names(regex: &Regex) -> Vec<String> {
    let mut names: Vec<String> = regex
        .capture_names()
        .flatten()
        .map(|n| n.to_owned())
        .collect();
    names.sort();
    names
}

/// Replace a `CaptureSpec::AllNames` with the concrete sorted-name `Named`
/// spec for `regex`. A pattern with no named groups keeps no captures (the
/// caller emits the bare `match` atom, matching OTP's `{capture, all_names}`
/// on a name-free pattern). Other specs pass through unchanged.
fn resolve_capture_spec<'a>(spec: &'a CaptureSpec, regex: &Regex) -> Cow<'a, CaptureSpec> {
    match spec {
        CaptureSpec::AllNames => {
            let names = sorted_group_names(regex);
            if names.is_empty() {
                Cow::Owned(CaptureSpec::None)
            } else {
                Cow::Owned(CaptureSpec::Named(
                    names.into_iter().map(CaptureKey::Name).collect(),
                ))
            }
        }
        other => Cow::Borrowed(other),
    }
}

/// Whether this capture spec asks for nothing to be captured, in either of
/// the two spellings OTP accepts.
///
/// `re.erl`'s `run/3` documentation: "Disabling capturing can be done either
/// by specifying `none` or an empty list as `ValueSpec`." Both reach the same
/// `postprocess({match,_},none,_,_,_) -> match` clause, because
/// `process_parameters/5` folds an empty `ValueSpec` list into `none` before
/// post-processing runs.
fn captures_nothing(spec: &CaptureSpec) -> bool {
    match spec {
        CaptureSpec::None => true,
        CaptureSpec::Named(keys) => keys.is_empty(),
        CaptureSpec::All
        | CaptureSpec::First
        | CaptureSpec::AllButFirst
        | CaptureSpec::AllNames => false,
    }
}

/// Reject empty matches inside the engine so it can backtrack to a nonempty
/// alternative at the same position. the pinned OTP `erl_bif_re.c::parse_options`
/// distinguishes NOTEMPTY from NOTEMPTY_ATSTART. The latter rejects empties
/// only at the initial search offset; later empty matches remain admissible.
fn find_match<'t>(
    regex: &Regex,
    nonempty: Option<&Regex>,
    text: &'t str,
    start: usize,
    options: &RunOptions,
) -> Result<Option<Captures<'t>>, fancy_regex::Error> {
    let mut caps = if options.notempty {
        let Some(ne) = nonempty else {
            return Ok(None);
        };
        match ne.captures_from_pos(text, start)? {
            Some(c) => c,
            None => return Ok(None),
        }
    } else {
        match regex.captures_from_pos(text, start)? {
            Some(c) => c,
            None => return Ok(None),
        }
    };
    if options.notempty_atstart && !options.notempty {
        let Some(matched) = caps.get(0) else {
            return Ok(None);
        };
        if matched.start() == start && matched.end() == start {
            if let Some(ne) = nonempty
                && let Some(retry) = ne.captures_from_pos(text, start)?
            {
                return Ok(Some(retry));
            }
            if options.anchored {
                return Ok(None);
            }
            let Some(ch) = text[start..].chars().next() else {
                return Ok(None);
            };
            let next = start + ch.len_utf8();
            match regex.captures_from_pos(text, next)? {
                Some(c) => caps = c,
                None => return Ok(None),
            }
        }
    }
    Ok(Some(caps))
}

#[derive(Debug, Default, Clone)]
pub(crate) struct RunOptions {
    /// Under an unanchored `firstline` program, the last byte offset a match
    /// may start at ([`firstline_limit`]). Set by the caller, which knows the
    /// subject and the program's newline convention.
    pub(crate) firstline_limit: Option<usize>,
    pub(crate) capture_spec: CaptureSpec,
    pub(crate) capture_type: CaptureType,
    pub(crate) global: bool,
    /// `{offset, N}` -- start the search N bytes into the (flattened) subject.
    /// Reported match offsets stay ABSOLUTE byte offsets into the original
    /// subject (OTP `erl_bif_re.c` `startoffset`; the `re.erl` `grun2` global
    /// loop drives continuations by passing `[{offset,X}|Opts]` to
    /// `internal_run/4`). Both the single-match and `global` paths honour it.
    pub(crate) offset: usize,
    /// `notempty` -- a match whose whole-match (group 0) span is EMPTY is
    /// rejected; the engine keeps scanning forward for the first NON-empty
    /// match (OTP `erl_bif_re.c` maps it to `PCRE2_NOTEMPTY`). Probed against
    /// The pinned OTP: `re:run("baa","a*",[notempty])` -> `{match,[{1,2}]}` (skips
    /// the empty match at offset 0), `re:run("abc","x*",[notempty])` ->
    /// `nomatch` (no non-empty match exists).
    pub(crate) notempty: bool,
    /// Reject an empty match only at the original search offset. A nonempty
    /// alternative there is still tried before accepting a later match.
    pub(crate) notempty_atstart: bool,
    /// `anchored` -- the match must begin exactly where the search starts.
    ///
    /// OTP sets both the compile-time and the match-time PCRE2 bit
    /// (`erl_bif_re.c` `parse_options`, `am_anchored`), and on a PRECOMPILED
    /// pattern only the match-time bit can apply -- which is why `anchored` is
    /// the one anchoring option that is not a "unique compile option" and does
    /// not make `re:run/3` refuse a compiled pattern. A native \G assertion
    /// checks the candidate start before \K can reset the reported capture
    /// start, including each iteration of the loaded global helper.
    pub(crate) anchored: bool,
    /// `notbol` / `noteol` -- match-time line-anchor suppression. Threaded to
    /// [`CompiledRegex::with_variant`] on the compiled-pattern path and folded
    /// into the compile flags on the inline-pattern path.
    pub(crate) notbol: bool,
    pub(crate) noteol: bool,
    /// A `{newline, Type}` or `bsr_*` option in the run list.
    ///
    /// PCRE2 supports both only at compile time, so OTP compares them against
    /// the compiled pattern's settings and raises `badarg` when they differ,
    /// accepting an unchanged one (`erl_bif_re.c`, the `opts.newline |
    /// opts.bsr` block of the precompiled branch).
    pub(crate) newline: Option<NewlineConvention>,
    pub(crate) bsr: Option<BsrMode>,
    /// A run option that PCRE2 can only honour at COMPILE time was present.
    ///
    /// OTP's `PARSE_FLAG_UNIQUE_COMPILE_OPT`. On a precompiled pattern the
    /// option cannot be applied, and OTP refuses with `badarg` rather than
    /// ignoring it (`erl_bif_re.c`, first test of the precompiled branch).
    pub(crate) compile_only_opt: bool,
    /// `report_errors` -- answer with an `{error, _}` TERM where the run would
    /// otherwise raise or degrade to `nomatch`. OTP returns
    /// `{error, {compile, {Message, Position}}}` for a pattern that does not
    /// compile, instead of the `badarg` the same call raises without the
    /// option (`erl_bif_re.c`, `PARSE_FLAG_REPORT_ERRORS` in the inline-pattern
    /// branch).
    pub(crate) report_errors: bool,
    /// `{match_limit, N}` -- caller-requested match/backtracking step limit.
    pub(crate) match_limit: Option<u32>,
    /// `{match_limit_recursion, N}` -- caller-requested recursion/depth limit.
    pub(crate) match_limit_recursion: Option<u32>,
}

#[derive(Debug, Default, Clone)]
pub(crate) enum CaptureSpec {
    #[default]
    All,
    First,
    None,
    AllButFirst,
    /// `{capture, all_names}` -- the named groups only, in the SORTED name
    /// order OTP's `re:inspect(MP, namelist)` reports (`erl_bif_re.c`
    /// `build_capture` resolves `am_all_names` to the compiled name table,
    /// which PCRE2 stores sorted). Resolved to a concrete `Named` list in
    /// [`selected::start`] once the regex (and thus its name table) is known;
    /// a pattern with no named groups yields the bare `match` atom.
    AllNames,
    Named(Vec<CaptureKey>),
}

#[derive(Debug, Clone)]
pub(crate) enum CaptureKey {
    Name(String),
    Index(usize),
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) enum CaptureType {
    #[default]
    Index,
    Binary,
    List,
}

/// The number of capture entries OTP's `{capture, all, _}` (and `all_but_first`)
/// emits: `1 + the highest-numbered group that participated in the match`.
///
/// OTP / PCRE2 truncate the ovector at the highest group that was actually
/// set, so trailing optional groups that did not participate are dropped
/// entirely (not emitted as `[]`/`<<>>`/`{-1,0}`). A non-participating group
/// that sits *below* a higher participating group is still emitted as the
/// unmatched placeholder. `fancy_regex` always reports `caps.len()` slots, so
/// without this bound DREAM over-reports trailing unmatched groups -- a real
/// BEAM-compat divergence (e.g. `re:run("29","(\\d+)(\\d+)?")` returned
/// `["29","29",[]]` where OTP returns `["29","29"]`).
///
/// Reference: PCRE2 `pcre2_match` return value (`1 + highest set group`),
/// surfaced through OTP `erts/emulator/beam/erl_bif_re.c` building the result
/// list from `loop_count` ovector pairs.
fn participating_group_count(caps: &Captures<'_>) -> usize {
    (0..caps.len())
        .rev()
        .find(|&i| caps.get(i).is_some())
        .map_or(0, |i| i + 1)
}

/// Capture-group names by group index, parsed from the pattern source.
///
/// Index 0 is the whole match and is always `None`; index `n` is the `n`th
/// capturing group in declaration order.
///
/// This exists because `fancy-regex` cannot answer a duplicate-name lookup:
/// given two groups both named `prefix` it reports `[None, Some("line_number"),
/// None, Some("prefix"), Some("content")]` -- the name is silently dropped from
/// every duplicate but the last. Both groups are compiled and both match
/// exactly as PCRE2 does (`{capture, all}` is already byte-identical to OTP);
/// only the name table is lossy, so parsing the pattern restores it without
/// needing PCRE2.
///
/// Group-opening forms follow PCRE: a bare `(` captures, `(?<name>`,
/// `(?'name'` and `(?P<name>` capture under a name, and every other `(?...`
/// or `(*...` form does not capture, including the `(?<=` / `(?<!`
/// lookbehinds, which share a prefix with the named form. Escapes, character
/// classes and `(?#...)` comments are single [`lexemes`], so group-like text
/// inside them is never counted.
fn pattern_group_names(pattern: &str) -> Vec<Option<String>> {
    let mut names: Vec<Option<String>> = vec![None];
    let mut skip_to = 0;
    for (at, lexeme) in lexemes(pattern, None) {
        if at < skip_to || lexeme != "(" {
            continue;
        }
        let rest = &pattern[at + 1..];
        if !rest.starts_with(['?', '*']) {
            names.push(None);
            continue;
        }
        // The `(1)`, `(<name>)` or `(R)` reference of a conditional group
        // `(?(...)` is not a group; an assertion condition `(?(?=...)` is
        // scanned as usual.
        if let Some(condition) = rest.strip_prefix("?(")
            && !condition.starts_with(['?', '*'])
        {
            skip_to = condition
                .find(')')
                .map_or(pattern.len(), |close| at + 3 + close + 1);
            continue;
        }
        let named = ["?P<", "?<", "?'"].iter().find_map(|opener| {
            let body = rest.strip_prefix(opener)?;
            if opener.ends_with('<') && body.starts_with(['=', '!']) {
                return None;
            }
            let terminator = if opener.ends_with('\'') { '\'' } else { '>' };
            let end = body.find(terminator).unwrap_or(body.len());
            skip_to = at + 1 + opener.len() + end;
            Some(body[..end].to_owned())
        });
        if let Some(name) = named {
            names.push(Some(name));
        }
    }
    names
}

/// Resolve a by-name capture the way PCRE2 does under `dupnames`.
///
/// PCRE2's `pcre2_substring_get_byname` returns the first group of that name
/// which PARTICIPATED in the match; a single-group name is the ordinary case
/// and stays on `fancy-regex`'s own lookup. When no duplicate participated the
/// result is `None`, which renders as the empty capture -- also what OTP emits.
fn resolve_named_capture<'t>(
    caps: &Captures<'t>,
    group_names: &[Option<String>],
    name: &str,
) -> Option<fancy_regex::Match<'t>> {
    let mut indices = group_names
        .iter()
        .enumerate()
        .filter(|(_, declared)| declared.as_deref() == Some(name))
        .map(|(index, _)| index);
    let Some(first) = indices.next() else {
        return caps.name(name);
    };
    let Some(second) = indices.next() else {
        return caps.get(first);
    };
    [first, second]
        .into_iter()
        .chain(indices)
        .find_map(|index| caps.get(index))
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // F1 -- \Q...\E quotation block handling (translate_quote_blocks)
    // OTP: PCRE2 pcre2pattern(3) "Quoted substrings" section. The `\Q...\E`
    // expansion is an always-on pipeline pass (it must apply with or without
    // the `no_auto_capture` option), so it lives in `translate_quote_blocks`
    // and runs ahead of `rewrite_no_auto_capture` and the other translations
    // (only `extended` stripping precedes it), so a quoted metachar is never
    // misread as a metaconstruct.
    // -----------------------------------------------------------------------

    // \Qabc\E: plain literal span -- no metacharacters, passes through as-is.
    #[test]
    fn quote_block_plain_literal() {
        let out = translate_quote_blocks(r"\Qabc\E");
        assert_eq!(out, "abc");
    }

    // \Q(foo)\E: parens inside the quotation must be escaped to literals, so a
    // later `rewrite_no_auto_capture` (or the group parser) never sees a `(`.
    #[test]
    fn quote_block_parens_escaped() {
        let out = translate_quote_blocks(r"\Q(foo)\E");
        // `(` and `)` are metacharacters -> escaped as `\(` and `\)`.
        assert_eq!(out, r"\(foo\)");
    }

    // \Q[\E: bracket inside quotation must be escaped so the engine does not
    // treat it as the start of a character class.
    #[test]
    fn quote_block_bracket_escaped() {
        let out = translate_quote_blocks(r"\Q[\E");
        assert_eq!(out, r"\[");
    }

    // Unterminated \Q (no \E) -- consume to end of pattern without panic.
    #[test]
    fn quote_block_unterminated_survives() {
        let out = translate_quote_blocks(r"\Qabc");
        assert_eq!(out, "abc");
    }

    // \Q...\E followed by a capturing group: after the quote pass, the group
    // survives unchanged for `rewrite_no_auto_capture` to demote to `(?:x)`.
    #[test]
    fn quote_block_then_no_auto_capture_group() {
        // The pipeline order is translate_quote_blocks -> rewrite_no_auto_capture.
        let out = rewrite_no_auto_capture(&translate_quote_blocks(r"\Qabc\E(x)"));
        assert_eq!(out, r"abc(?:x)");
    }

    // -----------------------------------------------------------------------
    // F2 -- POSIX / nested character class depth tracking (rewrite_no_auto_capture)
    // OTP: PCRE2 supports `[[:alpha:]]` and nested classes.
    // -----------------------------------------------------------------------

    // Depth-tracking at the rewrite level: verify `rewrite_no_auto_capture` for
    // a pattern with a POSIX class plus a capturing group emits `(?:` for the group.
    #[test]
    fn rewrite_no_auto_capture_posix_class_depth() {
        // `[[:alpha:]](x)` -- the `(x)` is outside the POSIX class; must become `(?:x)`.
        let out = rewrite_no_auto_capture("[[:alpha:]](x)");
        assert_eq!(out, "[[:alpha:]](?:x)");
    }

    // F17 fix: `&` and `~` are not regex metacharacters; `escape_regex_meta`
    // must emit them as-is inside a `\Q...\E` block rather than adding a
    // spurious backslash.
    #[test]
    fn escape_regex_meta_does_not_escape_ampersand_or_tilde() {
        // A `\Q...\E` span containing `&` and `~` -- neither should be backslash-escaped.
        let out = translate_quote_blocks(r"\Qfoo&bar~baz\E");
        // All characters are literals; only regex metachars in the span would be escaped.
        assert_eq!(out, "foo&bar~baz");
    }

    // ---- PCRE-quirks translation ---------------------------------------

    /// PCRE: `]` immediately after `[` is literal -- escape so Rust accepts.
    #[test]
    fn translate_quirks_close_bracket_first_in_class() {
        assert_eq!(translate_pcre_quirks("[]a]"), "[\\]a]");
        assert_eq!(translate_pcre_quirks("[^]a]"), "[^\\]a]");
    }

    /// PCRE: `[` is always literal inside a class; Rust reads `[[` as a
    /// nested set. Escape every bare `[` inside a class.
    #[test]
    fn translate_quirks_open_bracket_inside_class() {
        assert_eq!(translate_pcre_quirks("[[abc]"), "[\\[abc]");
        // Multiple `[` in the same class.
        assert_eq!(translate_pcre_quirks("[a[b[c]"), "[a\\[b\\[c]");
    }

    /// Escapes inside a class pass through untouched: `\[` stays `\[`.
    #[test]
    fn translate_quirks_preserves_existing_escapes() {
        assert_eq!(translate_pcre_quirks("[\\[\\]abc]"), "[\\[\\]abc]");
    }

    /// Patterns with no character classes pass through untouched.
    #[test]
    fn translate_quirks_passthrough_no_class() {
        let pat = "^abc(?:def)*\\d+$";
        assert_eq!(translate_pcre_quirks(pat), pat);
    }

    /// `[` outside a class is the *opening* of a class; do not escape it.
    #[test]
    fn translate_quirks_outer_open_bracket_untouched() {
        // `[abc]` is a normal class -- no change.
        assert_eq!(translate_pcre_quirks("[abc]"), "[abc]");
        // Followed by a literal `[` in another class.
        assert_eq!(translate_pcre_quirks("[abc][[x]"), "[abc][\\[x]");
    }

    // -- Named backreferences -------------------------------------------------
    // PCRE/OTP accept several backref spellings; `fancy-regex` only reads the
    // `\k<name>` / `\k'name'` / numbered / relative forms natively, so the
    // brace forms are translated. Ground truth (the pinned OTP):
    //   re:run("hello hello","(?<w>\\w+) \\g{w}",[{capture,first,list}])
    //     -> {match,["hello hello"]}
    // and identically for \k{w}, \k<w>, \k'w', (?P=w).

    #[test]
    fn rewrite_brace_backref_unit() {
        // \g{...} accepts name + number; \k{...} accepts name only.
        assert_eq!(rewrite_brace_backref("w", true).as_deref(), Some(r"\k<w>"));
        assert_eq!(
            rewrite_brace_backref("12", true).as_deref(),
            Some(r"\k<12>")
        );
        assert_eq!(
            rewrite_brace_backref("-1", true).as_deref(),
            Some(r"\k<-1>")
        );
        assert_eq!(
            rewrite_brace_backref("+2", true).as_deref(),
            Some(r"\k<+2>")
        );
        // \k{N} numeric -> None (not translated; left to fail compile).
        assert_eq!(rewrite_brace_backref("1", false), None);
        // Name still allowed for \k{name}.
        assert_eq!(
            rewrite_brace_backref("foo", false).as_deref(),
            Some(r"\k<foo>")
        );
    }

    #[test]
    fn translate_backrefs_skips_class_and_escaped() {
        // A `\g{` inside a character class is NOT a backref position.
        assert_eq!(translate_backrefs(r"[\g{w}]"), r"[\g{w}]");
        // A literal escaped backslash before g{ -- `\\g{w}` -- is left alone.
        assert_eq!(translate_backrefs(r"\\g{w}"), r"\\g{w}");
        // The real thing translates.
        assert_eq!(translate_backrefs(r"\g{w}"), r"\k<w>");
    }

    #[test]
    fn translate_ascii_classes_unit() {
        assert_eq!(translate_ascii_classes(r"\w"), r"(?-i:[0-9A-Za-z_])");
        assert_eq!(translate_ascii_classes(r"\d"), r"[0-9]");
        assert_eq!(translate_ascii_classes(r"\W"), r"(?-i:[^0-9A-Za-z_])");
        // Inside a class: bare body, no nested brackets.
        assert_eq!(translate_ascii_classes(r"[\dx]"), r"[0-9x]");
        // `\w` / `\W` leave the class as case-sensitive alternatives.
        assert_eq!(
            translate_ascii_classes(r"[\wé]"),
            r"(?:(?-i:[0-9A-Za-z_])|[é])"
        );
        assert_eq!(
            translate_ascii_classes(r"[^\W]"),
            r"(?:(?!(?-i:[^0-9A-Za-z_]))[\s\S])"
        );
        // An unterminated class is left for the engine to refuse.
        assert_eq!(translate_ascii_classes(r"[\d"), r"[\d");
        // Escaped \\w (literal backslash + w) is untouched.
        assert_eq!(translate_ascii_classes(r"\\w"), r"\\w");
        // A negated escape inside a class becomes its ASCII complement ranges.
        assert_eq!(
            translate_ascii_classes(r"[\D]"),
            r"[\x00-\x2F\x3A-\x{10FFFF}]"
        );
        // The class ends where PCRE2 ends it: after a POSIX item and after a
        // leading literal `]`, an escape is still inside the class.
        assert_eq!(translate_ascii_classes(r"[[:alpha:]\d]"), r"[[:alpha:]0-9]");
        assert_eq!(translate_ascii_classes(r"[]\d]\d"), r"[]0-9][0-9]");
    }

    // -- dupnames: duplicate named groups -------------------------------------

    /// A by-name capture resolves to the first group of that name which
    /// PARTICIPATED in the match, which is `pcre2_substring_get_byname`'s rule
    /// and therefore OTP's.
    ///
    /// `fancy-regex` compiles both groups correctly but keeps only the LAST
    /// duplicate's name -- for `(?<x>a)|(?<x>b)` it reports
    /// `[None, None, Some("x")]` -- so its own lookup answers the empty capture
    /// whenever the participating twin is the earlier one. DREAM resolves
    /// through its own pattern-derived table instead.
    ///
    /// The pinned OTP:
    /// `re:run("ab", "(?<x>a)|(?<x>b)", [dupnames, {capture,[x],list}])`
    /// -> `{match, ["a"]}`.
    #[test]
    fn pattern_group_names_does_not_count_lookbehind_as_a_group() {
        assert_eq!(
            pattern_group_names(r"(?<=x)(?<a>y)"),
            vec![None, Some("a".to_owned())]
        );
        assert_eq!(
            pattern_group_names(r"(?<!x)(?'b'y)(z)"),
            vec![None, Some("b".to_owned()), None]
        );
        // A `(` inside a character class is literal, not a group.
        assert_eq!(
            pattern_group_names(r"[(](?P<c>y)"),
            vec![None, Some("c".to_owned())]
        );
        // An escaped paren is literal too.
        assert_eq!(
            pattern_group_names(r"\((?<d>y)"),
            vec![None, Some("d".to_owned())]
        );
        // A `[` inside a class is a member, so the class still ends at `]`.
        assert_eq!(
            pattern_group_names(r"[[](?<e>x)"),
            vec![None, Some("e".to_owned())]
        );
        // A comment group's body is not pattern syntax.
        assert_eq!(
            pattern_group_names(r"(?#(x)(?<f>y)"),
            vec![None, Some("f".to_owned())]
        );
        // A conditional group's reference is not a group.
        assert_eq!(
            pattern_group_names(r"(a)?(?(1)y|z)(?<n>)"),
            vec![None, None, Some("n".to_owned())]
        );
    }

    #[test]
    fn class_end_follows_pcre2_class_grammar() {
        assert_eq!(class_end("[ab]c", 0), 4);
        // A leading `]` (also after `^`) is a member.
        assert_eq!(class_end("[]a]c", 0), 4);
        assert_eq!(class_end("[^]a]c", 0), 5);
        // A POSIX item's `]` does not close the class; a plain `[` is a member.
        assert_eq!(class_end("[[:alpha:] ]c", 0), 12);
        assert_eq!(class_end("[[]c", 0), 3);
        // An escaped `]` is a member; an unterminated class runs to the end.
        assert_eq!(class_end(r"[\]]c", 0), 4);
        assert_eq!(class_end("[ab", 0), 3);
    }

    #[test]
    fn translate_extended_follows_class_and_newline_grammar() {
        let lf = NewlineConvention::Lf;
        assert_eq!(translate_extended("[[:alpha:] ] a", lf), "[[:alpha:] ]a");
        assert_eq!(translate_extended("[]a ] b", lf), "[]a ]b");
        assert_eq!(translate_extended("a\u{85}b", lf), "ab");
        assert_eq!(
            translate_extended("a#c\rb", NewlineConvention::AnyCrLf),
            "ab"
        );
        assert_eq!(
            translate_extended("a#c\nb\r\nd", NewlineConvention::CrLf),
            "ad"
        );
        // Quotation blocks and `(?#...)` groups are copied whole, and a `\Q`
        // inside a `#` comment is comment text.
        assert_eq!(translate_extended(r"\Qa b\E c", lf), r"\Qa b\Ec");
        assert_eq!(translate_extended("a#\\Q\nb", lf), "ab");
        assert_eq!(translate_extended("a (?# x ) b", lf), "a(?# x )b");
        assert_eq!(translate_extended(r"a\ b", lf), r"a\x20b");
    }

    // -- helper unit tests ----------------------------------------------------

    #[test]
    fn posix_class_end_detects_posix_classes() {
        // `[[:alpha:]]` -- the inner `[:alpha:]` starts at byte 1.
        assert_eq!(posix_class_end(b"[[:alpha:]]", 1), Some(10));
        // Negated `[:^digit:]`.
        assert_eq!(posix_class_end(b"[[:^digit:]]", 1), Some(11));
        // Not a POSIX class: bare nested `[` (prim_tty shape).
        assert_eq!(posix_class_end(br"[[\]()]", 1), None);
        // `[=a=]` equivalence class is NOT a `[:name:]` POSIX class.
        assert_eq!(posix_class_end(b"[[=a=]]", 1), None);
        // Empty name `[::]` is not a POSIX class.
        assert_eq!(posix_class_end(b"[[::]]", 1), None);
    }

    #[test]
    fn translate_quote_blocks_escapes_literals() {
        // Quoted metacharacters become escaped literals.
        assert_eq!(translate_quote_blocks(r"a\Q.+b\Ec"), r"a\.\+bc");
        // Unterminated `\Q` quotes to end-of-pattern.
        assert_eq!(translate_quote_blocks(r"a\Q.b"), r"a\.b");
        // A `\Q` inside a character class IS a quote start in PCRE (probed OTP
        // 29.0.5: `[\Q]` quotes the `]` and leaves the class unterminated), so
        // the `]` is emitted escaped rather than closing the class.
        assert_eq!(translate_quote_blocks(r"[\Q]"), r"[\]");
        // A quoted `-` inside a class is a member, not a range.
        assert_eq!(translate_quote_blocks(r"[a\Q-\Ez]"), r"[a\-z]");
        // No `\Q` -- pattern is unchanged.
        assert_eq!(translate_quote_blocks(r"a(b)c"), r"a(b)c");
    }

    #[test]
    fn check_pattern_rejects_recursion_and_set_ranges() {
        assert!(matches!(
            check_pattern(r"(?R)", None),
            Err(RegexError::Unsupported(_, 0))
        ));
        assert!(matches!(
            check_pattern(r"\((?:[^()]|(?R))*\)", None),
            Err(RegexError::Unsupported(_, _))
        ));
        // `(?0)` whole-pattern recursion is rejected too.
        assert!(matches!(
            check_pattern(r"(?0)", None),
            Err(RegexError::Unsupported(_, 0))
        ));
        // Ordinary patterns and lookarounds pass.
        assert!(check_pattern(r"foo(?=bar)", None).is_ok());
        assert!(check_pattern(r"(?<=foo)bar", None).is_ok());
        assert!(check_pattern(r"(abc)\1", None).is_ok());
        // `(?R)` as literal class text is not a recursion group, and nor is
        // quoted or commented text.
        assert!(check_pattern(r"[(?R)]", None).is_ok());
        assert!(check_pattern(r"\Q(?R)\E(?#(?R))", None).is_ok());
        let lf = Some(NewlineConvention::Lf);
        assert!(check_pattern("# (?R)\na", lf).is_ok());
        // The offset is the caller's, before `extended` strips whitespace.
        assert!(matches!(
            check_pattern("a  (?R)", lf),
            Err(RegexError::Unsupported(_, 3))
        ));
        // A set used as a range endpoint is refused; a `-` first, last or
        // straight after a range is a literal.
        for invalid in [r"[\D-9]", r"[a-\d]", r"[[:alpha:]-z]", r"[\p{L}-z]"] {
            assert!(check_pattern(invalid, None).is_err(), "{invalid}");
        }
        for valid in [r"[\d-]", r"[-\w]", r"[a-z-\d]", r"[\Q\d\E-9]", r"[a\Q-\Ez]"] {
            assert!(check_pattern(valid, None).is_ok(), "{valid}");
        }
        // An empty quotation block is no range endpoint.
        assert!(check_pattern(r"[0-\Q\E\d]", None).is_err());
        // A byte pattern's offsets are its input bytes, not the Latin-1
        // decoded string's.
        let byte_pattern: String = [255, b'(', b'?', b'R', b')']
            .into_iter()
            .map(char::from)
            .collect();
        assert!(matches!(
            build_regex_with_flags(&byte_pattern, &CompileFlags::default()),
            Err(RegexError::Unsupported(_, 1))
        ));
    }

    #[test]
    fn pcre_character_class_set_operators_match_as_literals() {
        let flags = CompileFlags::default();
        for (pat, hit, miss) in [
            ("[a&&b]", "&", "c"),
            ("[a~~b]", "~", "c"),
            ("[a||b]", "|", "c"),
            (r"[\Q&&\E]", "&", "a"),
            (r"[\Q~~\E]", "~", "a"),
            ("[--b]", "a", "z"),
            ("[ --b]", ")", "z"),
        ] {
            let re = build_regex_with_flags(pat, &flags)
                .unwrap_or_else(|e| panic!("{pat}: {:?}", selected::error_message(&e)));
            assert!(re.is_match(hit).unwrap(), "{pat} should match {hit:?}");
            assert!(
                !re.is_match(miss).unwrap(),
                "{pat} should not match {miss:?}"
            );
        }
        // In PCRE2 `[a--b]` is range `'a'..='-'` (out-of-order range error), NOT set difference.
        assert!(build_regex_with_flags("[a--b]", &flags).is_err());
    }

    #[test]
    fn compiled_regex_variant_cache_stays_bounded() {
        let flags = CompileFlags::default();
        let eng = compile_engine("a+b", &flags).ok().expect("compile");
        let compiled = CompiledRegex::new(eng, "a+b".to_owned(), flags);
        for limit in 1u32..=30 {
            compiled
                .with_variant(false, false, false, false, Some(limit), None, |_| ())
                .unwrap();
        }
        let len = compiled.variants.lock().unwrap().len();
        assert!(
            len <= MAX_VARIANT_CACHE_ENTRIES,
            "variant cache grew to {len} > {MAX_VARIANT_CACHE_ENTRIES}"
        );
    }
}

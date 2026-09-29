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
//!   `\g{N}`, `\g{-N}` -> `fancy-regex`'s `\k<...>` / `\N`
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
//!   literally) works. Runs first in the pipeline; recognises `\Q`
//!   everywhere (PCRE quotes inside character classes too).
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
//! all verified against OTP 29.0.5 in `tests/oracles/re_oracle.toml`). The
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
//! - **`anchored` + `global` (bounded gap).** DREAM implements `anchored` by
//!   prepending `\A` (absolute string start). For a single match this is
//!   correct (anchor at the search start / `{offset, N}`). PCRE2's anchored,
//!   however, re-anchors at each `global` continuation position, so OTP's
//!   `re:run("aaa","a",[anchored,global])` yields three matches
//!   (`[[{0,1}],[{1,1}],[{2,1}]]`) whereas DREAM yields one (`[[{0,1}]]`). A
//!   faithful fix needs the anchored flag at match time, but the compiled-MP
//!   resource deliberately stores no flags (the `\A` is baked into the regex),
//!   so this stays a documented gap. `anchored` without `global` is correct.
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
//! | `caseless`            | `RegexBuilder::case_insensitive(true)`               |
//! | `multiline`           | `RegexBuilder::multi_line(true)`                     |
//! | `dotall`              | `RegexBuilder::dot_matches_new_line(true)`           |
//! | `extended`            | `RegexBuilder::ignore_whitespace(true)`              |
//! | `unicode`             | `RegexBuilder::unicode_mode(true)` (already default) |
//! | `ungreedy`            | inline `(?U)` flag prefix (no builder setter)        |
//! | `anchored`            | prepend `\A` to pattern (force start-of-string)      |
//! | `no_auto_capture`     | rewrite unnamed `(` to `(?:` non-capturing form      |
//! | `firstline`           | prepend `(?<![\s\S]*\n)` (start before first newline)|
//! | `{newline, lf}`       | default -- `\n` is the line terminator               |
//! | `{newline, anycrlf}`  | `RegexBuilder::crlf(true)` -- `\r\n`, `\r`, `\n`    |
//! | `{newline, crlf}`     | `RegexBuilder::crlf(true)` (approx; see module note) |
//! | `{newline, cr}`       | `notsup`: no CR-only mode in the engine              |
//! | `{newline, any}`      | `notsup`: no Unicode line-sep mode                    |
//! | `dupnames`            | honoured: own name table, first participating group |
//! | `dollar_endonly`      | suppress the default `$` before-final-newline rewrite|
//! | `bsr_anycrlf`         | rewrite `\R` -> `(?>\r\n|[\r\n])` (CR/LF/CRLF only)  |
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

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use fancy_regex::{Captures, Regex};

/// Opt-in libpcre2 backend for the C-only `re` tail (`c-pcre2` feature, default
/// OFF). See `re_pcre2.rs`. A submodule of `re` so it can reuse the private
/// option/capture/segment types without widening their visibility.
#[cfg(feature = "c-pcre2")]
#[path = "re_pcre2.rs"]
mod re_pcre2;

#[cfg(feature = "term-heap-kernel-migration")]
#[path = "re_selected.rs"]
mod selected;

/// The compiled engine backing an `re` MP.
///
/// The default -- and, without the `c-pcre2` feature, the only -- engine is the
/// pure-Rust `fancy-regex` backtracker. With `c-pcre2` on, the genuinely C-only
/// tail (see [`compile_engine`]) compiles to libpcre2 instead: the same engine
/// OTP's `re` is built on, so those patterns match OTP byte-for-byte. Everything
/// `fancy-regex` accepts (already oracle-verified identical to OTP) keeps the
/// fast pure-Rust path.
enum Engine {
    Fancy(Regex),
    #[cfg(feature = "c-pcre2")]
    Pcre2(re_pcre2::Pcre2Program),
}

impl Engine {
    /// The `mp()` `NumSubpatterns` field: capture-group count excluding group 0.
    fn nsub(&self) -> i64 {
        match self {
            Engine::Fancy(r) => r.captures_len().saturating_sub(1) as i64,
            #[cfg(feature = "c-pcre2")]
            Engine::Pcre2(p) => p.nsub(),
        }
    }
    #[cfg(feature = "term-heap-kernel-migration")]
    fn unicode(&self, fallback: bool) -> bool {
        match self {
            Self::Fancy(_) => fallback,
            #[cfg(feature = "c-pcre2")]
            Self::Pcre2(program) => program.unicode(),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn newline(&self, fallback: NewlineConvention) -> Option<NewlineConvention> {
        match self {
            Self::Fancy(_) => Some(fallback),
            #[cfg(feature = "c-pcre2")]
            Self::Pcre2(program) => program.newline(),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn crlf(&self, fallback: NewlineConvention) -> bool {
        matches!(
            self.newline(fallback),
            Some(NewlineConvention::CrLf | NewlineConvention::AnyCrLf | NewlineConvention::Any)
        )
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
fn compile_engine(pattern_str: &str, flags: &CompileFlags) -> Result<Engine, RegexError> {
    #[cfg(feature = "c-pcre2")]
    {
        if re_pcre2::flags_need_pcre2(flags) {
            return re_pcre2::compile(pattern_str, flags).map(Engine::Pcre2);
        }
        match build_regex_with_flags(pattern_str, flags) {
            Ok(re) => Ok(Engine::Fancy(re)),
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

/// One `(notbol, noteol)` variant program, or the record that this pattern's
/// rewrite does not compile -- so a refused variant is not retried per call.
type VariantProgram = Result<Arc<Engine>, ()>;

/// Compiled-regex program carried by the MAGIC reference at `element(5, MP)` of
/// `re:compile/2`'s `{re_pattern, ...}` output.
pub(crate) struct CompiledRegex {
    engine: Engine,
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
    source: String,
    flags: CompileFlags,
    /// Programs derived from `source` for a `(notbol, noteol)` pair, built once
    /// and reused. The `(false, false)` pair is `engine` itself and is never
    /// stored. `Err` records a variant that would not compile, so a pattern
    /// whose rewrite the backend rejects is not recompiled on every call.
    variants: Mutex<HashMap<(bool, bool), VariantProgram>>,
}

impl CompiledRegex {
    fn new(engine: Engine, source: String, flags: CompileFlags) -> Arc<Self> {
        Arc::new(Self {
            engine,
            source,
            flags,
            variants: Mutex::new(HashMap::new()),
        })
    }

    /// Run `f` against the program for this `(notbol, noteol)` pair, building
    /// and caching it on first use. Capacity rejection is a resource failure;
    /// a variant outside the backend's subset raises `badarg`.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn with_variant<R>(
        &self,
        notbol: bool,
        noteol: bool,
        f: impl FnOnce(&Engine) -> R,
    ) -> Result<R, selected::WorkerFailure> {
        if !notbol && !noteol {
            return Ok(f(&self.engine));
        }
        let cached = {
            let mut table = self.variants.lock().expect("re variant table poisoned");
            if !table.contains_key(&(notbol, noteol)) {
                table
                    .try_reserve(1)
                    .map_err(|_| selected::WorkerFailure::SystemLimit)?;
            }
            if let Some(cached) = table.get(&(notbol, noteol)) {
                cached.clone()
            } else {
                let mut flags = self.flags.clone();
                flags.notbol = notbol;
                flags.noteol = noteol;
                let compiled = match compile_engine(&self.source, &flags) {
                    Ok(engine) => Ok(Arc::new(engine)),
                    #[cfg(feature = "c-pcre2")]
                    Err(RegexError::Allocation) => {
                        return Err(selected::WorkerFailure::SystemLimit);
                    }
                    Err(_) => Err(()),
                };
                table.insert((notbol, noteol), compiled.clone());
                compiled
            }
        };
        cached
            .map(|engine| f(&engine))
            .map_err(|_| selected::WorkerFailure::Badarg)
    }
}

struct Subject {
    text: String,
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

impl Subject {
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
enum NewlineConvention {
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
    fn from_atom(s: &str) -> Option<Self> {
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
}

/// `\R` (`BSR`) convention -- what the `\R` any-newline escape matches.
///
/// PCRE2 controls this independently of the `{newline, Type}` convention, via
/// the `bsr_anycrlf` / `bsr_unicode` compile options (`erl_bif_re.c`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum BsrMode {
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
struct CompileFlags {
    // RegexBuilder setters
    case_insensitive: bool,
    multi_line: bool,
    dot_matches_new_line: bool,
    ignore_whitespace: bool,
    /// Accepted but a no-op: `fancy-regex` is Unicode-by-default and cannot
    /// disable Unicode mode. See the builder note in `the selected compiler`.
    unicode: bool,
    /// `ucp` -- make `\w` / `\d` / `\s` (and `\b`) Unicode-property-aware.
    /// PCRE2 keeps these classes ASCII-only by DEFAULT (even under `unicode`);
    /// only `ucp` widens them. `fancy-regex`/`regex` are the opposite (Unicode
    /// by default), so DREAM ASCII-fies the classes unless `ucp` is set. See
    /// [`translate_ascii_classes`].
    ucp: bool,
    swap_greed: bool,
    // Pattern rewrites (applied before handing the string to RegexBuilder)
    anchored: bool,        // prepend `\A`
    no_auto_capture: bool, // rewrite unnamed `(` to `(?:`
    firstline: bool,       // prepend `(?<![\s\S]*\n)` (start before first \n)
    /// `{newline, Type}` convention. Default is `Lf` (the OTP default).
    newline: NewlineConvention,
    /// `\R` (`BSR`) convention. Default is `Unicode` (the OTP default); set to
    /// `AnyCrLf` by the `bsr_anycrlf` option.
    bsr: BsrMode,
    /// `dupnames` -- allow duplicate named groups. Honoured on the default
    /// path: `fancy-regex` compiles both groups correctly but drops the name
    /// from all but the last, so capture resolution consults DREAM's own
    /// pattern-derived name table and returns the first group of that name
    /// which participated in the match, matching
    /// `pcre2_substring_get_byname`. Under `c-pcre2` the pattern routes to
    /// libpcre2 ([`compile_engine`]) and the engine answers directly.
    dupnames: bool,
    /// `dollar_endonly` -- restrict bare `$` to the absolute end of the subject
    /// (no match before a trailing newline). Ignored under `multiline`, exactly
    /// like PCRE2. DREAM's engine already anchors non-multiline `$` at the
    /// absolute end (`\z`), so this flag is honoured by SUPPRESSING the default
    /// `$` -> "end or before a final newline" rewrite (see
    /// [`translate_dollar_anchors`]).
    dollar_endonly: bool,
    /// `export` -- return an exportable `{re_exported_pattern, ...}` tuple
    /// instead of a plain `mp()` resource. Elixir's `Regex.__escape__/1`
    /// (`lib/elixir/lib/regex.ex`) calls `:re.compile(source, [:export | opts])`
    /// at AST-escape time on OTP 28.1+, then re-materialises the pattern via
    /// `:re.import/1` at run time. See [`selected::start`] for the export path.
    export: bool,
    /// `notbol` -- the subject's first character does not begin a line, so `^`
    /// must not match there. PCRE2 applies this at MATCH time
    /// (`PCRE2_NOTBOL`); DREAM's backend has no per-match flag, so it is a
    /// pattern rewrite ([`translate_bol_eol`]) and the compiled-pattern run
    /// path derives a variant program for it ([`CompiledRegex::with_variant`]).
    /// PCRE2 documents that it affects `^` only, never `\A`.
    notbol: bool,
    /// `noteol` -- the subject's end is not the end of a line, so `$` must not
    /// match there. Without `multiline` PCRE2 makes `$` never match at all;
    /// with it, `$` still matches before every newline (including a final
    /// one), just not at the very end. Affects `$` only, never `\Z` / `\z`.
    noteol: bool,
}

/// Parse `re:compile/2` options into [`CompileFlags`].
///
/// Regex metacharacters that must be backslash-escaped when emitting a
/// literal character inside a `\Q...\E` quotation block for the Rust
/// `regex` crate (which does not support `\Q...\E` natively).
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

/// Translate PCRE `\Q...\E` quotation blocks into the equivalent escaped
/// literal run for the `fancy-regex` / `regex` engine, which does not support
/// `\Q...\E` (it parse-errors on `\Q`).
///
/// Everything between `\Q` and `\E` is a literal string in PCRE2/OTP (probed
/// OTP 29.0.5: `re:run("a.b","a\\Q.\\Eb",...)` -> `{match,[{0,3}]}`;
/// `re:run("a.+b","\\Qa.+b\\E",...)` -> `{match,[{0,4}]}`). Each quoted char is
/// re-emitted with metacharacter escaping (`escape_regex_meta`). An
/// unterminated `\Q` (no closing `\E`) quotes to end-of-pattern, matching PCRE.
///
/// This must run FIRST in the rewrite pipeline so the later passes
/// (`translate_backrefs`, `translate_ascii_classes`, `translate_pcre_quirks`,
/// `rewrite_no_auto_capture`) never see the raw quoted text and misread a
/// quoted `[` / `\g{` / `(` as a real metaconstruct. PCRE recognises `\Q`
/// EVERYWHERE, including inside a character class (probed OTP 29.0.5:
/// `re:run("]","[\\Q]")` raises because the `\Q` quotes the `]`, leaving the
/// class unterminated), so the walk does not track class state -- every `\Q`
/// is a quote start. Each quoted char is emitted via `escape_regex_meta`,
/// which keeps `]`/`[`/`(` literal in both class and non-class contexts.
fn translate_quote_blocks(pat: &str) -> String {
    let mut out = String::with_capacity(pat.len());
    let mut chars = pat.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if chars.peek() == Some(&'Q') => {
                chars.next(); // consume 'Q'
                loop {
                    match chars.next() {
                        None => break, // unterminated \Q...\E -- quote to EOL
                        Some('\\') if chars.peek() == Some(&'E') => {
                            chars.next(); // consume 'E'
                            break;
                        }
                        Some(c) => escape_regex_meta(c, &mut out),
                    }
                }
            }
            '\\' => {
                // Any other escape: pass the backslash and its target verbatim.
                out.push(ch);
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

fn rewrite_no_auto_capture(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut chars = pattern.chars().peekable();
    // F2: track nesting depth instead of a bool so that POSIX classes
    // like `[[:alpha:]]` (which have a nested `[`) do not exit the outer
    // class on the inner `]`.
    let mut class_depth: usize = 0;

    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                // `\Q...\E` quotation blocks are expanded earlier by
                // `translate_quote_blocks`, so they never reach here. Any
                // escape is passed through with its target char verbatim.
                out.push(ch);
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            }
            '[' if class_depth == 0 => {
                class_depth = 1;
                out.push(ch);
                // Handle `[^` and `[]` (bracket as first char) so they don't
                // confuse the `]` detection.
                if chars.peek() == Some(&'^') {
                    out.push(chars.next().unwrap());
                }
                if chars.peek() == Some(&']') {
                    out.push(chars.next().unwrap());
                }
            }
            '[' if class_depth > 0 => {
                // F2: nested `[` inside a class (e.g. POSIX `[[:alpha:]]`) --
                // increment depth so the matching `]` does not exit the outer class.
                class_depth += 1;
                out.push(ch);
            }
            ']' if class_depth > 0 => {
                class_depth -= 1;
                out.push(ch);
            }
            '(' if class_depth == 0 => {
                // Peek at the next character to decide if this is already a
                // special group form `(?...`.
                if chars.peek() == Some(&'?') {
                    // Already a flag/non-capturing/named group -- pass through.
                    out.push(ch);
                } else {
                    // Bare capturing group: demote to non-capturing.
                    out.push('(');
                    out.push('?');
                    out.push(':');
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Translate PCRE character-class quirks the Rust `regex` crate rejects.
///
/// Rust's `regex` engine is RE2-shaped and follows a stricter character-class
/// grammar than PCRE2 in two specific places:
///
/// 1. `]` immediately after `[` (or `[^`) is **literal** in PCRE -- it does
///    not close the class. Rust `regex` rejects this; we escape it to `\]`.
/// 2. `[` inside a character class is **always literal** in PCRE -- there is
///    no nested-class syntax. Rust `regex` reads `[[` as the start of a
///    nested set ("character class set operations") and gets confused. We
///    escape every bare `[` inside a class to `\[`.
///
/// Without this translation, OTP's `prim_tty` ANSI_REGEXP (`[[\\]()#;?]*`,
/// `kernel/src/prim_tty.erl:146`) fails to compile. The two transformations
/// above are sufficient to handle every PCRE character-class quirk this
/// pattern exercises.
///
/// Other PCRE-only constructs (lookahead, lookbehind, backreferences) are
/// not handled here -- they still surface as compile errors. Patterns
/// already in the Rust `regex` syntax (e.g. with `\[` / `\]` already escaped)
/// pass through unchanged.
fn translate_pcre_quirks(pat: &str) -> String {
    let bytes = pat.as_bytes();
    let mut out = String::with_capacity(bytes.len() + 8);
    let mut i = 0;
    // Copy the full UTF-8 char starting at byte offset `i` (which is on a char
    // boundary) and return its byte width. Every PCRE metacharacter this
    // function inspects (`\`, `[`, `]`, `^`) is ASCII (< 0x80), so non-ASCII
    // bytes are always interior to a multi-byte char and must be copied whole.
    // A byte-at-a-time `b as char` would split a latin1-decoded high-byte
    // pattern (e.g. `<<200>>` -> U+00C8 -> bytes C3 88) into two garbage chars.
    let copy_char = |i: usize, out: &mut String| -> usize {
        let ch = pat[i..].chars().next().expect("i is on a char boundary");
        out.push(ch);
        ch.len_utf8()
    };
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            // Pass an escape sequence through verbatim: the backslash plus the
            // full next char (which may be multi-byte).
            out.push('\\');
            i += 1;
            i += copy_char(i, &mut out);
            continue;
        }
        if b != b'[' {
            i += copy_char(i, &mut out);
            continue;
        }
        // Entering a character class.
        out.push('[');
        i += 1;
        // Optional negation `^`.
        if i < bytes.len() && bytes[i] == b'^' {
            out.push('^');
            i += 1;
        }
        // `]` immediately after `[` / `[^` is literal in PCRE.
        if i < bytes.len() && bytes[i] == b']' {
            out.push_str("\\]");
            i += 1;
        }
        // Walk the class body until the real `]` closer.
        while i < bytes.len() {
            let c = bytes[i];
            if c == b'\\' && i + 1 < bytes.len() {
                out.push('\\');
                i += 1;
                i += copy_char(i, &mut out);
                continue;
            }
            if c == b']' {
                out.push(']');
                i += 1;
                break;
            }
            if c == b'[' {
                // A POSIX class `[:name:]` (e.g. `[[:alpha:]]`) is supported
                // natively by `fancy-regex` and must pass through verbatim --
                // escaping the inner `[` to `\[` would silently turn the POSIX
                // class into a literal `[` plus `:name:`, so `[[:alpha:]]+`
                // would `nomatch` where OTP matches (probed OTP 29.0.5:
                // `re:run("abc123","[[:alpha:]]+",...)` -> `{match,[{0,3}]}`).
                // Any other interior `[` (e.g. the `prim_tty` ANSI_REGEXP
                // `[[\]()#;?]*`) is literal in PCRE and `fancy-regex` rejects
                // it, so it still gets escaped to `\[`.
                if let Some(end) = posix_class_end(bytes, i) {
                    out.push_str(&pat[i..end]);
                    i = end;
                    continue;
                }
                // PCRE: a non-POSIX `[` is always literal inside a class.
                out.push_str("\\[");
                i += 1;
                continue;
            }
            i += copy_char(i, &mut out);
        }
    }
    out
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

/// Apply PCRE2 `extended` (`/x`) whitespace + comment stripping, faithful to
/// `PCRE2_EXTENDED`. DREAM does this itself instead of using the `regex`
/// crate's `ignore_whitespace` flag, which diverges from PCRE in two ways: it
/// drops an ESCAPED space (`a\ b` becomes `ab`) and it rejects literal
/// whitespace inside a character class.
///
/// PCRE `extended` rules (`pcre2pattern(3)`, "EXTENDED PATTERN SYNTAX"):
/// - Unescaped whitespace (space, tab, `\n`, `\r`, `\f`, vertical tab) OUTSIDE
///   a character class is removed.
/// - `#` outside a class introduces a comment to the next newline (removed).
/// - Whitespace and `#` INSIDE a character class `[...]` are literal (kept).
/// - `\ ` -> literal space, `\#` -> literal `#` (the backslash is consumed and
///   the character re-emitted via `escape_regex_meta` so the engine sees a
///   plain literal, not whitespace it might itself ignore).
/// - Other escapes (`\t`, `\d`, `\1`, ...) pass through verbatim.
///
/// Probed OTP 29.0.5: `re:run("a b","a\\ b",[extended])` -> `{match,[{0,3}]}`;
/// `re:run("a b","a[ ]b",[extended])` -> `{match,[{0,3}]}`;
/// `re:run("ab","a # c\nb",[extended])` -> `{match,[{0,2}]}`.
fn translate_extended(pat: &str) -> String {
    let mut out = String::with_capacity(pat.len());
    let mut chars = pat.chars().peekable();
    let mut in_class = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                // `\ ` / `\#`: PCRE makes these literal. Re-emit escaped so the
                // engine treats them as plain characters (a bare ` ` could be
                // re-stripped; a bare `#` is harmless but escaping is uniform).
                Some(c @ (' ' | '#')) if !in_class => escape_regex_meta(c, &mut out),
                // Any other escape: pass backslash + target verbatim.
                Some(c) => {
                    out.push('\\');
                    out.push(c);
                }
                None => out.push('\\'),
            },
            '[' if !in_class => {
                in_class = true;
                out.push('[');
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            // Inside a class everything (incl. whitespace and `#`) is literal.
            _ if in_class => out.push(ch),
            // `(?#...)` comment group: NOT line-based -- it runs to the next
            // unescaped `)`. Pass it through verbatim so the `#` inside is not
            // mistaken for a line comment and the whole group stays intact for
            // the engine (fancy-regex strips it). PCRE keeps `(?#...)` working
            // under `extended` (probed OTP 29.0.5: `re:run("ab","a(?# c )b",
            // [extended])` -> `{match,[{0,2}]}`).
            '(' if chars.peek() == Some(&'?') => {
                out.push('(');
                // Look past `(` to see if this is a `(?#...)` comment.
                let mut clone = chars.clone();
                clone.next(); // the '?'
                if clone.peek() == Some(&'#') {
                    // Consume `?#`, then copy verbatim up to and including `)`.
                    out.push(chars.next().unwrap()); // '?'
                    out.push(chars.next().unwrap()); // '#'
                    for c in chars.by_ref() {
                        out.push(c);
                        if c == ')' {
                            break;
                        }
                    }
                }
                // Otherwise it is a normal `(?...)` group; the `?` and the rest
                // are handled by subsequent loop iterations as usual.
            }
            // Outside a class: drop unescaped whitespace.
            ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' => {}
            // Outside a class: `#` starts a comment to end-of-line.
            '#' => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            _ => out.push(ch),
        }
    }
    out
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
/// | `\g{N}`       | numbered backref         | `\N`             |
/// | `\g{-N}`/`+N` | relative numbered backref| `\k<-N>`/`<+N>`  |
///
/// `fancy-regex` natively reads `\k<name>`, `\k'name'`, numbered `\1`, and
/// relative `\k<-1>`; but `\g{...}` and `\k{...}` (brace forms) parse as a
/// malformed subroutine call and silently fail to match. `\g<name>`/`\g'name'`
/// are subroutine calls in BOTH PCRE and fancy-regex, so they are left alone.
/// `(?P=name)` is a backref both engines accept, so it too passes through.
///
/// Only the brace-delimited `\g{...}` / `\k{...}` forms are rewritten; the
/// walk skips character classes (a backref is never inside `[...]`) and
/// honours `\\` escapes so a literal `\\g{` is untouched.
fn translate_backrefs(pat: &str) -> String {
    let bytes = pat.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        // Escapes: `\X`. A `\g{` / `\k{` brace backref is rewritten; any other
        // escape (incl. `\\`) is copied verbatim with its following char.
        if b == b'\\' && i + 1 < bytes.len() {
            let n = bytes[i + 1];
            if !in_class && (n == b'g' || n == b'k') && bytes.get(i + 2) == Some(&b'{') {
                // Parse `{...}`. `\g{...}` accepts a name OR a number; `\k{...}`
                // accepts a NAME only (PCRE rejects `\k{N}` -- OTP raises
                // badarg), so a numeric `\k{N}` body is left untranslated and
                // surfaces as a compile error, matching OTP.
                if let Some(close) = pat[i + 3..].find('}').map(|off| i + 3 + off) {
                    let body = &pat[i + 3..close];
                    let allow_numeric = n == b'g';
                    if let Some(rewritten) = rewrite_brace_backref(body, allow_numeric) {
                        out.push_str(&rewritten);
                        i = close + 1;
                        continue;
                    }
                }
            }
            // Verbatim escape pass-through.
            out.push('\\');
            let ch = pat[i + 1..].chars().next().expect("char boundary");
            out.push(ch);
            i += 1 + ch.len_utf8();
            continue;
        }
        match b {
            b'[' if !in_class => {
                in_class = true;
                out.push('[');
                i += 1;
            }
            b']' if in_class => {
                in_class = false;
                out.push(']');
                i += 1;
            }
            _ => {
                let ch = pat[i..].chars().next().expect("char boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// Rewrite the inside of a `\g{...}` / `\k{...}` backref to a `fancy-regex`
/// form. `name` -> `\k<name>`; `N` -> `\N`; `-N`/`+N` -> `\k<-N>`/`\k<+N>`.
/// `allow_numeric` is `false` for `\k{...}` (PCRE rejects a numeric `\k{N}`),
/// so a numeric body returns `None` and the source is left to fail compile.
/// Returns `None` for an unrecognised body (caller leaves the source as-is).
fn rewrite_brace_backref(body: &str, allow_numeric: bool) -> Option<String> {
    if body.is_empty() {
        return None;
    }
    let is_signed_num = || {
        let rest = body.strip_prefix(['-', '+']).unwrap_or(body);
        !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
    };
    if body.bytes().all(|b| b.is_ascii_digit()) {
        // Plain numbered backref `\g{N}` -> `\N`.
        allow_numeric.then(|| format!("\\{body}"))
    } else if is_signed_num() {
        // Relative `\g{-N}` / `\g{+N}` -> `\k<-N>` / `\k<+N>`.
        allow_numeric.then(|| format!("\\k<{body}>"))
    } else if body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        // Named backref `\g{name}` / `\k{name}` -> `\k<name>`.
        Some(format!("\\k<{body}>"))
    } else {
        None
    }
}

/// ASCII-fy `\w` / `\d` / `\s` (and their negations) when `ucp` is NOT set.
///
/// PCRE2/OTP keep `\w`, `\d`, `\s`, `\W`, `\D`, `\S` ASCII-only by DEFAULT --
/// `\w` is `[0-9A-Za-z_]`, `\d` is `[0-9]`, `\s` is `[ \t\n\r\f\v]` -- even
/// under the `unicode` option. Only `ucp` widens them to Unicode-property
/// classes. `fancy-regex`/`regex` default to the Unicode-aware versions, so to
/// match OTP without `ucp` we expand each escape to its explicit ASCII set
/// (probed OTP 29.0.5: `re:run("café","\\w+",[unicode])` ->
/// `{match,[<<"caf">>]}`, not `café`; `re:run("１２３","\\d+",[unicode])` ->
/// `nomatch`).
///
/// The walk honours `\\` escapes (so a literal `\\w` is untouched) and tracks
/// character-class nesting so a `\w` inside `[...]` becomes the bare set body
/// (`0-9A-Za-z_`) rather than a nested `[...]`.
///
/// Limitation: a NEGATED class inside a character class (`[\W]`, `[\D]`,
/// `[\S]`) cannot be expressed as a bare body, so it is left Unicode-aware
/// (the `regex`-crate default). This is a rare construct; OTP code in the wild
/// uses the standalone `\W`/`\D`/`\S` and the positive in-class forms, both of
/// which are handled. Leaving it engine-default keeps the pattern compiling
/// rather than silently mis-translating.
fn translate_ascii_classes(pat: &str) -> String {
    let bytes = pat.as_bytes();
    let mut out = String::with_capacity(bytes.len() + 8);
    let mut i = 0;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let n = bytes[i + 1];
            let positive = matches!(n, b'w' | b'd' | b's');
            let negative = matches!(n, b'W' | b'D' | b'S');
            if (positive || negative) && !(in_class && negative) {
                out.push_str(&ascii_class_for(n, in_class));
                i += 2;
                continue;
            }
            // Verbatim escape (incl. negated class inside `[...]`).
            out.push('\\');
            let ch = pat[i + 1..].chars().next().expect("char boundary");
            out.push(ch);
            i += 1 + ch.len_utf8();
            continue;
        }
        match b {
            b'[' if !in_class => {
                in_class = true;
                out.push('[');
                i += 1;
            }
            b']' if in_class => {
                in_class = false;
                out.push(']');
                i += 1;
            }
            _ => {
                let ch = pat[i..].chars().next().expect("char boundary");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

/// The ASCII expansion of a `\w`/`\d`/`\s` (or negation) escape. `in_class`
/// selects the bare set body (for use inside `[...]`) vs the standalone
/// bracketed form. A negated class with `in_class` is never requested (the
/// caller leaves it engine-default).
fn ascii_class_for(esc: u8, in_class: bool) -> String {
    let (body, negated) = match esc {
        b'w' => ("0-9A-Za-z_", false),
        b'W' => ("0-9A-Za-z_", true),
        b'd' => ("0-9", false),
        b'D' => ("0-9", true),
        // OTP/PCRE `\s` = HT, LF, VT, FF, CR, space.
        b's' => (r" \t\n\x0b\x0c\r", false),
        b'S' => (r" \t\n\x0b\x0c\r", true),
        _ => unreachable!("ascii_class_for called with non-class escape"),
    };
    if in_class {
        debug_assert!(!negated, "negated class inside [...] not representable");
        body.to_string()
    } else if negated {
        format!("[^{body}]")
    } else {
        format!("[{body}]")
    }
}

/// A regex-compile failure: either a real `fancy-regex` error, or an
/// HONEST rejection of a PCRE2 feature `fancy-regex` does not faithfully
/// support and would otherwise SILENTLY MISMATCH (the worst case -- a wrong
/// regex answer). The selected result continuation renders both as OTP's
/// `{MessageCharlist, Position}` shape.
enum RegexError {
    #[cfg(feature = "c-pcre2")]
    Allocation,
    Fancy(fancy_regex::Error),
    /// An unsupported PCRE2 construct: `(message, byte_offset_in_pattern)`.
    Unsupported(&'static str, usize),
    /// A genuine libpcre2 compile error `(message, byte_offset_in_pattern)`
    /// from the `c-pcre2` backend. Rendered as `{error, {Charlist, Position}}`
    /// like a fancy compile error; on the run path it raises `badarg`, as do
    /// typed unsupported-pattern rejections.
    #[cfg(feature = "c-pcre2")]
    Pcre2(String, usize),
}

impl From<fancy_regex::Error> for RegexError {
    fn from(e: fancy_regex::Error) -> Self {
        RegexError::Fancy(e)
    }
}

/// Reject PCRE2 constructs `fancy-regex` parses but matches WRONG, so that
/// DREAM raises an honest compile error instead of silently returning a wrong
/// match (a correctness/security bug). Returns the byte offset of the offending
/// construct.
///
/// Whole-pattern recursion `(?R)` (and the equivalent `(?0)`) is the prime
/// case: `fancy-regex` accepts `(?R)` as a token but does NOT recurse, so a
/// balanced-paren pattern like `\((?:[^()]|(?R))*\)` matches the wrong span
/// (probed OTP 29.0.5: `re:run("(a(b)c)", "\\((?:[^()]|(?R))*\\)")` ->
/// `{match,[{0,7}]}`; fancy-regex yields `{2,3}` -- a silent wrong answer).
/// `(?0)` already fails to compile in fancy-regex, but is rejected here too so
/// the honest-error boundary is explicit rather than incidental.
///
/// Subroutine calls (`(?1)`, `(?+1)`, `(?&name)`, `(?P>name)`) already fail to
/// compile in fancy-regex (an honest `{error, _}`), so they need no extra
/// guard -- they are a documented bounded gap, not a silent-mismatch risk.
///
/// The walk honours `\\` escapes and skips character classes (a `(?R)` inside
/// `[...]` is literal text, not a group).
fn reject_unsupported_pcre(pat: &str) -> Result<(), RegexError> {
    let bytes = pat.as_bytes();
    let mut i = 0;
    let mut in_class = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if i + 1 < bytes.len() => i += 2,
            b'[' if !in_class => {
                in_class = true;
                i += 1;
            }
            b']' if in_class => {
                in_class = false;
                i += 1;
            }
            b'(' if !in_class && bytes.get(i + 1) == Some(&b'?') => {
                // `(?R)` or `(?0)` -- whole-pattern recursion.
                let tag = bytes.get(i + 2).copied();
                if (tag == Some(b'R') || tag == Some(b'0')) && bytes.get(i + 3) == Some(&b')') {
                    return Err(RegexError::Unsupported(
                        "recursion (?R) is not supported by the DREAM regex engine",
                        i,
                    ));
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    Ok(())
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
fn translate_bsr_anycrlf(pat: &str) -> String {
    let bytes = pat.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    let mut in_class = false;
    let copy_char = |i: usize, out: &mut String| -> usize {
        let ch = pat[i..].chars().next().expect("char boundary");
        out.push(ch);
        ch.len_utf8()
    };
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'R' && !in_class {
                out.push_str("(?>\\r\\n|[\\r\\n])");
                i += 2;
                continue;
            }
            out.push('\\');
            i += 1;
            i += copy_char(i, &mut out);
            continue;
        }
        if b == b'[' && !in_class {
            in_class = true;
        } else if b == b']' && in_class {
            in_class = false;
        }
        i += copy_char(i, &mut out);
    }
    out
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
    let bytes = pat.as_bytes();
    let mut i = 0;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'[' && !in_class {
            in_class = true;
        } else if b == b']' && in_class {
            in_class = false;
        } else if b == b'(' && !in_class && bytes.get(i + 1) == Some(&b'?') {
            let mut j = i + 2;
            while let Some(&c) = bytes.get(j) {
                match c {
                    b'm' => return true,
                    b'i' | b's' | b'x' | b'U' | b'-' => j += 1,
                    _ => break,
                }
            }
        }
        i += 1;
    }
    false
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
fn translate_dollar_anchors(pat: &str, rewrite_dollar: bool, rewrite_bigz: bool) -> String {
    const END: &str = "(?=\\n?\\z)";
    let bytes = pat.as_bytes();
    let mut out = String::with_capacity(bytes.len() + 8);
    let mut i = 0;
    let mut in_class = false;
    let copy_char = |i: usize, out: &mut String| -> usize {
        let ch = pat[i..].chars().next().expect("char boundary");
        out.push(ch);
        ch.len_utf8()
    };
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'Z' && rewrite_bigz && !in_class {
                out.push_str(END);
                i += 2;
                continue;
            }
            out.push('\\');
            i += 1;
            i += copy_char(i, &mut out);
            continue;
        }
        if b == b'[' && !in_class {
            in_class = true;
        } else if b == b']' && in_class {
            in_class = false;
        } else if b == b'$' && rewrite_dollar && !in_class {
            out.push_str(END);
            i += 1;
            continue;
        }
        i += copy_char(i, &mut out);
    }
    out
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
fn translate_bol_eol(pat: &str, notbol: bool, noteol: bool, multiline: bool) -> String {
    const BOL: &str = r"(?:^(?<=[\s\S]))";
    const EOL_MULTILINE: &str = r"(?:$(?=[\s\S]))";
    const NEVER: &str = r"[^\s\S]";
    let bytes = pat.as_bytes();
    let mut out = String::with_capacity(bytes.len() + 16);
    let mut i = 0;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            out.push('\\');
            i += 1;
            let ch = pat[i..].chars().next().expect("char boundary");
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'[' && !in_class {
            in_class = true;
        } else if b == b']' && in_class {
            in_class = false;
        } else if !in_class && b == b'^' && notbol {
            // A leading `^` inside a character class is negation rather than
            // an anchor; `in_class` already excludes that case.
            out.push_str(BOL);
            i += 1;
            continue;
        } else if !in_class && b == b'$' && noteol {
            out.push_str(if multiline { EOL_MULTILINE } else { NEVER });
            i += 1;
            continue;
        }
        let ch = pat[i..].chars().next().expect("char boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Whether two capturing groups in `pattern` carry the SAME name -- the
/// condition PCRE2 rejects unless `dupnames` is set.
fn has_duplicate_group_name(pattern: &str) -> bool {
    let mut seen: Vec<String> = Vec::new();
    for name in pattern_group_names(pattern).into_iter().flatten() {
        if seen.contains(&name) {
            return true;
        }
        seen.push(name);
    }
    false
}

fn build_regex_with_flags(pattern_str: &str, flags: &CompileFlags) -> Result<Regex, RegexError> {
    // `\Q...\E` quotation blocks are expanded first so later passes never
    // misread the quoted literal text as metaconstructs. OTP/PCRE support
    // `\Q...\E`; fancy-regex parse-errors on `\Q`.
    let pattern_str = &translate_quote_blocks(pattern_str);
    // `extended` (PCRE2 `PCRE2_EXTENDED`): strip unescaped whitespace and
    // `#`-to-EOL comments OUTSIDE character classes, and turn `\ ` into a
    // literal space. DREAM does this itself rather than via the engine's
    // `ignore_whitespace` flag: the `regex`-crate flag drops even an ESCAPED
    // space (`a\ b` -> `ab`, a silent mismatch) and rejects whitespace inside a
    // class (`a[ ]b` -> compile error), neither of which is PCRE behaviour
    // (probed OTP 29.0.5: `re:run("a b","a\\ b",[extended])` -> `{match,...}`;
    // `re:run("a b","a[ ]b",[extended])` -> `{match,...}`). Runs after `\Q...\E`
    // expansion so quoted whitespace stays literal.
    let extended_owned;
    let pattern_str: &str = if flags.ignore_whitespace {
        extended_owned = translate_extended(pattern_str);
        &extended_owned
    } else {
        pattern_str
    };
    // Honest-error guard: reject PCRE2 constructs fancy-regex would silently
    // mismatch (whole-pattern recursion `(?R)`). Run AFTER quote expansion so a
    // quoted literal `\Q(?R)\E` (which OTP matches as the text `(?R)`) is not
    // falsely rejected -- it is now escaped literals, not a real group.
    reject_unsupported_pcre(pattern_str)?;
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
    // Pattern rewrites are applied in order: no_auto_capture first (on the
    // original source), then anchoring prefixes, then ungreedy, then
    // PCRE-quirks translation last -- matching `the selected compiler`'s ordering so
    // inline and pre-compiled patterns are byte-for-byte equivalent.
    let mut pat = if flags.no_auto_capture {
        rewrite_no_auto_capture(pattern_str)
    } else {
        pattern_str.to_string()
    };
    // Match-time `notbol` / `noteol` (PCRE2 applies these per match; DREAM
    // expresses them in the pattern). Before the anchoring prefixes so the
    // `\A` / firstline lookbehind they add is never rewritten.
    if flags.notbol || flags.noteol {
        pat = translate_bol_eol(
            &pat,
            flags.notbol,
            flags.noteol,
            flags.multi_line || has_inline_multiline_toggle(&pat),
        );
    }
    if flags.anchored {
        pat = format!("\\A{pat}");
    } else if flags.firstline {
        // PCRE2 `firstline` (OTP re.erl:197): "an unanchored pattern is
        // required to match before or at the first newline in the subject
        // string, though the matched text may continue over the newline."
        // i.e. the match START must precede the first `\n`; the span may run
        // past it. Probed OTP 29.0.5:
        //   re:run("xyabcz\nq","abc",[firstline]) -> {match,[{2,3}]} (starts in
        //     the first line, mid-line is fine),
        //   re:run("xyz\nabc","abc",[firstline]) -> nomatch (start is on line 2),
        //   re:run("xy\nz","y.z",[firstline,dotall]) -> {match,[{1,3}]} (spans
        //     the newline but starts in the first line).
        // A start-anchored `\A` is WRONG (it forbids a mid-first-line start);
        // a `(?m)\A` is also wrong (it lets the match start on any line). The
        // faithful translation is a zero-width negative lookbehind asserting no
        // newline precedes the match start. fancy-regex's backtracking VM
        // supports variable-length lookbehind, and being zero-width it leaves
        // capture-group numbering untouched.
        pat = format!(r"(?<![\s\S]*\n){pat}");
    }
    if flags.swap_greed {
        pat = format!("(?U){pat}");
    }
    // PCRE backref spellings fancy-regex does not read as backrefs
    // (`\g{name}`, `\k{name}`, `\g{N}`, `\g{-N}`) -> `\k<...>` / `\N`.
    pat = translate_backrefs(&pat);
    // `\w`/`\d`/`\s` are ASCII-only in OTP unless `ucp`; the regex crate
    // defaults to Unicode-aware, so ASCII-fy them when `ucp` is absent.
    if !flags.ucp {
        pat = translate_ascii_classes(&pat);
    }
    let mut pat = translate_pcre_quirks(&pat);
    // `\R` (any-newline): `fancy-regex`'s native `\R` is PCRE2's default
    // `bsr_unicode` set exactly, so only `bsr_anycrlf` needs a rewrite.
    if flags.bsr == BsrMode::AnyCrLf {
        pat = translate_bsr_anycrlf(&pat);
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
        pat = translate_dollar_anchors(&pat, rewrite_dollar, newline_is_lf);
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
    let mut builder = fancy_regex::RegexBuilder::new(&pat);
    builder.case_insensitive(flags.case_insensitive);
    builder.multi_line(flags.multi_line);
    builder.dot_matches_new_line(flags.dot_matches_new_line);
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
fn resolve_capture_spec(spec: &CaptureSpec, regex: &Regex) -> CaptureSpec {
    match spec {
        CaptureSpec::AllNames => {
            let names = sorted_group_names(regex);
            if names.is_empty() {
                CaptureSpec::None
            } else {
                CaptureSpec::Named(names.into_iter().map(CaptureKey::Name).collect())
            }
        }
        other => other.clone(),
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

/// Find the first match, honouring `notempty`. Without `notempty` this is
/// `regex.captures(text)`. With `notempty` an empty whole-match at the found
/// position is rejected and the scan resumes one char later, until a
/// non-empty match is found or the subject is exhausted -- mirroring PCRE2's
/// `PCRE2_NOTEMPTY` retry (probed OTP 29.0.5:
/// `re:run("baa","a*",[notempty])` -> `{match,[{1,2}]}`).
///
/// An engine error (e.g. backtrack-limit) degrades to `None` (`nomatch`),
/// consistent with the rest of the run path.
///
/// `anchored` (`PCRE2_ANCHORED` at match time) requires the match to BEGIN at
/// the search position. The leftmost match is the only candidate that can
/// satisfy it -- if the leftmost match starts later, no match begins at the
/// search position at all -- so testing its start is exact rather than an
/// approximation. `text` already starts at the run's `{offset, N}`, so position
/// zero is that search position.
fn find_match<'t>(
    regex: &Regex,
    text: &'t str,
    notempty: bool,
    anchored: bool,
) -> Option<Captures<'t>> {
    if anchored {
        let caps = regex.captures(text).ok().flatten()?;
        let m = caps.get(0)?;
        if m.start() != 0 || (notempty && m.start() == m.end()) {
            return None;
        }
        return Some(caps);
    }
    if !notempty {
        return regex.captures(text).ok().flatten();
    }
    let mut pos = 0usize;
    loop {
        match regex.captures_from_pos(text, pos).ok().flatten() {
            None => return None,
            Some(caps) => {
                let m = caps.get(0)?;
                if m.start() != m.end() {
                    return Some(caps);
                }
                // Empty match at `m.start()`: advance one char past it and
                // retry. `m.start()` is on a char boundary (fancy-regex
                // offsets are), so step to the next boundary; stop at EOS.
                let next = text[m.start()..]
                    .chars()
                    .next()
                    .map(|c| m.start() + c.len_utf8());
                match next {
                    Some(n) if n <= text.len() => pos = n,
                    _ => return None,
                }
            }
        }
    }
}

#[derive(Debug, Default, Clone)]
struct RunOptions {
    capture_spec: CaptureSpec,
    capture_type: CaptureType,
    global: bool,
    /// `{offset, N}` -- start the search N bytes into the (flattened) subject.
    /// Reported match offsets stay ABSOLUTE byte offsets into the original
    /// subject (OTP `erl_bif_re.c` `startoffset`; the `re.erl` `grun2` global
    /// loop drives continuations by passing `[{offset,X}|Opts]` to
    /// `internal_run/4`). Both the single-match and `global` paths honour it.
    offset: usize,
    /// `notempty` -- a match whose whole-match (group 0) span is EMPTY is
    /// rejected; the engine keeps scanning forward for the first NON-empty
    /// match (OTP `erl_bif_re.c` maps it to `PCRE2_NOTEMPTY`). Probed against
    /// OTP 29.0.5: `re:run("baa","a*",[notempty])` -> `{match,[{1,2}]}` (skips
    /// the empty match at offset 0), `re:run("abc","x*",[notempty])` ->
    /// `nomatch` (no non-empty match exists).
    notempty: bool,
    /// `anchored` -- the match must begin exactly where the search starts.
    ///
    /// OTP sets both the compile-time and the match-time PCRE2 bit
    /// (`erl_bif_re.c` `parse_options`, `am_anchored`), and on a PRECOMPILED
    /// pattern only the match-time bit can apply -- which is why `anchored` is
    /// the one anchoring option that is not a "unique compile option" and does
    /// not make `re:run/3` refuse a compiled pattern. Applied here as a
    /// start-position test rather than as an `\A` prefix, so it holds for each
    /// iteration of a `global` run exactly as `re.erl`'s `grun` loop does.
    anchored: bool,
    /// `notbol` / `noteol` -- match-time line-anchor suppression. Threaded to
    /// [`CompiledRegex::with_variant`] on the compiled-pattern path and folded
    /// into the compile flags on the inline-pattern path.
    notbol: bool,
    noteol: bool,
    /// A `{newline, Type}` or `bsr_*` option in the run list.
    ///
    /// PCRE2 supports both only at compile time, so OTP compares them against
    /// the compiled pattern's settings and raises `badarg` when they differ,
    /// accepting an unchanged one (`erl_bif_re.c`, the `opts.newline |
    /// opts.bsr` block of the precompiled branch).
    newline: Option<NewlineConvention>,
    bsr: Option<BsrMode>,
    /// A run option that PCRE2 can only honour at COMPILE time was present.
    ///
    /// OTP's `PARSE_FLAG_UNIQUE_COMPILE_OPT`. On a precompiled pattern the
    /// option cannot be applied, and OTP refuses with `badarg` rather than
    /// ignoring it (`erl_bif_re.c`, first test of the precompiled branch).
    compile_only_opt: bool,
    /// `report_errors` -- answer with an `{error, _}` TERM where the run would
    /// otherwise raise or degrade to `nomatch`. OTP returns
    /// `{error, {compile, {Message, Position}}}` for a pattern that does not
    /// compile, instead of the `badarg` the same call raises without the
    /// option (`erl_bif_re.c`, `PARSE_FLAG_REPORT_ERRORS` in the inline-pattern
    /// branch).
    report_errors: bool,
}

#[derive(Debug, Default, Clone)]
enum CaptureSpec {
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
enum CaptureKey {
    Name(String),
    Index(usize),
}

#[derive(Debug, Default, Clone, Copy)]
enum CaptureType {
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
/// form -- including the `(?<=` / `(?<!` lookbehinds, which share a prefix with
/// the named form -- does not capture. Escapes and character classes are
/// skipped the same way [`rewrite_no_auto_capture`] skips them, including the
/// nested `[` of a POSIX class.
fn pattern_group_names(pattern: &str) -> Vec<Option<String>> {
    let mut names: Vec<Option<String>> = vec![None];
    let mut chars = pattern.chars().peekable();
    let mut class_depth: usize = 0;

    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let _ = chars.next();
            }
            '[' if class_depth == 0 => {
                class_depth = 1;
                if chars.peek() == Some(&'^') {
                    let _ = chars.next();
                }
                if chars.peek() == Some(&']') {
                    let _ = chars.next();
                }
            }
            '[' if class_depth > 0 => class_depth += 1,
            ']' if class_depth > 0 => class_depth -= 1,
            '(' if class_depth == 0 => {
                if chars.peek() != Some(&'?') {
                    names.push(None);
                    continue;
                }
                let _ = chars.next(); // consume '?'
                let opener = match chars.peek() {
                    // `(?P<name>` -- consume the `P` and fall through to `<`.
                    Some('P') => {
                        let _ = chars.next();
                        chars.peek().copied()
                    }
                    other => other.copied(),
                };
                let terminator = match opener {
                    // `(?<=` and `(?<!` are lookbehind, not a named group.
                    Some('<') => {
                        let _ = chars.next();
                        match chars.peek() {
                            Some('=' | '!') => continue,
                            _ => '>',
                        }
                    }
                    Some('\'') => {
                        let _ = chars.next();
                        '\''
                    }
                    // `(?:`, `(?=`, `(?!`, `(?#`, inline flags: non-capturing.
                    _ => continue,
                };
                let mut name = String::new();
                for next in chars.by_ref() {
                    if next == terminator {
                        break;
                    }
                    name.push(next);
                }
                names.push(Some(name));
            }
            _ => {}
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

/// Return a binary naming the selected regex backend. Pinned OTP delegates
/// `re:version/0` to a PCRE2 NIF and reports its own PCRE2 release. DREAM's
/// default regex backend is fancy-regex, so this preserves the existing
/// backend-identifying result. The corpus records the OTP string divergence
/// until the selected backend can provide PCRE2 parity.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "re", name = "version", arity = 0, cost = 1)]
pub fn bif_re_version_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    const VERSION_STRING: &[u8] = b"fancy-regex-0.18.0 (PCRE-subset/Rust)";
    let mut bytes = Vec::new();
    if bytes.try_reserve_exact(VERSION_STRING.len()).is_err() {
        return call
            .raise(ExceptionSpec::SystemLimit)
            .expect("one regex version call installs one exception terminal");
    }
    bytes.extend_from_slice(VERSION_STRING);
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(rejection) => call
            .raise(crate::arith::selected_install_exception(rejection))
            .expect("one regex version call installs one exception terminal"),
    }
}

// ---------------------------------------------------------------------------
// re:inspect/2 -- introspect compiled regex; needed by Elixir.Regex.
// ---------------------------------------------------------------------------

/// Compile a pattern into a VM-local magic reference, or return a compile error.
///
/// The compiled program remains usable while any term or running operation
/// retains its payload. A same-VM ETF round trip recovers a live program;
/// foreign or expired serialized references raise `badarg` when used.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "re", name = "compile", arity = 1, cost = 10)]
pub fn bif_re_compile_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected::start(selected::Operation::Compile, call, args)
}

/// Compile a pattern under the supplied options. The `export` option returns
/// source and option metadata that `re:import/1` recompiles on this backend.
/// Invalid options raise `badarg`; invalid patterns return `{error, Reason}`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "re", name = "compile", arity = 2, cost = 10)]
pub fn bif_re_compile_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected::start(selected::Operation::Compile, call, args)
}

/// Import exported source into a new compiled program in the current VM.
/// Invalid exports or patterns raise `badarg`. This backend recompiles source
/// and options instead of decoding another engine's native program image.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "re", name = "import", arity = 1, cost = 10)]
pub fn bif_re_import_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected::start(selected::Operation::Import, call, args)
}

/// Match a subject against source or a live compiled pattern. Offsets refer to
/// original subject bytes. Compiled Unicode metadata controls charlist input;
/// byte-mode patterns interpret every subject byte independently.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "re", name = "run", arity = 2, cost = 10)]
pub fn bif_re_run_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected::start(selected::Operation::Run, call, args)
}

/// Match with capture, offset and global options. `re:replace` and `re:split`
/// execute the loaded OTP wrappers and consume this same matching boundary.
/// Input and result construction yield in bounded slices; engine work runs in
/// the runtime's blocking worker pool. A runtime is required for engine work.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "re", name = "run", arity = 3, cost = 10)]
pub fn bif_re_run_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected::start(selected::Operation::Run, call, args)
}

/// Match one step of OTP's existing global matching wrapper. `FirstCall`
/// must be a boolean describing the wrapper's subject validation state.
/// Invalid booleans or options raise `badarg`; matching uses the same live
/// compiled program as `re:run/3`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "re", name = "internal_run", arity = 4, cost = 10)]
pub fn bif_re_internal_run_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected::start(selected::Operation::InternalRun, call, args)
}

/// Return `{namelist, Names}` for a live compiled pattern. Names are binaries
/// sorted by name; other keys, ordinary references and foreign capabilities
/// raise `badarg`.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "re", name = "inspect", arity = 2, cost = 1)]
pub fn bif_re_inspect_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected::start(selected::Operation::Inspect, call, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected_registry_program() -> Arc<CompiledRegex> {
        let flags = CompileFlags::default();
        let source = "(?<letter>a)".to_owned();
        let engine = compile_engine(&source, &flags).expect("fixture pattern compiles");
        CompiledRegex::new(engine, source, flags)
    }

    fn selected_registry_reference(domain: &dreamvm_term::VmIdentityDomain) -> dreamvm_term::Ref {
        domain
            .mint_magic_ref(dreamvm_term::magic_ref_counter_words(
                dreamvm_term::next_ref_counter(),
            ))
            .expect("fixture magic words are valid")
    }

    #[test]
    fn selected_regex_recovery_retains_only_live_payloads() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let registry = crate::regex_registry::RegexRegistry::with_identity(&domain);
        let reference = selected_registry_reference(&domain);
        let program = selected_registry_program();
        let observed = Arc::downgrade(&program);
        let payload = registry
            .prepare_selected(reference.clone(), program)
            .expect("fixture registry has capacity");
        let recovered = domain
            .recover_magic_reference(&reference)
            .expect("live payload recovers");
        drop(payload);
        assert!(observed.upgrade().is_some());
        assert!(domain.recover_magic_reference(&reference).is_some());
        drop(recovered);
        assert!(observed.upgrade().is_none());
        assert!(domain.recover_magic_reference(&reference).is_none());
    }

    #[test]
    fn selected_regex_payload_requires_its_own_vm_registry() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let other_domain = dreamvm_term::VmIdentityDomain::new();
        let registry = crate::regex_registry::RegexRegistry::with_identity(&domain);
        let other = crate::regex_registry::RegexRegistry::with_identity(&other_domain);
        let reference = selected_registry_reference(&domain);
        let payload = registry
            .prepare_selected(reference.clone(), selected_registry_program())
            .expect("fixture registry has capacity");
        let handle = payload
            .downcast_ref::<crate::regex_registry::SelectedRegexHandle>()
            .expect("producer installs the exact typed handle");
        assert_eq!(handle.reference(), &reference);
        assert!(handle.program_in(&registry).is_some());
        assert!(handle.program_in(&other).is_none());
        assert!(other_domain.recover_magic_reference(&reference).is_none());
    }

    #[test]
    fn rejected_selected_regex_build_retires_unpublished_payload() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let registry = crate::regex_registry::RegexRegistry::with_identity(&domain);
        let reference = selected_registry_reference(&domain);
        let program = selected_registry_program();
        let observed = Arc::downgrade(&program);
        let payload = registry
            .prepare_selected(reference.clone(), program)
            .expect("fixture registry has capacity");
        let rejected = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
            builder.magic_reference(reference.clone(), payload)?;
            Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)
        });
        assert!(rejected.is_err());
        assert!(observed.upgrade().is_none());
        assert!(domain.recover_magic_reference(&reference).is_none());
    }

    // -----------------------------------------------------------------------
    // F1 -- \Q...\E quotation block handling (translate_quote_blocks)
    // OTP: PCRE2 pcre2pattern(3) "Quoted substrings" section. The `\Q...\E`
    // expansion is an always-on pipeline pass (it must apply with or without
    // the `no_auto_capture` option), so it lives in `translate_quote_blocks`
    // and runs FIRST -- ahead of `rewrite_no_auto_capture` and the other
    // translations -- so a quoted metachar is never misread as a metaconstruct.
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
    // brace forms are translated. Ground truth (OTP 29.0.5):
    //   re:run("hello hello","(?<w>\\w+) \\g{w}",[{capture,first,list}])
    //     -> {match,["hello hello"]}
    // and identically for \k{w}, \k<w>, \k'w', (?P=w).

    #[test]
    fn backref_g_brace_name_matches_otp() {
        assert_eq!(
            run_list_captures("hello hello", r"(?<w>\w+) \g{w}", vec![cap_list_first()]),
            Some(vec!["hello hello".to_string()])
        );
    }

    #[test]
    fn backref_k_brace_name_matches_otp() {
        assert_eq!(
            run_list_captures("hello hello", r"(?<w>\w+) \k{w}", vec![cap_list_first()]),
            Some(vec!["hello hello".to_string()])
        );
    }

    #[test]
    fn backref_k_angle_and_quote_name_match_otp() {
        assert_eq!(
            run_list_captures("hello hello", r"(?<w>\w+) \k<w>", vec![cap_list_first()]),
            Some(vec!["hello hello".to_string()])
        );
        assert_eq!(
            run_list_captures("hello hello", r"(?<w>\w+) \k'w'", vec![cap_list_first()]),
            Some(vec!["hello hello".to_string()])
        );
    }

    #[test]
    fn backref_python_named_matches_otp() {
        // (?P=name) -- Python-style named backref; OTP accepts it.
        assert_eq!(
            run_list_captures("hello hello", r"(?<w>\w+) (?P=w)", vec![cap_list_first()]),
            Some(vec!["hello hello".to_string()])
        );
    }

    #[test]
    fn backref_g_brace_number_matches_otp() {
        // re:run("abcabc","(abc)\\g{1}",...) -> {match,["abcabc"]}
        assert_eq!(
            run_list_captures("abcabc", r"(abc)\g{1}", vec![cap_list_first()]),
            Some(vec!["abcabc".to_string()])
        );
    }

    #[test]
    fn backref_g_brace_relative_matches_otp() {
        // re:run("abcabc","(abc)\\g{-1}",...) -> {match,["abcabc"]}
        assert_eq!(
            run_list_captures("abcabc", r"(abc)\g{-1}", vec![cap_list_first()]),
            Some(vec!["abcabc".to_string()])
        );
    }

    #[test]
    fn rewrite_brace_backref_unit() {
        // \g{...} accepts name + number; \k{...} accepts name only.
        assert_eq!(rewrite_brace_backref("w", true).as_deref(), Some(r"\k<w>"));
        assert_eq!(rewrite_brace_backref("12", true).as_deref(), Some(r"\12"));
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
    fn without_notempty_empty_match_is_kept() {
        // Guard the negative direction: no `notempty` -> the empty match at 0
        // is returned (OTP: re:run("abc","x*",[]) -> {match,[{0,0}]}).
        assert_eq!(run_index_first("abc", "x*", vec![]), Some((0, 0)));
    }

    #[test]
    fn translate_ascii_classes_unit() {
        assert_eq!(translate_ascii_classes(r"\w"), r"[0-9A-Za-z_]");
        assert_eq!(translate_ascii_classes(r"\d"), r"[0-9]");
        assert_eq!(translate_ascii_classes(r"\W"), r"[^0-9A-Za-z_]");
        // Inside a class: bare body, no nested brackets.
        assert_eq!(translate_ascii_classes(r"[\w]"), r"[0-9A-Za-z_]");
        assert_eq!(translate_ascii_classes(r"[\dx]"), r"[0-9x]");
        // Escaped \\w (literal backslash + w) is untouched.
        assert_eq!(translate_ascii_classes(r"\\w"), r"\\w");
        // Negated class INSIDE a class is left engine-default (rare; can't be
        // expressed as a bare body).
        assert_eq!(translate_ascii_classes(r"[\W]"), r"[\W]");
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
    /// OTP 29.0.5:
    /// `re:run("ab", "(?<x>a)|(?<x>b)", [dupnames, {capture,[x],list}])`
    /// -> `{match, ["a"]}`.
    #[test]
    fn dupnames_resolves_to_the_first_participating_group() {
        assert_eq!(
            dupnames_capture("ab"),
            "a",
            "the first alternative participated, so `x` must be \"a\"; resolving \
             to the last-declared duplicate would yield the empty capture"
        );
    }

    /// The subject that makes only the SECOND duplicate participate. Without
    /// the participation rule this is the case that accidentally passes, so it
    /// is what distinguishes a real fix from picking the other fixed group.
    #[test]
    fn dupnames_resolves_the_later_group_when_it_is_the_one_that_matched() {
        assert_eq!(dupnames_capture("b"), "b");
    }

    /// Lookbehind shares the `(?<` prefix with a named group but does not
    /// capture, so a name table that counted it would shift every later group
    /// index by one.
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
        // No `\Q` -- pattern is unchanged.
        assert_eq!(translate_quote_blocks(r"a(b)c"), r"a(b)c");
    }

    #[test]
    fn reject_unsupported_pcre_only_rejects_recursion() {
        assert!(matches!(
            reject_unsupported_pcre(r"(?R)"),
            Err(RegexError::Unsupported(_, 0))
        ));
        assert!(matches!(
            reject_unsupported_pcre(r"\((?:[^()]|(?R))*\)"),
            Err(RegexError::Unsupported(_, _))
        ));
        // `(?0)` whole-pattern recursion is rejected too.
        assert!(matches!(
            reject_unsupported_pcre(r"(?0)"),
            Err(RegexError::Unsupported(_, 0))
        ));
        // Ordinary patterns and lookarounds pass.
        assert!(reject_unsupported_pcre(r"foo(?=bar)").is_ok());
        assert!(reject_unsupported_pcre(r"(?<=foo)bar").is_ok());
        assert!(reject_unsupported_pcre(r"(abc)\1").is_ok());
        // `(?R)` as literal class text is not a recursion group.
        assert!(reject_unsupported_pcre(r"[(?R)]").is_ok());
    }
}

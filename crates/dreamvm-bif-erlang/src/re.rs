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
//! strips the magic ref's in-term program payload (the ETF codec encodes only
//! the ref identity). OTP does the same, and re-attaches the rehydrated ref to
//! the still-live magic binary in the node; DREAM mirrors that via a node-local
//! `Weak`-keyed registry (see [`regex_registry`]): an in-session round-trip
//! re-attaches and runs, while a pattern whose program has been GC'd (or whose
//! compiling process has died) fails with `badarg`, exactly as OTP 29.0.5 does.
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
use std::sync::{Arc, Mutex, OnceLock, Weak};

use dreamvm_bif_traits::EnvOps;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
use dreamvm_error::Exception;
use dreamvm_term::{MagicPayload, ReprOwned, ReprView, Term};
use fancy_regex::{Captures, Match, Regex};

/// Opt-in libpcre2 backend for the C-only `re` tail (`c-pcre2` feature, default
/// OFF). See `re_pcre2.rs`. A submodule of `re` so it can reuse the private
/// option/capture/segment types without widening their visibility.
#[cfg(feature = "c-pcre2")]
#[path = "re_pcre2.rs"]
mod re_pcre2;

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
    /// ([`CompiledRegex::variant`]). The compile-time `newline` / `bsr`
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
    /// and caching it on first use. `None` if the variant does not compile,
    /// which the caller turns into `badarg` -- the same honest refusal an
    /// inline pattern outside the backend's subset gets.
    fn with_variant<R>(
        &self,
        notbol: bool,
        noteol: bool,
        f: impl FnOnce(&Engine) -> R,
    ) -> Option<R> {
        if !notbol && !noteol {
            return Some(f(&self.engine));
        }
        let cached = {
            let mut table = self.variants.lock().expect("re variant table poisoned");
            table
                .entry((notbol, noteol))
                .or_insert_with(|| {
                    let mut flags = self.flags.clone();
                    flags.notbol = notbol;
                    flags.noteol = noteol;
                    compile_engine(&self.source, &flags)
                        .map(Arc::new)
                        .map_err(|_| ())
                })
                .clone()
        };
        cached.ok().map(|engine| f(&engine))
    }
}

/// Node-local re-attach table for compiled regex programs.
///
/// A `term_to_binary`/`binary_to_term` round-trip strips a magic ref's in-term
/// [`CompiledRegex`] payload: the ETF codec encodes only the ref identity (see
/// the magic-ref doc in `dreamvm-term`), so a rehydrated MP carries a
/// payload-less ref. OTP behaves the same way -- it serialises the magic ref
/// alone and, on decode, re-attaches it to the still-live magic binary in the
/// node. Verified against OTP 29.0.5: an in-session round-trip runs, but a
/// pattern whose program has been garbage-collected (or whose compiling process
/// has died) fails with `badarg` even in the same session, because there is no
/// live magic binary to re-attach to.
///
/// This table reproduces that contract exactly. `re:compile` registers a `Weak`
/// handle keyed by the ref's id-words; [`with_engine`] upgrades it when it meets
/// a rehydrated ref. A live program upgrades -> match; a dropped program leaves
/// a dead `Weak` -> `None` -> the caller raises `badarg`, as OTP does. The
/// `Weak` keeps the table leak-free: an entry dies with the last magic ref (or
/// rehydrated tuple) that keeps its program alive.
fn regex_registry() -> &'static Mutex<HashMap<Vec<u32>, Weak<CompiledRegex>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<Vec<u32>, Weak<CompiledRegex>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The registry key for a magic ref: its id-words with trailing zeros trimmed.
///
/// [`crate::magic_ref::mint_magic_ref`] mints a three-word OTP magic-ref id; a
/// `term_to_binary`/`binary_to_term` round-trip preserves the significant words
/// but may drop a trailing zero, so the register and lookup sides normalise
/// identically. These refs always use the `nonode@nohost` sentinel node, so the
/// id-words alone identify the program.
fn regex_registry_key(r: &dreamvm_term::Ref) -> Vec<u32> {
    let mut ids = r.ids().to_vec();
    while ids.len() > 1 && ids.last() == Some(&0) {
        ids.pop();
    }
    ids
}

/// Register a freshly compiled program under its magic ref's identity, pruning
/// any entries whose program has since been dropped (bounds the table to live
/// patterns; `re:compile` is not a hot loop).
fn register_regex(magic: &Term, program: &Arc<CompiledRegex>) {
    let ReprView::Ref(r) = magic.view() else {
        return;
    };
    let key = regex_registry_key(r);
    let mut table = regex_registry().lock().expect("regex registry poisoned");
    table.retain(|_, w| w.strong_count() > 0);
    table.insert(key, Arc::downgrade(program));
}

/// Re-attach a rehydrated magic ref to its live compiled program, or `None` if
/// the program has been dropped -- the OTP-faithful `badarg` path.
fn lookup_regex(r: &dreamvm_term::Ref) -> Option<Arc<CompiledRegex>> {
    let key = regex_registry_key(r);
    let table = regex_registry().lock().expect("regex registry poisoned");
    table.get(&key)?.upgrade()
}

/// Borrow the compiled regex inside an OTP `mp()` term -- the
/// `{re_pattern, NSub, Unicode, _, MagicRef}` 5-tuple `re:compile/2` returns,
/// whose `element(5)` is a MAGIC reference carrying a [`CompiledRegex`].
///
/// Returns `None` if `term` is not such a tuple (e.g. a raw string/binary
/// pattern, handled by the run-side compile-on-the-fly path). The fast-path
/// borrow (a live, un-round-tripped MP) is tied to `term`'s lifetime; no `Arc`
/// clone or Regex clone is needed -- the caller's stack frame keeps `term` alive
/// for the duration of the helper call. Hot path: a `Logger.Formatter`-style
/// pre-compiled MP invoked once per log call.
///
/// A rehydrated MP (one produced by `binary_to_term`) has a payload-less ref, so
/// the fast path misses; it is re-attached to its still-live program through the
/// node-local [`regex_registry`]. A dropped program yields `None`, which the
/// caller turns into `badarg` -- matching OTP's live-magic-binary re-attach.
fn with_program<F, R>(term: &Term, f: F) -> Option<R>
where
    F: FnOnce(&CompiledRegex) -> R,
{
    let ReprView::Tuple(elems) = term.view() else {
        return None;
    };
    if elems.len() != 5 {
        return None;
    }
    if !matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "re_pattern") {
        return None;
    }
    // Fast path: a live MP carries its compiled engine in the ref's in-term
    // payload.
    if let Some(cr) = elems[4]
        .magic_payload()
        .and_then(|p| p.downcast_ref::<CompiledRegex>())
    {
        return Some(f(cr));
    }
    // Rehydrated MP: re-attach the payload-less ref to its live program.
    let ReprView::Ref(r) = elems[4].view() else {
        return None;
    };
    let cr = lookup_regex(r)?;
    Some(f(&cr))
}

/// [`with_program`] for the callers that only need the compiled engine as it
/// was built -- `re:replace`, `re:split`, and `re:inspect`, none of which take
/// the match-time options that select a variant program.
fn with_engine<F, R>(term: &Term, f: F) -> Option<R>
where
    F: FnOnce(&Engine) -> R,
{
    with_program(term, |cr| f(&cr.engine))
}

/// Flatten an `re:run`/`re:replace`/`re:split` SUBJECT term to its raw bytes.
///
/// OTP accepts `Subject :: iodata() | unicode:charlist()` (`re.erl:293,803`).
/// Without the `unicode` option a subject is byte-oriented `iodata()`: the C
/// BIF flattens it with `erts_iolist_size` + `erts_iolist_to_buf`
/// (`erts/emulator/beam/erl_bif_re.c:1691,1702`), i.e. exactly
/// `erlang:iolist_to_binary/1` semantics -- a (possibly improper-tail-binary)
/// list whose elements are bytes (0..=255), binaries, or nested iodata lists.
/// Integers outside 0..=255 raise `badarg` (probed: `re:run([256],"x")` ->
/// `badarg` on OTP 29.0.5), matching `collect_iolist`'s `Err` path. The
/// latin1-vs-UTF-8 interpretation of those bytes happens downstream in
/// [`Subject::decode`], not here -- this stage is byte-faithful.
///
/// This reuses the crate-canonical `iolist_to_binary` walker so the SUBJECT
/// path accepts every shape `erlang:iolist_to_binary/1` does; previously the
/// `Cons` arm delegated to `term_to_string`, which required every element to
/// be a bare codepoint and rejected real iolists (deep nesting, embedded
/// binaries, improper tails).
///
/// With `unicode` set the term is a `unicode:charlist()` and OTP flattens it
/// with `unicode:characters_to_binary(_, unicode)` (`re.erl` `to_binary/2`),
/// i.e. each integer is a CODEPOINT to be UTF-8-encoded -- so `é` (U+00E9)
/// becomes two bytes and `b` after it sits at byte offset 3, not 2. Without
/// `unicode`, a charlist is byte-oriented `iodata()` (each integer is a raw
/// 0..=255 byte, latin1), preserving the existing high-byte contract.
fn term_to_bytes(term: &Term, unicode: bool) -> Option<Vec<u8>> {
    if unicode {
        let mut buf = Vec::new();
        collect_charlist_utf8(term, &mut buf).ok()?;
        Some(buf)
    } else {
        let mut buf = Vec::new();
        crate::stdlib::collect_iolist(term, &mut buf).ok()?;
        Some(buf)
    }
}

/// Under the `unicode` option the flattened subject/pattern must be a valid
/// UTF-8 string. `collect_charlist_utf8` always emits valid UTF-8 for integer
/// codepoints, but an EMBEDDED BINARY in the iodata passes through raw, so a
/// binary carrying non-UTF-8 bytes reaches the engine unvalidated. OTP rejects
/// that: `re:run/replace/split` raise `badarg` and `re:compile` returns a
/// UTF-8 `{error, {Reason, 0}}` tuple (probed OTP 29.0.5:
/// `re:run(<<255,97>>,"a",[unicode])` -> `badarg`;
/// `re:compile(<<255,97>>,[unicode])` -> `{error, {"UTF-8 error...", 0}}`).
/// Without `unicode` the bytes are latin1 and never invalid, so this is a
/// no-op there. Returns `true` when the bytes are acceptable for `unicode`.
fn unicode_bytes_ok(bytes: &[u8], unicode: bool) -> bool {
    !unicode || std::str::from_utf8(bytes).is_ok()
}

/// Flatten a `unicode:charlist()` to UTF-8 bytes (OTP `to_binary(_, true)` =
/// `unicode:characters_to_binary(_, unicode)`).
///
/// Mirrors [`crate::stdlib::collect_iolist`]'s iterative spine walk, but an
/// integer element is a Unicode CODEPOINT (UTF-8-encoded, accepting values
/// above 255 such as `€` = U+20AC) rather than a raw latin1 byte. Binary
/// elements are already-encoded bytes and pass through unchanged (OTP treats
/// an embedded binary in a charlist as raw UTF-8 bytes). Invalid codepoints
/// (negative, or in the surrogate range, or above U+10FFFF) -> `None`,
/// matching OTP's `badarg` on a malformed unicode charlist.
fn collect_charlist_utf8(term: &Term, buf: &mut Vec<u8>) -> Result<(), Exception> {
    let mut cur = term.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Ok(()),
            ReprOwned::Binary(bytes) => {
                buf.extend_from_slice(&bytes);
                return Ok(());
            }
            ReprOwned::Cons(head, tail) => {
                match head.view() {
                    ReprView::Int(n) => {
                        let ch = u32::try_from(n)
                            .ok()
                            .and_then(char::from_u32)
                            .ok_or_else(Exception::badarg_no_interner)?;
                        let mut tmp = [0u8; 4];
                        buf.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
                    }
                    ReprView::Binary(bytes) => buf.extend_from_slice(bytes),
                    ReprView::Cons(_, _) | ReprView::Nil => collect_charlist_utf8(&head, buf)?,
                    _ => return Err(Exception::badarg_no_interner()),
                }
                cur = tail;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
}

/// Flatten an `re:run`/`re:compile`/`re:replace`/`re:split` PATTERN term to a
/// `String` for the `fancy-regex` engine.
///
/// OTP accepts `Pattern :: iodata() | unicode:charlist()` (`re.erl:283`); a
/// non-MP pattern is flattened by the C BIF with the same `erts_iolist_to_buf`
/// path as the subject (`erts/emulator/beam/erl_bif_re.c`). This mirrors that:
/// flatten the iodata to raw bytes via the crate-canonical `collect_iolist`
/// walker (so every shape `erlang:iolist_to_binary/1` accepts is accepted --
/// deep nesting, embedded binaries, improper tails, bytes 0..=255), then decode
/// those bytes for the engine.
///
/// Decoding matches OTP's latin1-default: valid UTF-8 is taken as UTF-8 (what
/// the `unicode` option requires anyway, and what `fancy-regex` -- Unicode by
/// default -- expects); otherwise each byte is a latin1 codepoint
/// (`char::from(byte)`), so a high-byte pattern like `<<200>>` becomes the
/// single codepoint U+00C8 and matches the latin1-decoded subject byte. This
/// is the same byte-to-text mapping `Subject::decode` applies, keeping pattern
/// and subject on the same codepoint basis.
///
/// Returns `None` only when the term is not valid iodata (e.g. a bare atom, a
/// tuple, or an integer outside 0..=255) -- matching `term_to_bytes`/OTP's
/// `badarg` on a malformed pattern.
fn term_to_pattern_string(term: &Term, unicode: bool) -> Option<String> {
    let bytes = term_to_bytes(term, unicode)?;
    Some(match std::str::from_utf8(&bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
    })
}

/// Does the option list contain the `unicode` atom? OTP's `check_for_unicode`
/// checks the compiled-MP unicode flag first, then `lists:member(unicode, L)`;
/// DREAM's MP resource does not record the flag, so this covers the run-time
/// `[unicode]`-option case (the confirmed divergence): a charlist subject under
/// `[unicode]` must be UTF-8-encoded so byte offsets account for multi-byte
/// characters.
fn options_have_unicode(options: &Term) -> bool {
    let mut cur = options.clone();
    while let ReprOwned::Cons(head, tail) = cur.into_repr_owned() {
        if matches!(head.view(), ReprView::Atom(a) if a.atom().as_str() == "unicode") {
            return true;
        }
        cur = tail;
    }
    false
}

/// A subject decoded into a `&str` for `fancy-regex`, plus the information
/// needed to map match offsets back to byte offsets in the *original*
/// binary (OTP `index`-capture semantics are byte offsets).
///
/// - **UTF-8 path** (the common case, and what OTP's `unicode` mode
///   requires): the bytes are valid UTF-8, so a byte offset into the
///   decoded `str` *is* a byte offset into the original binary. `remap`
///   is `None` -- the identity mapping.
/// - **latin1 path**: the bytes are not valid UTF-8, so each byte is
///   decoded as a codepoint (`char::from(byte)`). High bytes (128-255)
///   occupy 2 UTF-8 bytes in the decoded `str`, so str-byte-offsets
///   diverge from original-byte-offsets. `remap[str_byte_offset] =
///   original_byte_offset` restores OTP's byte semantics.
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
    fn decode(bytes: &[u8]) -> Self {
        Self::decode_at(bytes, 0)
    }

    /// Decode `bytes` as the subject, recording that its first byte sits at
    /// `base` in the full original subject. `base` is folded into every
    /// `orig_offset` result so `{offset, N}` reports absolute offsets.
    fn decode_at(bytes: &[u8], base: usize) -> Self {
        match std::str::from_utf8(bytes) {
            Ok(s) => Subject {
                text: s.to_owned(),
                remap: None,
                base,
            },
            Err(_) => {
                // latin1: byte -> codepoint. Build the str and the
                // str-byte-offset -> original-byte-offset map in lockstep.
                let mut text = String::with_capacity(bytes.len());
                let mut remap = Vec::with_capacity(bytes.len() + 1);
                for (orig_off, &b) in bytes.iter().enumerate() {
                    let ch = char::from(b);
                    // Every str byte produced for this char maps to orig_off.
                    for _ in 0..ch.len_utf8() {
                        remap.push(orig_off);
                    }
                    text.push(ch);
                }
                remap.push(bytes.len()); // end-of-string sentinel
                Subject {
                    text,
                    remap: Some(remap),
                    base,
                }
            }
        }
    }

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

fn atom_named(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static atom"))
}

fn ok_tuple(value: Term) -> Term {
    Term::tuple(vec![atom_named("ok"), value])
}

fn error_tuple(reason: Term) -> Term {
    Term::tuple(vec![atom_named("error"), reason])
}

// ---------------------------------------------------------------------------
// re:compile/{1,2}
// ---------------------------------------------------------------------------

/// `re:compile(Pattern) -> {ok, MP} | {error, Reason}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "re",
    name = "compile",
    arity = 1,
    cost = 10,
    wants_env = true
)]
pub fn bif_re_compile_1(env: &mut dyn EnvOps, pattern: Term) -> Result<Term, Exception> {
    compile_inner(env, &pattern, &Term::nil())
}

/// `re:compile(Pattern, Options) -> {ok, MP} | {error, Reason}`.
///
/// All OTP 29 compile-time options are accepted.  Supported options:
/// - `unicode` -- `RegexBuilder::unicode(true)` (RE2 already defaults to UTF-8).
/// - `caseless` -- `RegexBuilder::case_insensitive(true)`.
/// - `multiline` -- `RegexBuilder::multi_line(true)`.
/// - `dotall` -- `RegexBuilder::dot_matches_new_line(true)`.
/// - `extended` -- `RegexBuilder::ignore_whitespace(true)`.
/// - `ungreedy` -- `RegexBuilder::swap_greed(true)`.
/// - `anchored` -- prepend `\A` to force a start-of-string match.
/// - `no_auto_capture` -- rewrite unnamed `(` groups to `(?:` non-capturing form.
/// - `firstline` -- prepend `(?<![\s\S]*\n)` so the match must start before
///   the first newline (the matched text may continue past it).
///
/// `bsr_anycrlf`/`bsr_unicode` (control `\R`), `dollar_endonly` (restrict `$`),
/// `ucp` (widen `\w`/`\d`/`\s`), and `dupnames` (duplicate named groups) are
/// all honoured.
///
/// Unrecognised options raise `error:badarg` (OTP's C BIF rejects them).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "re",
    name = "compile",
    arity = 2,
    cost = 10,
    wants_env = true
)]
pub fn bif_re_compile_2(
    env: &mut dyn EnvOps,
    pattern: Term,
    options: Term,
) -> Result<Term, Exception> {
    compile_inner(env, &pattern, &options)
}

// ---------------------------------------------------------------------------
// Compile option parsing
// ---------------------------------------------------------------------------

/// Newline convention for the `{newline, Type}` compile option.
///
/// Controls what `.` excludes and where `^`/`$` anchor in multiline mode.
/// See the module-level `{newline, Type}` note for the full semantics table
/// and the engine mapping (including residual gaps).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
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
    /// disable Unicode mode. See the builder note in `compile_inner`.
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
    /// `:re.import/1` at run time. See [`compile_inner`] for the export path.
    export: bool,
    /// `notbol` -- the subject's first character does not begin a line, so `^`
    /// must not match there. PCRE2 applies this at MATCH time
    /// (`PCRE2_NOTBOL`); DREAM's backend has no per-match flag, so it is a
    /// pattern rewrite ([`translate_bol_eol`]) and the compiled-pattern run
    /// path derives a variant program for it ([`CompiledRegex::variant`]).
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
/// Returns `None` if an unrecognised option is encountered (caller raises
/// `error:badarg`, matching OTP's C BIF).
///
/// `bsr_anycrlf` / `bsr_unicode` (control `\R`), `dollar_endonly` (restrict
/// `$`), and `ucp` (widen `\w`/`\d`/`\s`) are honoured via pattern rewrites /
/// builder flags. `dupnames` is honoured through DREAM's own pattern-derived
/// capture-name table (see [`pattern_group_names`]).
///
/// OTP source: `erts/emulator/beam/erl_bif_re.c`, lines 446-532 (OTP 29).
fn parse_compile_options(options: &Term) -> Option<CompileFlags> {
    let mut f = CompileFlags::default();
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Some(f),
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "caseless" => f.case_insensitive = true,
                        "multiline" => f.multi_line = true,
                        "dotall" => f.dot_matches_new_line = true,
                        "extended" => f.ignore_whitespace = true,
                        "unicode" => f.unicode = true,
                        "ungreedy" => f.swap_greed = true,
                        "anchored" => f.anchored = true,
                        "no_auto_capture" => f.no_auto_capture = true,
                        "firstline" => f.firstline = true,
                        // `bsr_anycrlf` / `bsr_unicode` -- control what `\R`
                        // matches. `bsr_unicode` is the default (and exactly
                        // `fancy-regex`'s native `\R`); `bsr_anycrlf` restricts
                        // `\R` to CR/LF/CRLF via a pattern rewrite. Honoured, not
                        // discarded.
                        "bsr_anycrlf" => f.bsr = BsrMode::AnyCrLf,
                        "bsr_unicode" => f.bsr = BsrMode::Unicode,
                        // `dollar_endonly` -- restrict `$` to the absolute end.
                        // Honoured in `build_regex_with_flags` (suppresses the
                        // default before-trailing-newline `$` rewrite).
                        "dollar_endonly" => f.dollar_endonly = true,
                        // `dupnames` (duplicate named groups). Honoured on
                        // both paths: `c-pcre2` routes to libpcre2, and the
                        // default path resolves by-name captures through
                        // DREAM's own pattern-derived name table
                        // (`pattern_group_names`), because `fancy-regex`
                        // compiles every duplicate group but keeps only the
                        // last one's name.
                        "dupnames" => f.dupnames = true,
                        // `ucp` widens `\w`/`\d`/`\s` to Unicode-property
                        // classes (the `regex`-crate default), so DREAM
                        // honours it by NOT ASCII-fying those classes.
                        "ucp" => f.ucp = true,
                        // Silently accepted at compile time (only meaningful
                        // at run/match time or as metadata).
                        "newline" => {}
                        // `export` requests an exportable `{re_exported_pattern,
                        // ...}` tuple (handled in `compile_inner`); not a builder
                        // flag. Elixir's `Regex.__escape__/1` relies on this.
                        "export" => f.export = true,
                        _ => return None,
                    },
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        if let ReprView::Atom(a) = elems[0].view() {
                            match a.atom().as_str() {
                                "newline" => {
                                    // `{newline, Type}` -- parse the type atom.
                                    // Unrecognised type -> badarg (OTP rejects it).
                                    // `cr` and `any` are parsed to their variants;
                                    // `compile_inner` will see `is_notsup()` and
                                    // return an honest `{error, ...}` tuple rather
                                    // than a silent wrong match.
                                    if let ReprView::Atom(na) = elems[1].view() {
                                        match NewlineConvention::from_atom(na.atom().as_str()) {
                                            Some(conv) => f.newline = conv,
                                            None => return None,
                                        }
                                    } else {
                                        return None;
                                    }
                                }
                                "return" | "capture" => {}
                                _ => return None,
                            }
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                }
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Rewrite unnamed capturing groups `(...)` to non-capturing `(?:...)`.
///
/// Walks the pattern character-by-character, tracking:
/// - `\` escape: the next character is literal -- skip it.
/// - `[...]` character class: `(` inside a class is literal -- skip until `]`.
/// - `(?` at the start of a group: already a flag/non-capturing group -- leave alone.
/// - bare `(`: rewrite to `(?:`.
///
/// Named groups `(?P<name>...)` and `(?<name>...)` start with `(?`, so they
/// are untouched.  The result is a new `String`; the original is consumed.
///
/// This mirrors PCRE2's `PCRE2_NO_AUTO_CAPTURE` behaviour as described in
/// OTP stdlib re docs ("disables the use of numbered capturing parentheses
/// in the pattern") -- only unnamed groups are demoted; named captures are
/// preserved.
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
/// regex answer). [`compile_error_reason`] renders both as OTP's
/// `{MessageCharlist, Position}` shape.
enum RegexError {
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
/// program (see [`CompiledRegex::variant`]).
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
    // PCRE-quirks translation last -- matching `compile_inner`'s ordering so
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
    //   - `compile_inner` surfaces a `{error, {Charlist, 0}}` tuple, and
    //   - `run_inner`'s inline-pattern path raises `error:badarg`.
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
    // `unicode` is the default and a no-op (see `compile_inner`).
    let _ = flags.unicode;
    // `dupnames` is handled by engine routing (`compile_engine`), never by the
    // fancy builder; read it here so the field is not dead in a default build.
    let _ = flags.dupnames;
    builder.build().map_err(RegexError::from)
}

/// Extract compile-time flags from a `re:run/3` (or replace/split) options
/// list. Unlike [`parse_compile_options`] -- which rejects unknown options
/// for `re:compile/2` -- this skips anything it does not recognise, because
/// the run options list legitimately also carries run-only options
/// (`global`, `{capture, ...}`) parsed separately by the run-side option
/// parsers. OTP compiles a string pattern in `re:run/3` with the compile
/// options present in the same list (erl_bif_re.c run path).
fn extract_compile_flags(options: &Term) -> CompileFlags {
    let mut f = CompileFlags::default();
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Cons(head, tail) => {
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "caseless" => f.case_insensitive = true,
                        "multiline" => f.multi_line = true,
                        "dotall" => f.dot_matches_new_line = true,
                        "extended" => f.ignore_whitespace = true,
                        "unicode" => f.unicode = true,
                        "ungreedy" => f.swap_greed = true,
                        "anchored" => f.anchored = true,
                        "no_auto_capture" => f.no_auto_capture = true,
                        "firstline" => f.firstline = true,
                        "ucp" => f.ucp = true,
                        "bsr_anycrlf" => f.bsr = BsrMode::AnyCrLf,
                        "bsr_unicode" => f.bsr = BsrMode::Unicode,
                        "dollar_endonly" => f.dollar_endonly = true,
                        "dupnames" => f.dupnames = true,
                        _ => {}
                    },
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        if let ReprView::Atom(a) = elems[0].view()
                            && a.atom().as_str() == "newline"
                            && let ReprView::Atom(na) = elems[1].view()
                            && let Some(conv) = NewlineConvention::from_atom(na.atom().as_str())
                        {
                            f.newline = conv;
                        }
                        // Unrecognised type atom or other tuple options: skip.
                    }
                    _ => {}
                }
                cur = tail;
            }
            _ => return f,
        }
    }
}

fn compile_inner(env: &mut dyn EnvOps, pattern: &Term, options: &Term) -> Result<Term, Exception> {
    compile_inner_with_minter(pattern, options, &mut |program| {
        crate::magic_ref::mint_magic_ref(env, program)
    })
}

fn compile_inner_with_minter(
    pattern: &Term,
    options: &Term,
    mint_magic: &mut dyn FnMut(MagicPayload) -> Term,
) -> Result<Term, Exception> {
    // An unrecognised option raises `error:badarg` -- NOT a `{error, badopt}`
    // tuple. OTP's `re:compile/2` is a NIF whose C BIF rejects unknown options
    // by raising (probed OTP 29.0.5: `re:compile(<<"a">>,[bogus])` ->
    // `error:badarg`; `re.erl` throws `badopt` -> `badarg_with_cause`, lines
    // 1144/1435). The `{error, _}` shape is reserved for a real PATTERN error
    // (`{ErrString, Position}`), never an option error.
    let flags = match parse_compile_options(options) {
        Some(f) => f,
        None => return Err(re_badopt()),
    };
    // OTP accepts an `iodata()` pattern (re.erl:283), not just a UTF-8
    // string/charlist: flatten + latin1-decode like the subject path. With
    // the `unicode` compile option the pattern is a `unicode:charlist()`
    // (UTF-8-encoded codepoints); otherwise it is latin1 bytes.
    //
    // A non-iodata pattern term (atom, oversized integer, tuple) raises
    // `badarg` -- `re:compile(foo)` raises (probed OTP 29.0.5). But a valid
    // iodata pattern that is invalid UTF-8 under `unicode` does NOT raise; OTP
    // returns a `{error, {Reason, 0}}` tuple (`re:compile(<<255,97>>,[unicode])`
    // -> `{error,{"UTF-8 error: illegal byte (0xfe or 0xff)",0}}`), so emit the
    // shaped error tuple rather than raising.
    if flags.unicode
        && let Some(raw) = term_to_bytes(pattern, flags.unicode)
        && !unicode_bytes_ok(&raw, flags.unicode)
    {
        let msg = "UTF-8 error in pattern";
        let msg_charlist = msg
            .chars()
            .rev()
            .fold(Term::nil(), |acc, c| Term::cons(Term::int(c as i64), acc));
        return Ok(error_tuple(Term::tuple(vec![msg_charlist, Term::int(0)])));
    }
    let pattern_str = match term_to_pattern_string(pattern, flags.unicode) {
        Some(s) => s,
        None => return Err(Exception::badarg_no_interner()),
    };

    // `anchored` / `firstline` (pattern-prefix anchors), `ungreedy`
    // (inline `(?U)`), and the `RegexBuilder` setters all live in the
    // shared builder so an inline pattern compiled at run time matches a
    // pre-compiled MP. OTP erl_bif_re.c: anchored line 447, firstline 487,
    // ungreedy 503.
    match compile_engine(&pattern_str, &flags) {
        Ok(engine) => {
            if flags.export {
                // OTP returns an exportable 5-tuple
                // `{re_exported_pattern, HeaderBin, SourceBin, OrigOpts,
                // EncodedBin}` (probed OTP 29.0.5). DREAM is not PCRE2-backed,
                // so the header (idx 1) and encoded-blob (idx 4) binaries carry
                // no engine state -- `:re.import/1` recompiles from `SourceBin`
                // (idx 2) under `OrigOpts` (idx 3) regardless. OTP keeps the
                // `export` atom in the recorded opts; so does DREAM, and
                // `re:import/1` strips it before recompiling.
                let source_bin =
                    Term::binary(term_to_bytes(pattern, flags.unicode).unwrap_or_default());
                let exported = Term::tuple(vec![
                    atom_named("re_exported_pattern"),
                    Term::binary(Vec::new()),
                    source_bin,
                    options.clone(),
                    Term::binary(Vec::new()),
                ]);
                return Ok(ok_tuple(exported));
            }
            // OTP's `mp()` is the 5-tuple `{re_pattern, NumSubpatterns, Unicode,
            // _, MagicRef}` (probed OTP 29.0.5: `(a)(b)c` -> `{re_pattern,2,0,0,
            // #Ref<...>}`, `[unicode]` -> `{re_pattern,0,1,0,#Ref<...>}`).
            // `NumSubpatterns` is the capture-group count (excluding group 0);
            // the 4th field is 0 in every probed case. The 5th element is a
            // MAGIC reference (`is_reference/1`-true) carrying the compiled
            // engine; OTP holds the PCRE2 magic binary there.
            let nsub = engine.nsub();
            let unicode = i64::from(flags.unicode);
            let program = CompiledRegex::new(engine, pattern_str.clone(), flags);
            let magic = mint_magic(MagicPayload::new(Arc::clone(&program)));
            // Register the program so a `binary_to_term`-rehydrated MP can
            // re-attach to it while it stays alive (OTP-faithful; see
            // `regex_registry`).
            register_regex(&magic, &program);
            let mp = Term::tuple(vec![
                atom_named("re_pattern"),
                Term::int(nsub),
                Term::int(unicode),
                Term::int(0),
                magic,
            ]);
            Ok(ok_tuple(mp))
        }
        Err(e) => Ok(error_tuple(compile_error_reason(&e))),
    }
}

/// Build OTP's `re:compile` error reason from a [`RegexError`].
///
/// OTP shape (probed against OTP 29.0.5):
/// `re:compile("[")` -> `{error, {"missing terminating ] for character
/// class", 1}}` -- a 2-tuple of a charlist message and a byte position.
///
/// DREAM cannot reproduce PCRE2's exact wording (different engine), but it
/// matches the *shape*: `{MessageCharlist, Position}`. The position comes
/// from `fancy-regex`'s `ParseError` variant (a byte offset into the
/// pattern), or from the [`RegexError::Unsupported`] honest-rejection offset;
/// compile / runtime errors with no position report `0`.
fn compile_error_reason(e: &RegexError) -> Term {
    let (msg, pos): (String, i64) = match e {
        RegexError::Fancy(fancy_regex::Error::ParseError(p, inner)) => {
            (inner.to_string(), *p as i64)
        }
        RegexError::Fancy(other) => (other.to_string(), 0),
        RegexError::Unsupported(msg, pos) => ((*msg).to_string(), *pos as i64),
        #[cfg(feature = "c-pcre2")]
        RegexError::Pcre2(msg, pos) => (msg.clone(), *pos as i64),
    };
    let msg_charlist = msg
        .chars()
        .rev()
        .fold(Term::nil(), |acc, c| Term::cons(Term::int(c as i64), acc));
    Term::tuple(vec![msg_charlist, Term::int(pos)])
}

// ---------------------------------------------------------------------------
// re:import/1
// ---------------------------------------------------------------------------

/// `re:import(Exported) -> mp()`.
///
/// OTP's `re:import/1` takes a 5-tuple produced by `re:export/1`:
/// `{re_exported_pattern, HeaderBin, OrigBin, OrigOpts, EncodedBin}`
/// where `OrigBin` is the original regex source and `OrigOpts` is the
/// compile-options list. Per `erl_bif_re.c::re_export_1` (line 694) the
/// exported tuple carries the source string explicitly so a foreign node
/// can re-compile against its local PCRE version. DREAM re-compiles via
/// the same `compile_inner` path used by `re:compile/2`; the encoded
/// PCRE blob is ignored (Rust `regex` is RE2-shaped, not PCRE).
///
/// Phoenix's `Phoenix.Endpoint.Supervisor:build_url/2` reaches this via
/// the literal `~r"[^:]:\d"`. Elixir 1.19.4 compiled against OTP 27
/// embeds the regex as `{re_exported_pattern, ...}`, and
/// `Elixir.Regex.safe_run/3`'s fallback path calls `:re.import/1` on
/// non-`{re_pattern, ...}` shapes (`lib/elixir/lib/regex.ex::safe_run/3`).
///
/// Returns the same `mp()` resource shape as `re:compile/2`. Raises
/// `error:badarg` if the input is not a 5-tuple with the expected head
/// atom or the unwrapped pattern/options fail to compile.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "re", name = "import", arity = 1, cost = 10, wants_env = true)]
pub fn bif_re_import_1(env: &mut dyn EnvOps, exported: Term) -> Result<Term, Exception> {
    import_inner_with_minter(&exported, &mut |program| {
        crate::magic_ref::mint_magic_ref(env, program)
    })
}

fn import_inner_with_minter(
    exported: &Term,
    mint_magic: &mut dyn FnMut(MagicPayload) -> Term,
) -> Result<Term, Exception> {
    let ReprView::Tuple(elems) = exported.view() else {
        return Err(Exception::badarg_no_interner());
    };
    if elems.len() != 5 {
        return Err(Exception::badarg_no_interner());
    }
    let ReprView::Atom(head) = elems[0].view() else {
        return Err(Exception::badarg_no_interner());
    };
    if head.atom().as_str() != "re_exported_pattern" {
        return Err(Exception::badarg_no_interner());
    }
    // tpl[2] = OrigBin, tpl[3] = OrigOpts (1-indexed in C; here 0-indexed Vec
    // so index 2 / 3 -- the head atom is at index 0).
    //
    // Strip the `:export` option from the recorded opts: it tells re:compile
    // to PRODUCE an exportable pattern (per Elixir's `Regex.__escape__/1` in
    // `lib/elixir/lib/regex.ex:1054`, which calls
    // `:re.compile(source, [:export] ++ opts)` at AST-escape time). Re-
    // compiling here is the inverse direction -- we want a plain mp -- so
    // `:export` would be inappropriate and our `parse_compile_options`
    // rejects it as unknown.
    let pattern = &elems[2];
    let options = strip_export_option(&elems[3]);
    let compiled = compile_inner_with_minter(pattern, &options, mint_magic)?;
    match compiled.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => match parts[0].view() {
            // {ok, MP} -> MP
            ReprView::Atom(a) if a.atom().as_str() == "ok" => Ok(parts[1].clone()),
            // {error, _} -> badarg (OTP's re_import_1 likewise raises
            // badarg on decode failure; same external shape).
            _ => Err(Exception::badarg_no_interner()),
        },
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Walk an Erlang options list and drop any element that is the atom
/// `export`. Returns a freshly-built list of the surviving options. Any
/// non-list term passes through unchanged (compile_inner will surface
/// the badarg).
fn strip_export_option(options: &Term) -> Term {
    let mut kept: Vec<Term> = Vec::new();
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let drop =
                    matches!(head.view(), ReprView::Atom(a) if a.atom().as_str() == "export");
                if !drop {
                    kept.push(head);
                }
                cur = tail;
            }
            other => return Term::from_repr_owned(other),
        }
    }
    kept.into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term::cons(t, acc))
}

// ---------------------------------------------------------------------------
// re:run/{2,3}
// ---------------------------------------------------------------------------

/// `re:run(Subject, RE) -> match | {match, [...]} | nomatch`.
#[dreamvm_bif_macro::bif(module = "re", name = "run", arity = 2, cost = 10)]
pub fn bif_re_run_2(subject: Term, re: Term) -> Result<Term, Exception> {
    run_inner(&subject, &re, &Term::nil())
}

/// `re:run(Subject, RE, Options) -> match | {match, [...]} | nomatch`.
///
/// Supported options:
/// - `global` -- find all matches, return list of capture-lists.
/// - `{capture, Spec}` / `{capture, Spec, Type}` -- pick groups + format.
///   Spec: `all`, `first`, `none`, `all_but_first`, or a list of group
///   identifiers (atoms = names, ints = indexes).
///   Type: `index` (default, `{Start, Length}`), `binary`, `list`.
#[dreamvm_bif_macro::bif(module = "re", name = "run", arity = 3, cost = 10)]
pub fn bif_re_run_3(subject: Term, re: Term, options: Term) -> Result<Term, Exception> {
    // Options first, and strictly: see [`run_options_accepted`]. The internal
    // entry points (`re:internal_run/4`, and the lists `split`/`replace` build)
    // deliberately skip this gate -- they pass DREAM-shaped lists, not user
    // input.
    if !run_options_accepted(&options) {
        return Err(re_badopt());
    }
    run_inner(&subject, &re, &options)
}

/// `badarg` carrying OTP's `badopt` cause, for an option list `re` does not
/// recognise.
///
/// `erl_stdlib_errors:format_re_error/3` appends the `*** argument N: invalid
/// options` line only under this cause, and it appends it IN ADDITION to the
/// explanations it computes for the earlier arguments. So an option error must
/// be raised with the cause even when another argument is also wrong -- which
/// is why every option parse below runs before the operand decoding it used to
/// follow.
/// Whether `term` is a proper list (`[]`-terminated), regardless of contents.
///
/// The discriminator between the two ways `re:split/3` and `re:replace/4` can
/// reject an option list, which OTP explains DIFFERENTLY. Both are Erlang
/// wrappers over `re:run`: `process_split_params` / `get_opts_replace` throw
/// `badopt` only when the list SHAPE defeats them, and hand every item they do
/// not recognise on to `re:run`, whose own `badarg` arrives as a plain
/// `badarg_with_info`. So `re:split({a,b}, ".*", [a|b])` explains arguments 1
/// AND 3, while `re:split({a,b}, ".*", [bad_option])` explains only argument 1.
/// The BIFs `re:run/3` and `re:compile/2` have no such split -- every
/// unaccepted option there is `badopt`.
fn is_proper_list(term: &Term) -> bool {
    let mut cur = term.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return true,
            ReprOwned::Cons(_, tail) => cur = tail,
            _ => return false,
        }
    }
}

fn re_badopt() -> Exception {
    let atom =
        |s: &str| Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"));
    Exception::badarg_no_interner().with_top_frame_error_info(Term::map_from_pairs(vec![
        (atom("cause"), atom("badopt")),
        (atom("module"), atom("erl_stdlib_errors")),
    ]))
}

/// Whether every item of a `re:run/3` option list is one OTP's `parse_options`
/// accepts, and the list is proper.
///
/// `erl_bif_re.c`'s `parse_options` returns `false` -- which becomes `badarg`
/// -- for an unrecognised item, a badly shaped `{Key, Value}` tuple, or an
/// improper tail. DREAM's [`parse_run_options`] deliberately IGNORES what it
/// does not recognise so that internally-built option lists stay cheap to
/// thread, which silently accepted a user's typo: `re:run("abc", ".*",
/// [bad_option])` answered `{match, [{0,3}]}` here and `badarg` on OTP. This is
/// the acceptance gate for the public `re:run/3` entry point only.
fn run_options_accepted(options: &Term) -> bool {
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return true,
            ReprOwned::Cons(head, tail) => {
                if !run_option_accepted(&head) {
                    return false;
                }
                cur = tail;
            }
            // A non-list options term, or an improper tail.
            _ => return false,
        }
    }
}

/// One item of a `re:run/3` option list, per `erl_bif_re.c::parse_options`.
fn run_option_accepted(item: &Term) -> bool {
    match item.view() {
        ReprView::Atom(a) => matches!(
            a.atom().as_str(),
            "anchored"
                | "bsr_anycrlf"
                | "bsr_unicode"
                | "caseless"
                | "dollar_endonly"
                | "dotall"
                | "dupnames"
                // `export` is deliberately absent: `re_run` rejects it up
                // front (`parse_options(arg3) || (opts.flags &
                // PARSE_FLAG_EXPORT)`), so `re:run(S, RE, [export])` is a
                // `badopt` `badarg` even though `re:compile/2` accepts it.
                | "extended"
                | "firstline"
                | "global"
                | "multiline"
                | "never_utf"
                | "no_auto_capture"
                | "no_start_optimize"
                | "notbol"
                | "noteol"
                | "notempty"
                | "notempty_atstart"
                | "report_errors"
                | "ucp"
                | "ungreedy"
                | "unicode"
        ),
        // `{capture, Values, Type}` is the one accepted 3-tuple; its payloads
        // are validated later (`build_capture`), not here.
        ReprView::Tuple([k, _, _]) => {
            matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == "capture")
        }
        ReprView::Tuple([k, v]) => match k.view() {
            ReprView::Atom(a) => match a.atom().as_str() {
                "capture" => true,
                "offset" | "match_limit" | "match_limit_recursion" => {
                    matches!(v.view(), ReprView::Int(n) if n >= 0)
                }
                "newline" => matches!(
                    v.view(),
                    ReprView::Atom(nl)
                        if matches!(
                            nl.atom().as_str(),
                            "cr" | "crlf" | "lf" | "nul" | "anycrlf" | "any"
                        )
                ),
                _ => false,
            },
            _ => false,
        },
        _ => false,
    }
}

fn run_inner(subject: &Term, re: &Term, options: &Term) -> Result<Term, Exception> {
    let unicode = options_have_unicode(options);
    let subject_bytes = match term_to_bytes(subject, unicode) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    // Under `unicode` an invalid-UTF-8 subject raises `badarg` (OTP 29.0.5).
    if !unicode_bytes_ok(&subject_bytes, unicode) {
        return Err(Exception::badarg_no_interner());
    }
    let opts = parse_run_options(options);

    // `{offset, N}` validation (OTP byte semantics, probed OTP 29.0.5):
    // N must satisfy `0 <= N <= byte_len(flattened_subject)`. A negative or
    // non-integer N (`bad_offset`), or N past the subject's end, raises
    // `badarg` -- NOT `nomatch`. N exactly equal to the length is valid and
    // searches the empty tail (`re:run("abc","",[{offset,3}])` -> `{3,0}`).
    if opts.bad_offset || opts.offset > subject_bytes.len() {
        return Err(Exception::badarg_no_interner());
    }
    // An unrecognised capture-spec atom (e.g. `named`) raises `badarg`.
    // OTP `erl_bif_re.c` `build_capture` rejects any atom other than the
    // five documented values (`all`, `first`, `none`, `all_but_first`,
    // `all_names`). Probed OTP 29.0.5: `{capture, named, list}` -> `badarg`.
    if opts.bad_capture_spec {
        return Err(Exception::badarg_no_interner());
    }

    // Slicing the raw bytes (rather than threading a start-offset into the
    // engine) keeps the latin1 remap table aligned to the sliced subject;
    // `Subject::base` folds N back into reported offsets so they stay absolute.
    let search_bytes: &[u8] = &subject_bytes[opts.offset..];
    let subj = Subject::decode_at(search_bytes, opts.offset);

    // Path A: `re` is a compiled MP (the `{re_pattern, ...}` 5-tuple whose
    // element 5 is a magic ref). Use the regex by borrow -- no Arc/Regex clone
    // needed. This is the hot path (a pre-compiled MP invoked once per log call).
    if let Some(result) = with_compiled(re, &opts, |eng| {
        run_with_engine(eng, &subject_bytes, &subj, &opts)
    }) {
        return result;
    }

    // Path B: `re` is a raw pattern. OTP accepts `iodata()` here (re.erl:283),
    // so flatten + latin1-decode like the subject path -- not just a UTF-8
    // string/charlist. Compile on the fly (OTP supports this shape).
    //
    // A GENUINELY bad inline pattern raises `error:badarg` -- NOT `nomatch`
    // (probed OTP 29.0.5: `re:run("abc","(unclosed",[])` -> `error:badarg`;
    // likewise `[z-a]`, `a**`). OTP's `re:run/3` compiles the pattern with the
    // same C entry point as `re:compile/2`, so every compile failure propagates
    // as a raised `badarg`, identical to `re:replace`/`re:split`. This includes
    // DREAM's typed rejection of PCRE2-only constructs the default engine
    // cannot match faithfully: returning `nomatch` would be a silent wrong
    // result rather than an honest unsupported-pattern failure.
    // An invalid-UTF-8 raw pattern under `unicode` also raises `badarg`,
    // matching the subject path (`re:run(<<"ab">>,<<255,97>>,[unicode])`).
    if let Some(raw) = term_to_bytes(re, unicode)
        && !unicode_bytes_ok(&raw, unicode)
    {
        return Err(Exception::badarg_no_interner());
    }
    let pattern_str = match term_to_pattern_string(re, unicode) {
        Some(s) => s,
        None => return Err(Exception::badarg_no_interner()),
    };
    // OTP compiles the string pattern with the compile options present in the
    // run options list (`caseless`, `multiline`, ...), so honour them here.
    let mut flags = extract_compile_flags(options);
    // `notbol` / `noteol` are match-time in PCRE2; on the inline path the
    // pattern is compiled here anyway, so they fold straight into the flags.
    flags.notbol = opts.notbol;
    flags.noteol = opts.noteol;
    // `anchored` is owned by the match loop on BOTH paths (`RunOptions::
    // anchored`), so the inline path must not also bake `\A` into the pattern:
    // an absolute-start anchor cannot re-anchor at each continuation of a
    // `global` run, which is what OTP does.
    flags.anchored = false;
    let engine = match compile_engine(&pattern_str, &flags) {
        Ok(e) => e,
        // With `report_errors` the compile failure is a VALUE, not a raise:
        // `{error, {compile, {Message, Position}}}` (probed OTP 29.0.5:
        // `re:run("apa", "(p", [report_errors])` ->
        // `{error,{compile,{"missing closing parenthesis",2}}}`, where the same
        // call without the option raises `badarg`). A caller that asks to be
        // told what went wrong should not have to catch to find out.
        Err(e) if opts.report_errors => {
            return Ok(error_tuple(Term::tuple(vec![
                atom_named("compile"),
                compile_error_reason(&e),
            ])));
        }
        Err(_) => return Err(Exception::badarg_no_interner()),
    };
    Ok(run_with_engine(&engine, &subject_bytes, &subj, &opts))
}

/// Run a `re:run` against an already-compiled `mp()`.
///
/// OTP applies the run-time option list to a precompiled pattern differently
/// from an inline one, because PCRE2 fixes most options at compile time
/// (`erl_bif_re.c`, the precompiled branch of `re_run`):
///
/// - an option PCRE2 can only honour at compile time raises `badarg` rather
///   than being ignored;
/// - a `{newline, _}` or `bsr_*` that CONTRADICTS the pattern's compile-time
///   setting raises `badarg`, while an unchanged one is accepted;
/// - `anchored`, `notbol`, `noteol` and the `notempty` family are match-time
///   and DO apply.
///
/// Before this, every one of those options was parsed, accepted, and then
/// dropped on this path, so `re:run(S, MP, [anchored])` answered a match OTP
/// answers `nomatch` for: pre-compiling a pattern changed the ANSWER, not just
/// the cost.
fn with_compiled<R>(
    re: &Term,
    opts: &RunOptions,
    f: impl FnOnce(&Engine) -> R,
) -> Option<Result<R, Exception>> {
    with_program(re, |cr| {
        if opts.compile_only_opt {
            return Err(Exception::badarg_no_interner());
        }
        if let Some(newline) = opts.newline
            && newline != cr.flags.newline
        {
            return Err(Exception::badarg_no_interner());
        }
        if let Some(bsr) = opts.bsr
            && bsr != cr.flags.bsr
        {
            return Err(Exception::badarg_no_interner());
        }
        cr.with_variant(opts.notbol, opts.noteol, f)
            .ok_or_else(Exception::badarg_no_interner)
    })
}

/// Dispatch a `re:run` to the compiled engine. The `Fancy` arm is the unchanged
/// pure-Rust path; the `Pcre2` arm (only with `c-pcre2`) runs libpcre2 on the
/// raw subject bytes. `subject_bytes` is the full flattened subject (PCRE2
/// applies `{offset, N}` itself); `subj` is the fancy path's decoded view.
fn run_with_engine(eng: &Engine, subject_bytes: &[u8], subj: &Subject, opts: &RunOptions) -> Term {
    #[cfg(not(feature = "c-pcre2"))]
    let _ = subject_bytes;
    match eng {
        Engine::Fancy(r) => run_with_regex(r, subj, opts),
        #[cfg(feature = "c-pcre2")]
        Engine::Pcre2(p) => re_pcre2::run(p, subject_bytes, opts),
    }
}

/// Sorted list of the regex's named-capture-group names (the order OTP's
/// `re:inspect(MP, namelist)` reports). `fancy-regex`'s `capture_names()`
/// yields names in group-declaration order with `None` for unnamed groups;
/// OTP/PCRE2 sorts them, so sort here to match `{capture, all_names}` order.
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

fn run_with_regex(regex: &Regex, subj: &Subject, opts_in: &RunOptions) -> Term {
    // Materialise `{capture, all_names}` against this regex's name table.
    let resolved_spec = resolve_capture_spec(&opts_in.capture_spec, regex);
    let opts = &RunOptions {
        capture_spec: resolved_spec,
        ..opts_in.clone()
    };
    // Parsed from the pattern rather than taken from the engine: see
    // `pattern_group_names`. Computed once per run, not per match.
    let group_names = pattern_group_names(regex.as_str());
    if opts.global {
        let matches = global_matches(regex, &group_names, subj, opts);
        if matches.is_empty() {
            atom_named("nomatch")
        } else if captures_nothing(&opts.capture_spec) {
            // OTP's `postprocess({match,_},none,_,_,_) -> match` sits above
            // every other post-processing clause, so it answers for a `global`
            // run exactly as it does for a single one. Building the reply
            // first and asking afterwards produced one empty capture list per
            // match instead.
            atom_named("match")
        } else {
            let list = matches
                .into_iter()
                .rev()
                .fold(Term::nil(), |acc, m| Term::cons(m, acc));
            Term::tuple(vec![atom_named("match"), list])
        }
    } else {
        match find_match(regex, &subj.text, opts.notempty, opts.anchored) {
            Some(caps) => {
                if captures_nothing(&opts.capture_spec) {
                    atom_named("match")
                } else {
                    let captures_term = build_captures_term(&group_names, &caps, subj, opts);
                    Term::tuple(vec![atom_named("match"), captures_term])
                }
            }
            None => atom_named("nomatch"),
        }
    }
}

/// Collect every match for a `global` (`g`) run, faithful to PCRE2/OTP's
/// empty-match advancement rule -- the discipline `re.erl::grun2` drives via
/// the `internal_run/4` continuation loop.
///
/// `fancy_regex::captures_iter` cannot be used here: the `regex`-crate
/// iterator it delegates to SUPPRESSES an empty match that is adjacent to the
/// previous match's end (Rust's deliberate "don't report the zero-width match
/// right after a real one" rule). PCRE/OTP do the opposite -- after a match
/// ending at position `E`, the search resumes AT `E`, and a zero-width match
/// found there IS reported (probed OTP 29.0.5:
/// `re:run("aaa","a*",[global])` -> `[[{0,3}],[{3,0}]]`;
/// `re:run("a,b,","[^,]*",[global])` ->
/// `[[{0,1}],[{1,0}],[{2,1}],[{3,0}],[{4,0}]]`). Using `captures_iter` dropped
/// every `{N,0}` that sat directly after a non-empty match.
///
/// The loop therefore drives the position manually:
/// - search forward from `pos` with `captures_from_pos`;
/// - record the match (unless `notempty` rejects a zero-width whole-match);
/// - on a NON-empty match advance `pos` to the match end;
/// - on a ZERO-WIDTH match advance `pos` by one character past it (so the next
///   iteration makes progress), stopping once `pos` runs past the subject.
///
/// `notempty` keeps its OTP semantics: a zero-width whole-match is NOT
/// reported, but the scan still advances and continues looking for later
/// non-empty matches (probed OTP 29.0.5:
/// `re:run("a,b,","[^,]*",[notempty,global])` -> `[[{0,1}],[{2,1}]]`).
///
/// An engine error (e.g. a backtrack-limit hit) stops iteration with whatever
/// matched so far, consistent with OTP's bounded-match contract and the
/// single-match path's degrade-to-`nomatch` behaviour.
fn global_matches(
    regex: &Regex,
    group_names: &[Option<String>],
    subj: &Subject,
    opts: &RunOptions,
) -> Vec<Term> {
    let text = &subj.text;
    let mut matches: Vec<Term> = Vec::new();
    let mut pos = 0usize;
    // `captures_from_pos` yields `Ok(Some)` for a match, `Ok(None)` for no
    // match, and `Err` for an engine error (e.g. backtrack-limit). The two
    // latter both terminate the scan with whatever matched so far.
    while let Ok(Some(caps)) = regex.captures_from_pos(text, pos) {
        let Some(m) = caps.get(0) else { break };
        let (start, end) = (m.start(), m.end());
        // `anchored` anchors EACH iteration at the position the search resumed
        // from, exactly as `re.erl`'s `grun` loop re-enters `internal_run/4`
        // with the new `{offset, X}` and PCRE2's match-time anchor still set.
        if opts.anchored && start != pos {
            break;
        }
        let empty = start == end;
        if !(empty && opts.notempty) {
            matches.push(build_captures_term(group_names, &caps, subj, opts));
        }
        if empty {
            // Advance one character past the zero-width match so the next
            // search makes progress; stop when there is no next character.
            match text[end..].chars().next() {
                Some(c) => pos = end + c.len_utf8(),
                None => break,
            }
        } else {
            pos = end;
        }
    }
    matches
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
    /// An `{offset, V}` option was present with a value OTP rejects (a non-
    /// integer, or a negative integer). OTP raises `badarg` in that case
    /// (probed OTP 29.0.5: `re:run("abc","b",[{offset,-1}])` and
    /// `[{offset,foo}]` both `badarg`), so `run_inner` must raise rather than
    /// degrade to offset 0. The upper-bound check (`offset > subject length`)
    /// is done in `run_inner` where the flattened subject length is known.
    bad_offset: bool,
    /// A `{capture, ATOM}` or `{capture, ATOM, Type}` option was present with
    /// an ATOM that is not one of the recognised capture-spec atoms (`all`,
    /// `first`, `none`, `all_but_first`, `all_names`). OTP's `erl_bif_re.c`
    /// `build_capture` raises `badarg` in that case (probed OTP 29.0.5:
    /// `re:run("hello world", MP, [{capture, named, list}])` -> `badarg`).
    bad_capture_spec: bool,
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
    /// [`run_with_regex`] once the regex (and thus its name table) is known;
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

fn parse_run_options(options: &Term) -> RunOptions {
    let mut out = RunOptions::default();
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return out,
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "global" => out.global = true,
                        // `notempty_atstart` forbids an empty match only at the
                        // START position; DREAM's scan already advances past a
                        // zero-width match, so the two coincide for the
                        // single-match path and differ only in that
                        // `notempty_atstart` still reports a later empty match.
                        // Treated as `notempty` here rather than ignored: OTP's
                        // `PCRE2_NOTEMPTY_ATSTART` at minimum refuses the empty
                        // match at the start, which is what silently differed.
                        "notempty" | "notempty_atstart" => out.notempty = true,
                        "anchored" => out.anchored = true,
                        "report_errors" => out.report_errors = true,
                        "notbol" => out.notbol = true,
                        "noteol" => out.noteol = true,
                        "bsr_anycrlf" => out.bsr = Some(BsrMode::AnyCrLf),
                        "bsr_unicode" => out.bsr = Some(BsrMode::Unicode),
                        // OTP's `PARSE_FLAG_UNIQUE_COMPILE_OPT` set.
                        "caseless" | "dollar_endonly" | "dotall" | "dupnames" | "extended"
                        | "firstline" | "multiline" | "never_utf" | "no_auto_capture"
                        | "no_start_optimize" | "ucp" | "ungreedy" | "unicode" => {
                            out.compile_only_opt = true;
                        }
                        _ => {}
                    },
                    ReprView::Tuple(elems) => match elems {
                        [k, v] => {
                            if let ReprView::Atom(a) = k.view() {
                                match a.atom().as_str() {
                                    "capture" => match parse_capture_spec(v) {
                                        Ok(spec) => out.capture_spec = spec,
                                        Err(()) => out.bad_capture_spec = true,
                                    },
                                    // `{offset, N}` -- N is a non-negative byte
                                    // offset into the flattened subject. OTP
                                    // raises `badarg` on a negative or non-
                                    // integer value (probed OTP 29.0.5), so
                                    // flag it for `run_inner` to raise rather
                                    // than silently degrading to 0. The upper-
                                    // bound check is in `run_inner`.
                                    "offset" => match v.view() {
                                        ReprView::Int(n) if n >= 0 => out.offset = n as usize,
                                        _ => out.bad_offset = true,
                                    },
                                    "newline" => {
                                        if let ReprView::Atom(na) = v.view() {
                                            out.newline =
                                                NewlineConvention::from_atom(na.atom().as_str());
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        [k, v, t] => {
                            if let ReprView::Atom(a) = k.view()
                                && a.atom().as_str() == "capture"
                            {
                                match parse_capture_spec(v) {
                                    Ok(spec) => out.capture_spec = spec,
                                    Err(()) => out.bad_capture_spec = true,
                                }
                                match parse_capture_type(t) {
                                    Some(ty) => out.capture_type = ty,
                                    None => out.bad_capture_spec = true,
                                }
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
                cur = tail;
            }
            _ => return out,
        }
    }
}

/// Parse the capture-spec position of `{capture, SPEC}` / `{capture, SPEC, Type}`.
///
/// Returns `Err(())` for an unrecognised atom (e.g. `named`): OTP's
/// `erl_bif_re.c` `build_capture` raises `badarg` for any atom that is not
/// one of the five documented values. The error is propagated via
/// `RunOptions::bad_capture_spec` and checked in `run_inner`.
fn parse_capture_spec(term: &Term) -> Result<CaptureSpec, ()> {
    match term.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "all" => Ok(CaptureSpec::All),
            "first" => Ok(CaptureSpec::First),
            "none" => Ok(CaptureSpec::None),
            "all_but_first" => Ok(CaptureSpec::AllButFirst),
            "all_names" => Ok(CaptureSpec::AllNames),
            _ => Err(()),
        },
        ReprView::Nil | ReprView::Cons(_, _) => {
            let mut keys = Vec::new();
            let mut cur = term.clone();
            loop {
                match cur.into_repr_owned() {
                    ReprOwned::Nil => break,
                    ReprOwned::Cons(head, tail) => {
                        // `build_capture`'s list arm: an integer is a group
                        // INDEX, and an atom, a bitstring, or a (io)list is a
                        // group NAME. Anything else -- and an improper tail --
                        // is `badarg`. DREAM used to SKIP what it did not
                        // recognise, which turned `{capture, [1, {a}]}` into a
                        // phantom `{-1, 0}` where OTP raises, and dropped a
                        // `"Name"` charlist entirely.
                        match head.view() {
                            ReprView::Atom(a) => {
                                keys.push(CaptureKey::Name(a.atom().as_str().to_owned()));
                            }
                            // A negative index names no group, so it can never
                            // participate; `usize::MAX` reports it as absent,
                            // which is what OTP's out-of-range index does.
                            ReprView::Int(n) => keys
                                .push(CaptureKey::Index(usize::try_from(n).unwrap_or(usize::MAX))),
                            _ => match capture_name_bytes(&head) {
                                Some(name) => keys.push(CaptureKey::Name(name)),
                                None => return Err(()),
                            },
                        }
                        cur = tail;
                    }
                    // Improper tail: `if (l != NIL) goto error`.
                    _ => return Err(()),
                }
            }
            Ok(CaptureSpec::Named(keys))
        }
        // `build_capture`'s default arm requires a list; a tuple or any other
        // term is `badarg` (`re:run(<<"apa">>, MP, [{capture,{1,2},binary}])`).
        _ => Err(()),
    }
}

/// A capture-list element that names a group: a bitstring or an `iodata()`
/// charlist, flattened to its bytes (`build_capture` uses `erts_iolist_size` +
/// `erts_iolist_to_buf`). `None` for anything that is not one of those.
fn capture_name_bytes(term: &Term) -> Option<String> {
    match term.view() {
        ReprView::Binary(_) | ReprView::Nil | ReprView::Cons(_, _) => {
            let bytes = term_to_bytes(term, false)?;
            String::from_utf8(bytes).ok()
        }
        _ => None,
    }
}

/// The `{capture, _, Type}` position. `build_capture` accepts exactly `index`,
/// `list`, and `binary`, and raises `badarg` on anything else -- so an
/// unrecognised type must NOT fall back to `index` (probed OTP 29.0.5:
/// `re:run(<<"apa">>, MP, [{capture, [1,2], bunary}])` -> `badarg`, where
/// DREAM answered `{match, [{1,1},{-1,0}]}` as if `index` had been asked for).
fn parse_capture_type(term: &Term) -> Option<CaptureType> {
    match term.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "index" => Some(CaptureType::Index),
            "binary" => Some(CaptureType::Binary),
            "list" => Some(CaptureType::List),
            _ => None,
        },
        _ => None,
    }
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

fn build_captures_term(
    group_names: &[Option<String>],
    caps: &Captures<'_>,
    subj: &Subject,
    opts: &RunOptions,
) -> Term {
    let mut results: Vec<Term> = Vec::new();
    let participating = participating_group_count(caps);
    match &opts.capture_spec {
        CaptureSpec::None => return Term::nil(),
        // `AllNames` is resolved to a concrete `Named` (or `None`) spec in
        // `run_with_regex` before any capture term is built, so it never
        // reaches here. Treat it as `All` defensively rather than panic.
        CaptureSpec::AllNames => {
            for i in 0..participating {
                results.push(format_capture(caps.get(i), subj, opts.capture_type));
            }
        }
        CaptureSpec::All => {
            for i in 0..participating {
                results.push(format_capture(caps.get(i), subj, opts.capture_type));
            }
        }
        CaptureSpec::First => {
            results.push(format_capture(caps.get(0), subj, opts.capture_type));
        }
        CaptureSpec::AllButFirst => {
            for i in 1..participating {
                results.push(format_capture(caps.get(i), subj, opts.capture_type));
            }
        }
        CaptureSpec::Named(keys) => {
            for k in keys {
                let m = match k {
                    // First PARTICIPATING group of that name, per PCRE2's
                    // duplicate-name rule; `caps.name` pins a single group.
                    CaptureKey::Name(name) => resolve_named_capture(caps, group_names, name),
                    CaptureKey::Index(idx) => {
                        if *idx < caps.len() {
                            caps.get(*idx)
                        } else {
                            None
                        }
                    }
                };
                results.push(format_capture(m, subj, opts.capture_type));
            }
        }
    }
    results
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, t| Term::cons(t, acc))
}

fn format_capture(m: Option<Match<'_>>, subj: &Subject, ty: CaptureType) -> Term {
    match m {
        Some(mat) => match ty {
            CaptureType::Index => {
                // OTP `index` offsets are byte offsets into the original
                // binary. fancy-regex gives byte offsets into the decoded
                // `str`; remap them (identity on the UTF-8 path).
                let start = subj.orig_offset(mat.start());
                let end = subj.orig_offset(mat.end());
                Term::tuple(vec![
                    Term::int(start as i64),
                    Term::int((end - start) as i64),
                ])
            }
            CaptureType::Binary => Term::binary(mat.as_str().as_bytes().to_vec()),
            CaptureType::List => mat
                .as_str()
                .chars()
                .rev()
                .fold(Term::nil(), |acc, c| Term::cons(Term::int(c as i64), acc)),
        },
        None => match ty {
            CaptureType::Index => Term::tuple(vec![Term::int(-1), Term::int(0)]),
            CaptureType::Binary => Term::binary(Vec::new()),
            CaptureType::List => Term::nil(),
        },
    }
}

// ---------------------------------------------------------------------------
// re:replace/{3,4}
// ---------------------------------------------------------------------------

/// `re:replace(Subject, RE, Replacement) -> iodata()`.
///
/// OTP stdlib/src/re.erl line 1286.
#[dreamvm_bif_macro::bif(module = "re", name = "replace", arity = 3, cost = 10)]
pub fn bif_re_replace_3(subject: Term, re: Term, replacement: Term) -> Result<Term, Exception> {
    replace_inner(&subject, &re, &replacement, &Term::nil())
}

/// `re:replace(Subject, RE, Replacement, Options) -> iodata() | binary() | string()`.
///
/// Options:
/// - `global` -- replace all matches (default: first only).
/// - `{return, binary | list | iodata}` -- output type (default: `iodata`).
///
/// Replacement syntax (OTP stdlib/src/re.erl lines 1494-1521):
/// - `&` -- whole match.
/// - `\N` (1-9) -- capture group N.
/// - `\g{N}` or `\gN` -- capture group N (alternative syntax).
/// - `\\` -- literal backslash.
///
/// OTP stdlib/src/re.erl line 1383.
#[dreamvm_bif_macro::bif(module = "re", name = "replace", arity = 4, cost = 10)]
pub fn bif_re_replace_4(
    subject: Term,
    re: Term,
    replacement: Term,
    options: Term,
) -> Result<Term, Exception> {
    replace_inner(&subject, &re, &replacement, &options)
}

/// Return type for `re:replace` and `re:split`.
#[derive(Debug, Clone, Copy, Default)]
enum ReturnType {
    #[default]
    IoData,
    Binary,
    List,
}

/// Options parsed from `re:replace/4`'s Options list.
#[derive(Debug, Default)]
struct ReplaceOptions {
    global: bool,
    return_type: ReturnType,
}

fn parse_replace_options(options: &Term) -> Option<ReplaceOptions> {
    let mut out = ReplaceOptions::default();
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Some(out),
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "global" => out.global = true,
                        // Compile-time options forwarded to the on-the-fly
                        // compile, and match-time options handled by the run
                        // path (`anchored`, `notbol`, `noteol`, the `notempty`
                        // family). `get_opts_replace` hands everything it does
                        // not recognise on to `re:run`, so the set accepted
                        // here must be the run set.
                        "unicode" | "caseless" | "multiline" | "dotall" | "extended"
                        | "ungreedy" | "anchored" | "no_auto_capture" | "firstline"
                        | "dupnames" | "dollar_endonly" | "bsr_anycrlf" | "bsr_unicode" | "ucp"
                        | "notbol" | "noteol" | "notempty" | "notempty_atstart" | "never_utf"
                        | "no_start_optimize" => {}
                        _ => return None,
                    },
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        if let ReprView::Atom(a) = elems[0].view() {
                            match a.atom().as_str() {
                                "return" => match elems[1].view() {
                                    ReprView::Atom(ra) => match ra.atom().as_str() {
                                        "binary" => out.return_type = ReturnType::Binary,
                                        "list" => out.return_type = ReturnType::List,
                                        "iodata" => out.return_type = ReturnType::IoData,
                                        _ => return None,
                                    },
                                    _ => return None,
                                },
                                // Ignored: newline, compile-time tuple opts.
                                "newline" => {}
                                _ => return None,
                            }
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                }
                cur = tail;
            }
            _ => return None,
        }
    }
}

/// Expand an OTP-style replacement template against one set of captures.
///
/// OTP replacement grammar (stdlib/src/re.erl `precomp_repl`, lines 1494-1521):
/// - `&`       -> whole match (group 0).
/// - `\N`      -> capture group N (1-9 digit shorthand).
/// - `\gN`     -> capture group N (multi-digit, terminated by non-digit).
/// - `\g{N}`   -> capture group N (braced form).
/// - `\\`      -> literal `\`.
/// - Any other `\X` -> literal `X` (escaped char).
fn expand_replacement(template: &[u8], subject: &[u8], caps: &Captures<'_>) -> Vec<u8> {
    let mut out = Vec::with_capacity(template.len());
    let mut i = 0;
    while i < template.len() {
        match template[i] {
            b'&' => {
                if let Some(m) = caps.get(0) {
                    out.extend_from_slice(m.as_str().as_bytes());
                }
                i += 1;
            }
            b'\\' if i + 1 < template.len() => {
                i += 1;
                match template[i] {
                    b'g' if i + 1 < template.len() && template[i + 1] == b'{' => {
                        // \g{N} braced form
                        i += 2; // skip 'g' and '{'
                        let start = i;
                        while i < template.len() && template[i].is_ascii_digit() {
                            i += 1;
                        }
                        if i < template.len() && template[i] == b'}' {
                            if let Some(n) = std::str::from_utf8(&template[start..i])
                                .ok()
                                .and_then(|s| s.parse::<usize>().ok())
                                && let Some(m) = caps.get(n)
                            {
                                out.extend_from_slice(m.as_str().as_bytes());
                            }
                            i += 1; // skip '}'
                        } else {
                            // Malformed -- pass through literally.
                            out.push(b'\\');
                            out.push(b'g');
                            out.push(b'{');
                            out.extend_from_slice(&template[start..i]);
                        }
                    }
                    b'g' if i + 1 < template.len() && template[i + 1].is_ascii_digit() => {
                        // \gN multi-digit form
                        i += 1; // skip 'g'
                        let start = i;
                        while i < template.len() && template[i].is_ascii_digit() {
                            i += 1;
                        }
                        if let Some(n) = std::str::from_utf8(&template[start..i])
                            .ok()
                            .and_then(|s| s.parse::<usize>().ok())
                            && let Some(m) = caps.get(n)
                        {
                            out.extend_from_slice(m.as_str().as_bytes());
                        }
                    }
                    d @ b'1'..=b'9' => {
                        // \N single-digit group reference
                        let group = (d - b'0') as usize;
                        if let Some(m) = caps.get(group) {
                            out.extend_from_slice(m.as_str().as_bytes());
                        }
                        i += 1;
                    }
                    other => {
                        // \X -> literal X (handles \\ -> \, \& -> &, etc.)
                        out.push(other);
                        i += 1;
                    }
                }
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    // subject is unused in this path; suppress unused-variable warning
    let _ = subject;
    out
}

fn apply_return_type(bytes: Vec<u8>, rtype: ReturnType) -> Term {
    match rtype {
        ReturnType::Binary | ReturnType::IoData => Term::binary(bytes),
        ReturnType::List => {
            // Return as a charlist (list of codepoints).
            String::from_utf8_lossy(&bytes)
                .chars()
                .rev()
                .fold(Term::nil(), |acc, c| Term::cons(Term::int(c as i64), acc))
        }
    }
}

fn replace_inner(
    subject: &Term,
    re: &Term,
    replacement: &Term,
    options: &Term,
) -> Result<Term, Exception> {
    // Options first: `badopt` is what earns the `*** argument 4: invalid
    // options` line, and OTP renders it ALONGSIDE the explanations for the
    // subject, pattern and replacement. See [`re_badopt`].
    let opts = match parse_replace_options(options) {
        Some(o) => o,
        // Shape failure -> `badopt`; an unrecognised ITEM falls through to
        // `re:run`'s plain `badarg`. See [`is_proper_list`].
        None if !is_proper_list(options) => return Err(re_badopt()),
        None => return Err(Exception::badarg_no_interner()),
    };
    let unicode = options_have_unicode(options);
    let subject_bytes = match term_to_bytes(subject, unicode) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    // Under `unicode` an invalid-UTF-8 subject raises `badarg` (OTP 29.0.5:
    // `re:replace(<<255,97>>,"a","X",[unicode])` -> `badarg`).
    if !unicode_bytes_ok(&subject_bytes, unicode) {
        return Err(Exception::badarg_no_interner());
    }
    let repl_bytes = match term_to_bytes(replacement, unicode) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    let subj = Subject::decode(&subject_bytes);
    let text = subj.text.as_bytes();

    // Build the OTP `do_mlist` segment sequence: for each match, the
    // (possibly empty) untouched prefix `text[pos..start]` followed by the
    // expanded replacement, then the final untouched tail `text[pos..]`.
    // Offsets are byte offsets into `subj.text`; slicing `text` by them is
    // valid (they fall on char boundaries from fancy-regex). Returns `None`
    // when there is no match (the caller emits the subject unchanged).
    // `anchored` is a MATCH-time option here too, so it holds for a
    // pre-compiled pattern (which carries no `\A` prefix) as well as an inline
    // one, and re-anchors at each continuation of a `global` replace.
    let anchored = parse_run_options(options).anchored;
    let do_replace = |regex: &Regex| -> Option<ReplaceSegments> {
        let mut segs = ReplaceSegments::default();
        if opts.global {
            // Walk matches with a manual position drive (NOT `captures_iter`),
            // faithful to OTP's `[global]` replace empty-match semantics. The
            // `regex`-crate iterator suppresses a zero-width match adjacent to a
            // prior match end; OTP reports it, inserting the replacement there
            // (probed OTP 29.0.5: `re:replace("xax","a*","-",[global])` ->
            // `<<"-x--x-">>` -- the empty match after `x` IS replaced;
            // `re:replace("aaa","a*","-",[global])` -> `<<"--">>`). `pos` is the
            // running scan cursor; `seg_start` is where the current untouched
            // prefix begins (== previous match end), so a zero-width match that
            // steps `pos` one char forward still keeps that char in the prefix.
            let mut pos = 0usize;
            let mut seg_start = 0usize;
            let mut matched = false;
            // `Ok(None)`/`Err` both end the scan (the remaining tail is appended
            // unreplaced below).
            while let Ok(Some(caps)) = regex.captures_from_pos(&subj.text, pos) {
                let full = caps.get(0).expect("group 0 always present");
                let (mstart, mend) = (full.start(), full.end());
                // `anchored` re-anchors at each continuation, as in
                // `global_matches`.
                if anchored && mstart != pos {
                    break;
                }
                matched = true;
                segs.prefixes.push(text[seg_start..mstart].to_vec());
                segs.replacements
                    .push(expand_replacement(&repl_bytes, text, &caps));
                seg_start = mend;
                if mstart == mend {
                    // Zero-width match: step one char forward so the scan makes
                    // progress; that char stays in the next untouched prefix.
                    match subj.text[mend..].chars().next() {
                        Some(c) => pos = mend + c.len_utf8(),
                        None => break,
                    }
                } else {
                    pos = mend;
                }
            }
            if !matched {
                return None;
            }
            segs.tail = text[seg_start..].to_vec();
            Some(segs)
        } else {
            match regex.captures(&subj.text) {
                Ok(None) | Err(_) => None,
                Ok(Some(caps)) if anchored && caps.get(0).map(|m| m.start()) != Some(0) => None,
                Ok(Some(caps)) => {
                    let full = caps.get(0).unwrap();
                    segs.prefixes.push(text[..full.start()].to_vec());
                    segs.replacements
                        .push(expand_replacement(&repl_bytes, text, &caps));
                    segs.tail = text[full.end()..].to_vec();
                    Some(segs)
                }
            }
        }
    };

    // Dispatch the replace to the compiled engine. The `Fancy` arm is the
    // unchanged pure-Rust drive above; the `Pcre2` arm (only with `c-pcre2`)
    // drives libpcre2 on the raw subject bytes.
    let do_engine = |eng: &Engine| -> Option<ReplaceSegments> {
        match eng {
            Engine::Fancy(regex) => do_replace(regex),
            #[cfg(feature = "c-pcre2")]
            Engine::Pcre2(p) => re_pcre2::replace(p, &subject_bytes, &repl_bytes, &opts),
        }
    };

    // `re:replace/4` and `re:split/3` are Erlang wrappers over the same C entry
    // point as `re:run/3`, so a pre-compiled pattern gets the same treatment:
    // a compile-only option is refused, a contradicting `{newline, _}` / `bsr_*`
    // is refused, and `notbol` / `noteol` select a variant program (probed OTP
    // 29.0.5: `re:replace("apa", MP, "X", [unicode])` -> `badarg`;
    // `re:replace("apa", MP("^a"), "X", [notbol, {return,list}])` -> `"apa"`).
    let run_opts = parse_run_options(options);
    let segments: Option<ReplaceSegments> =
        if let Some(opt) = with_compiled(re, &run_opts, do_engine).transpose()? {
            opt
        } else {
            // Path B: raw pattern. OTP accepts an `iodata()` pattern (re.erl:283);
            // flatten + latin1-decode like the subject path.
            let pattern_str = match term_to_pattern_string(re, unicode) {
                Some(s) => s,
                None => return Err(Exception::badarg_no_interner()),
            };
            // OTP compiles the string pattern with the compile options in the
            // options list (`caseless`, `multiline`, ...); honour them here.
            let flags = extract_compile_flags(options);
            let engine = match compile_engine(&pattern_str, &flags) {
                Ok(e) => e,
                Err(_) => return Err(Exception::badarg_no_interner()),
            };
            do_engine(&engine)
        };

    Ok(match segments {
        // No match: OTP `do_replace` returns the original `Subject` term
        // unchanged for `iodata` (`re.erl:1424`); for `binary`/`list` it is
        // converted from the flattened subject. DREAM returns the
        // flattened-subject bytes for all three -- the `iodata` flat-binary
        // here is an additive divergence masked by `iolist_to_binary`, kept
        // simple since the confirmed oracle is the match path.
        None => apply_return_type(subject_bytes, opts.return_type),
        Some(segs) => match opts.return_type {
            // `iodata` (the default): build OTP's unflattened cons structure
            // so the raw term matches C BEAM byte-for-byte, e.g.
            // re:replace("abc","b","X") -> [<<"a">>,<<"X">>|<<"c">>].
            ReturnType::IoData => segs.into_iolist_term(),
            // `binary`/`list`: flatten the segments (OTP's `iolist_to_binary`
            // / `binary_to_list` of the same iolist).
            ReturnType::Binary | ReturnType::List => {
                apply_return_type(segs.flatten(), opts.return_type)
            }
        },
    })
}

/// The pieces of an `re:replace` result, in OTP `do_mlist` order: for each
/// match `i`, `prefixes[i]` is the untouched text before the match and
/// `replacements[i]` is the expanded replacement; `tail` is the untouched
/// remainder after the last match.
#[derive(Debug, Default)]
struct ReplaceSegments {
    prefixes: Vec<Vec<u8>>,
    replacements: Vec<Vec<u8>>,
    tail: Vec<u8>,
}

impl ReplaceSegments {
    /// Flatten to a single byte buffer (for `{return, binary|list}`).
    fn flatten(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (prefix, repl) in self.prefixes.iter().zip(self.replacements.iter()) {
            out.extend_from_slice(prefix);
            out.extend_from_slice(repl);
        }
        out.extend_from_slice(&self.tail);
        out
    }

    /// Build OTP's exact unflattened `iodata` cons structure (`do_mlist`,
    /// `re.erl:1533-1548`): each non-empty untouched prefix is a binary list
    /// element, each replacement is a binary list element, and the final
    /// untouched tail is the IMPROPER list cdr (a bare binary) -- unless the
    /// subject is fully consumed, in which case the tail is `[]` (proper end,
    /// "avoid empty binary tail", `re.erl:1533`).
    fn into_iolist_term(self) -> Term {
        // Gather the list elements (prefixes interleaved with replacements),
        // dropping empty prefixes -- OTP only emits an `Untouched` element
        // when `MPos > Pos` (a non-empty span).
        let mut elems: Vec<Vec<u8>> = Vec::new();
        for (prefix, repl) in self.prefixes.into_iter().zip(self.replacements) {
            if !prefix.is_empty() {
                elems.push(prefix);
            }
            elems.push(repl);
        }

        // The final tail is the improper cdr, except when empty (proper `[]`).
        let cdr = if self.tail.is_empty() {
            Term::nil()
        } else {
            Term::binary(self.tail)
        };

        elems
            .into_iter()
            .rev()
            .fold(cdr, |acc, bytes| Term::cons(Term::binary(bytes), acc))
    }
}

// ---------------------------------------------------------------------------
// re:split/{2,3}
// ---------------------------------------------------------------------------

/// `re:split(Subject, RE) -> [binary()]`.
///
/// OTP stdlib/src/re.erl line 914.
#[dreamvm_bif_macro::bif(module = "re", name = "split", arity = 2, cost = 10)]
pub fn bif_re_split_2(subject: Term, re: Term) -> Result<Term, Exception> {
    split_inner(&subject, &re, &Term::nil())
}

/// `re:split(Subject, RE, Options) -> SplitList`.
///
/// Options (OTP stdlib/src/re.erl `process_split_params`, lines 1454-1488):
/// - `{return, binary | list | iodata}` -- element type (default: `iodata`).
/// - `{parts, N | infinity}` -- maximum number of parts (default: unlimited).
/// - `trim` -- strip empty trailing parts (equivalent to `{parts, 0}`).
///
/// OTP stdlib/src/re.erl line 1108.
#[dreamvm_bif_macro::bif(module = "re", name = "split", arity = 3, cost = 10)]
pub fn bif_re_split_3(subject: Term, re: Term, options: Term) -> Result<Term, Exception> {
    split_inner(&subject, &re, &options)
}

/// Parts limit for `re:split`.
#[derive(Debug, Clone, Copy)]
enum PartsLimit {
    /// Unlimited parts.
    Unlimited,
    /// At most N parts total (split into at most N-1 separators, final part is remainder).
    Max(usize),
}

/// Options parsed from `re:split/3`'s Options list.
#[derive(Debug)]
struct SplitOptions {
    return_type: ReturnType,
    parts: PartsLimit,
    trim: bool,
    /// `group` -- wrap each split element (the text before a match) together
    /// with that match's sub-captures into a sublist; the trailing remainder
    /// is its own singleton sublist. OTP `do_split`'s `Group` flag
    /// (`stdlib/src/re.erl:1222-1241`). Probed OTP 29.0.5:
    /// `re:split("a1b2c","(\\d)",[{return,binary},group])` ->
    /// `[[<<"a">>,<<"1">>],[<<"b">>,<<"2">>],[<<"c">>]]`.
    group: bool,
}

impl Default for SplitOptions {
    fn default() -> Self {
        Self {
            return_type: ReturnType::Binary,
            parts: PartsLimit::Unlimited,
            trim: false,
            group: false,
        }
    }
}

fn parse_split_options(options: &Term) -> Option<SplitOptions> {
    let mut out = SplitOptions::default();
    let mut cur = options.clone();
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => return Some(out),
            ReprOwned::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                match head.view() {
                    ReprView::Atom(a) => match a.atom().as_str() {
                        "trim" => out.trim = true,
                        "group" => out.group = true,
                        // Compile-time options are forwarded to the on-the-fly
                        // compile and match-time ones to the run path; see the
                        // same list in `parse_replace_options`.
                        "unicode" | "caseless" | "multiline" | "dotall" | "extended"
                        | "ungreedy" | "anchored" | "no_auto_capture" | "firstline"
                        | "dupnames" | "dollar_endonly" | "bsr_anycrlf" | "bsr_unicode" | "ucp"
                        | "notbol" | "noteol" | "notempty" | "notempty_atstart" | "never_utf"
                        | "no_start_optimize" => {}
                        _ => return None,
                    },
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        if let ReprView::Atom(a) = elems[0].view() {
                            match a.atom().as_str() {
                                "return" => match elems[1].view() {
                                    ReprView::Atom(ra) => match ra.atom().as_str() {
                                        "binary" => out.return_type = ReturnType::Binary,
                                        "list" => out.return_type = ReturnType::List,
                                        "iodata" => out.return_type = ReturnType::IoData,
                                        _ => return None,
                                    },
                                    _ => return None,
                                },
                                "parts" => match elems[1].view() {
                                    ReprView::Atom(pa) if pa.atom().as_str() == "infinity" => {
                                        out.parts = PartsLimit::Unlimited;
                                    }
                                    ReprView::Int(0) => {
                                        // {parts, 0} is equivalent to `trim`.
                                        out.trim = true;
                                        out.parts = PartsLimit::Unlimited;
                                    }
                                    ReprView::Int(n) if n >= 1 => {
                                        out.parts = PartsLimit::Max(n as usize);
                                    }
                                    _ => return None,
                                },
                                "newline" => {}
                                _ => return None,
                            }
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                }
                cur = tail;
            }
            _ => return None,
        }
    }
}

fn bytes_to_term(bytes: &[u8], rtype: ReturnType) -> Term {
    match rtype {
        ReturnType::Binary | ReturnType::IoData => Term::binary(bytes.to_vec()),
        ReturnType::List => String::from_utf8_lossy(bytes)
            .chars()
            .rev()
            .fold(Term::nil(), |acc, c| Term::cons(Term::int(c as i64), acc)),
    }
}

fn split_inner(subject: &Term, re: &Term, options: &Term) -> Result<Term, Exception> {
    // Options first, for the same reason as `replace_inner`: see [`re_badopt`].
    let opts = match parse_split_options(options) {
        Some(o) => o,
        // Shape failure -> `badopt`; an unrecognised ITEM falls through to
        // `re:run`'s plain `badarg`. See [`is_proper_list`].
        None if !is_proper_list(options) => return Err(re_badopt()),
        None => return Err(Exception::badarg_no_interner()),
    };
    let unicode = options_have_unicode(options);
    let subject_bytes = match term_to_bytes(subject, unicode) {
        Some(b) => b,
        None => return Err(Exception::badarg_no_interner()),
    };
    // Under `unicode` an invalid-UTF-8 subject raises `badarg` (OTP 29.0.5:
    // `re:split(<<255,97>>,"a",[unicode])` -> `badarg`).
    if !unicode_bytes_ok(&subject_bytes, unicode) {
        return Err(Exception::badarg_no_interner());
    }
    let subj = Subject::decode(&subject_bytes);
    let text = subj.text.as_bytes();

    // See the `anchored` note in `replace_inner`.
    let anchored = parse_run_options(options).anchored;
    let do_split = |regex: &Regex| -> Vec<SplitPart> {
        // OTP `do_split` (stdlib/src/re.erl:1208-1241) walks the matches from
        // `re:run(..., [global])` with the DEFAULT `{capture, all}`, so each
        // match carries its sub-captures. For every match it emits a part:
        //   1. `Keep` -- the untouched text before the match (`text[pos..start]`).
        //   2. each capturing group's matched text, in group-number order
        //      (an unmatched group -> empty `<<>>`/`""`); see `dig_subpatterns`.
        // The remainder after the last match is the final part. `parts`/Limit
        // decrements PER MATCH (group elements do not count toward it).
        //
        // OTP's `{0,true,0}` special case (line 1228): a zero-width match with
        // an empty `Keep` AND all-empty sub-captures is skipped entirely (no
        // part, no groups).
        //
        // The scan drives position manually with `captures_from_pos` (NOT
        // `captures_iter`) for the same reason `global_matches` does: the
        // `regex`-crate iterator suppresses a zero-width match adjacent to a
        // prior match end, whereas OTP's `[global]` run -- which `do_split`
        // consumes -- reports it. The `{0,true,0}` rule then discards the
        // truly-degenerate empties, leaving the meaningful ones (e.g. a
        // lookbehind split `re:split("a1b2c3","(?<=\\d)")` keeps `b`/`c`).
        let max_splits = match opts.parts {
            PartsLimit::Unlimited => usize::MAX,
            // N parts = N-1 splits; the Nth part is whatever remains.
            PartsLimit::Max(n) => n.saturating_sub(1),
        };

        let mut parts: Vec<SplitPart> = Vec::new();
        // `pos` is the forward scan cursor; `seg_start` is the base of the
        // current untouched segment (== the end of the last EMITTED match).
        // They diverge after a degenerate zero-width match is skipped: the
        // cursor must advance to make progress, but the kept text still spans
        // from the last real split point (so `re:split("abc","")` keeps
        // `a`/`b`/`c`, not just the final empty tail).
        let mut pos = 0usize;
        let mut seg_start = 0usize;
        let mut split_count = 0usize;

        while split_count < max_splits {
            let caps = match regex.captures_from_pos(&subj.text, pos) {
                Ok(Some(c)) => c,
                // No more matches, or an engine error -- the remainder becomes
                // the final part below.
                Ok(None) | Err(_) => break,
            };
            let full = caps.get(0).expect("group 0 always present in a match");
            let (mstart, mend) = (full.start(), full.end());
            // `anchored` re-anchors at each continuation, as in `do_replace`.
            if anchored && mstart != pos {
                break;
            }
            let kept = &text[seg_start..mstart];

            // Gather group 1..N contents (or empty for an unmatched group).
            let group_count = caps.len().saturating_sub(1);
            let mut groups: Vec<Vec<u8>> = Vec::with_capacity(group_count);
            let mut all_groups_empty = true;
            for i in 1..caps.len() {
                match caps.get(i) {
                    Some(g) => {
                        if !g.as_str().is_empty() {
                            all_groups_empty = false;
                        }
                        groups.push(g.as_str().as_bytes().to_vec());
                    }
                    None => groups.push(Vec::new()),
                }
            }

            // OTP `{KeptLen, empty_sub, MainL} =:= {0, true, 0}` -> skip. A
            // degenerate match emits no part and does NOT move `seg_start`, so
            // its kept text rolls into the next emitted segment.
            let degenerate = kept.is_empty() && all_groups_empty && mstart == mend;
            if !degenerate {
                parts.push(SplitPart {
                    keep: kept.to_vec(),
                    groups,
                });
                split_count += 1;
                seg_start = mend;
            }

            // Advance the scan cursor: a zero-width match steps one char forward
            // so the next search makes progress (mirrors `global_matches`); a
            // non-empty match resumes at its end.
            if mstart == mend {
                match subj.text[mend..].chars().next() {
                    Some(c) => pos = mend + c.len_utf8(),
                    None => break,
                }
            } else {
                pos = mend;
            }
        }
        // Remainder (or the whole subject if no matches): a part with no groups.
        parts.push(SplitPart {
            keep: text[seg_start..].to_vec(),
            groups: Vec::new(),
        });

        if opts.trim {
            // OTP `do_backstrip_empty`: drop trailing parts whose every element
            // is empty. Without `group` a part is its keep + groups; with
            // `group` the same emptiness test applies per sublist.
            while parts.last().map(SplitPart::is_all_empty).unwrap_or(false) {
                parts.pop();
            }
        }
        parts
    };

    // Dispatch the split to the compiled engine. The `Fancy` arm is the
    // unchanged pure-Rust drive above; the `Pcre2` arm (only with `c-pcre2`)
    // drives libpcre2 on the raw subject bytes.
    let do_engine = |eng: &Engine| -> Vec<SplitPart> {
        match eng {
            Engine::Fancy(regex) => do_split(regex),
            #[cfg(feature = "c-pcre2")]
            Engine::Pcre2(p) => re_pcre2::split(p, &subject_bytes, &opts),
        }
    };

    // Same precompiled-pattern option rules as `re:run/3`; see `replace_inner`.
    let run_opts = parse_run_options(options);
    let parts: Vec<SplitPart> =
        if let Some(p) = with_compiled(re, &run_opts, do_engine).transpose()? {
            p
        } else {
            // Path B: raw pattern. OTP accepts an `iodata()` pattern (re.erl:283);
            // flatten + latin1-decode like the subject path.
            let pattern_str = match term_to_pattern_string(re, options_have_unicode(options)) {
                Some(s) => s,
                None => return Err(Exception::badarg_no_interner()),
            };
            // OTP compiles the string pattern with the compile options in the
            // options list (`caseless`, `multiline`, ...); honour them here.
            let flags = extract_compile_flags(options);
            let engine = match compile_engine(&pattern_str, &flags) {
                Ok(e) => e,
                Err(_) => return Err(Exception::badarg_no_interner()),
            };
            do_engine(&engine)
        };

    // Assemble the result. `group` wraps each part (keep + its sub-captures)
    // into a sublist; the flat form splices keep + groups into one list.
    let chunk_term = |bytes: &[u8]| bytes_to_term(bytes, opts.return_type);
    let list = if opts.group {
        parts
            .into_iter()
            .map(|part| {
                let mut elems = Vec::with_capacity(1 + part.groups.len());
                elems.push(chunk_term(&part.keep));
                elems.extend(part.groups.iter().map(|g| chunk_term(g)));
                elems
                    .into_iter()
                    .rev()
                    .fold(Term::nil(), |acc, t| Term::cons(t, acc))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .fold(Term::nil(), |acc, t| Term::cons(t, acc))
    } else {
        let mut flat: Vec<Term> = Vec::new();
        for part in &parts {
            flat.push(chunk_term(&part.keep));
            flat.extend(part.groups.iter().map(|g| chunk_term(g)));
        }
        flat.into_iter()
            .rev()
            .fold(Term::nil(), |acc, t| Term::cons(t, acc))
    };
    Ok(list)
}

/// One `re:split` output unit: the text kept before a match (`keep`) plus that
/// match's sub-capture contents (`groups`, group 1..N in order, empty for an
/// unmatched group). The trailing remainder is a `keep` with no `groups`.
/// `group` mode emits each as a sublist `[keep | groups]`; the flat mode
/// splices `keep` then `groups` into the result list.
struct SplitPart {
    keep: Vec<u8>,
    groups: Vec<Vec<u8>>,
}

impl SplitPart {
    /// OTP `do_backstrip_empty`'s per-part emptiness test for `trim`: a part is
    /// "empty" when its keep AND every sub-capture is empty.
    fn is_all_empty(&self) -> bool {
        self.keep.is_empty() && self.groups.iter().all(Vec::is_empty)
    }
}

// ---------------------------------------------------------------------------
// re:internal_run/4 -- NIF-backed low-level run for grun2
// ---------------------------------------------------------------------------

/// `re:internal_run(Subject, RE, Options, FirstCall) -> match | {match,[...]} | nomatch`.
///
/// The NIF behind `re.erl::grun2/3`, which drives the `global` option path.
/// `grun2` calls `re:internal_run(Subject, RE, [{offset, X} | Options], First)`
/// repeatedly, where `First` is `true` for the initial call and `false` for
/// continuations (`boolean()` in the OTP spec).
///
/// DREAM's `re:run/3` already handles `global` natively inside `run_inner`,
/// so this is a thin delegation: `internal_run/4` strips `FirstCall` (the
/// 4th arg) and forwards `Subject`, `RE`, and `Options` to `run_inner`.
/// The `FirstCall` flag is ignored at DREAM level -- the `run_inner` path is
/// stateless and does not need it.
///
/// OTP source: `lib/stdlib/src/re.erl` line 820 (spec), line 850 (NIF stub).
/// OTP probe (OTP 29.0.5):
///   `re:run("aaab", MP, [global])` -> `{match,[[{0,4},{0,3}]]}`.
/// Called internally as:
///   `re:internal_run(Subject, RE, [{offset,X}|Opts], FirstBool)` -> same shape.
///
/// Return shape: identical to `re:run/3` -- `match | {match, Captures} | nomatch`.
#[dreamvm_bif_macro::bif(module = "re", name = "internal_run", arity = 4, cost = 10)]
pub fn bif_re_internal_run_4(
    subject: Term,
    re: Term,
    options: Term,
    _first_call: Term,
) -> Result<Term, Exception> {
    // `_first_call` is a boolean (true|false) indicating whether this is the
    // first call in a global-match loop. DREAM's run_inner is stateless so
    // we ignore it; correctness is unaffected.
    run_inner(&subject, &re, &options)
}

// ---------------------------------------------------------------------------
// re:version/0
// ---------------------------------------------------------------------------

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

/// `re:inspect(MP, namelist) -> {namelist, [Names]}`.
#[dreamvm_bif_macro::bif(module = "re", name = "inspect", arity = 2, cost = 1)]
pub fn bif_re_inspect_2(mp: Term, key: Term) -> Result<Term, Exception> {
    let key_str = match key.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let result = with_engine(&mp, |eng| {
        if key_str == "namelist" {
            // OTP/PCRE2 reports the namelist SORTED, not in declaration order
            // (PCRE2 stores named groups in a sorted name table). Probed OTP
            // 29.0.5: `re:compile("(?<foo>a)(?<bar>b)")` then
            // `re:inspect(MP, namelist)` -> `{namelist, [<<"bar">>,<<"foo">>]}`.
            // Both engines report the same sort `{capture, all_names}` uses,
            // keeping the two name-ordered surfaces consistent.
            let sorted: Vec<String> = match eng {
                Engine::Fancy(rgx) => sorted_group_names(rgx),
                #[cfg(feature = "c-pcre2")]
                Engine::Pcre2(p) => p.sorted_names().to_vec(),
            };
            let names: Vec<Term> = sorted
                .into_iter()
                .map(|n| Term::binary(n.into_bytes()))
                .collect();
            let list = names
                .into_iter()
                .rev()
                .fold(Term::nil(), |acc, t| Term::cons(t, acc));
            Ok(Term::tuple(vec![atom_named("namelist"), list]))
        } else {
            Err(Exception::badarg_no_interner())
        }
    });
    match result {
        Some(r) => r,
        None => Err(Exception::badarg_no_interner()),
    }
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

    fn test_magic_ref(program: MagicPayload) -> Term {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let words = dreamvm_term::magic_ref_counter_words(dreamvm_term::next_ref_counter());
        let reference = domain
            .mint_magic_ref(words)
            .expect("test magic-reference words are valid");
        Term::magic_reference(reference, program)
    }

    fn bif_re_compile_1_inner(pattern: Term) -> Result<Term, Exception> {
        compile_inner_with_minter(&pattern, &Term::nil(), &mut test_magic_ref)
    }

    fn bif_re_compile_2_inner(pattern: Term, options: Term) -> Result<Term, Exception> {
        compile_inner_with_minter(&pattern, &options, &mut test_magic_ref)
    }

    fn bif_re_import_1_inner(exported: Term) -> Result<Term, Exception> {
        import_inner_with_minter(&exported, &mut test_magic_ref)
    }

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }
    fn bin(s: &str) -> Term {
        Term::binary(s.as_bytes().to_vec())
    }
    fn list(items: Vec<Term>) -> Term {
        items
            .into_iter()
            .rev()
            .fold(Term::nil(), |acc, t| Term::cons(t, acc))
    }
    fn ok_tag() -> &'static str {
        "ok"
    }
    /// Assert `mp` is OTP's `mp()` shape: the `{re_pattern, NSub, U, _, MagicRef}`
    /// 5-tuple whose element 5 is a (magic) reference -- `is_reference/1`-true,
    /// exactly as OTP 29.0.5.
    fn assert_mp_shape(mp: &Term) {
        match mp.view() {
            ReprView::Tuple(t) if t.len() == 5 => {
                assert!(
                    matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "re_pattern"),
                    "MP head must be re_pattern, got {mp:?}"
                );
                assert!(
                    t[4].is_reference(),
                    "MP element 5 must be a (magic) reference, got {mp:?}"
                );
            }
            other => panic!("expected re_pattern 5-tuple MP, got {other:?}"),
        }
    }

    #[test]
    fn compile_simple_pattern_returns_ok_mp() {
        let r = bif_re_compile_1_inner(bin(r"^hello$")).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == ok_tag())
                );
                assert_mp_shape(&elems[1]);
            }
            _ => panic!("expected {{ok, MP}}, got {:?}", r),
        }
    }

    #[test]
    fn compile_invalid_pattern_returns_error() {
        let r = bif_re_compile_1_inner(bin(r"[unclosed")).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error")
                );
            }
            _ => panic!("expected {{error, _}}, got {:?}", r),
        }
    }

    /// OTP's `re:compile` error reason is a 2-tuple `{MessageCharlist, Pos}`,
    /// not a binary. Probed: `re:compile("[")` ->
    /// `{error, {"missing terminating ] for character class", 1}}`.
    /// DREAM matches the *shape* (charlist message + integer position),
    /// not PCRE2's exact wording (different engine).
    #[test]
    fn compile_error_reason_is_charlist_position_tuple() {
        let r = bif_re_compile_1_inner(bin("[")).unwrap();
        let reason = match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 && is_error(&elems[0]) => elems[1].clone(),
            _ => panic!("expected {{error, _}}, got {:?}", r),
        };
        match reason.view() {
            ReprView::Tuple(parts) if parts.len() == 2 => {
                // parts[0] is a non-empty charlist (list of ints).
                let msg_len = {
                    let mut n = 0usize;
                    let mut cur = parts[0].clone();
                    while let ReprOwned::Cons(h, tl) = cur.into_repr_owned() {
                        assert!(matches!(h.view(), ReprView::Int(_)), "msg elem not int");
                        n += 1;
                        cur = tl;
                    }
                    n
                };
                assert!(msg_len > 0, "error message charlist must be non-empty");
                // parts[1] is an integer position.
                assert!(
                    matches!(parts[1].view(), ReprView::Int(_)),
                    "position must be an integer, got {:?}",
                    parts[1]
                );
            }
            _ => panic!("expected {{Charlist, Pos}} reason, got {:?}", reason),
        }
    }

    fn is_error(t: &Term) -> bool {
        matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "error")
    }

    // -----------------------------------------------------------------------
    // PCRE constructs (fancy-regex): lookaround / backref in replace + split.
    // Ground truth probed against OTP 29.0.5.
    // -----------------------------------------------------------------------

    /// `re:replace` with a lookahead pattern. OTP:
    /// `re:replace("foobar foobaz","foo(?=bar)","X",[global,{return,binary}])`
    /// -> `<<"Xbar foobaz">>`.
    #[test]
    fn replace_lookahead_pattern_matches_otp() {
        let opts = list(vec![
            atom("global"),
            Term::tuple(vec![atom("return"), atom("binary")]),
        ]);
        let r = bif_re_replace_4_inner(bin("foobar foobaz"), bin("foo(?=bar)"), bin("X"), opts)
            .unwrap();
        assert_eq!(bin_content(&r), b"Xbar foobaz");
    }

    /// `re:replace` with a backreference in the *pattern*. OTP:
    /// `re:replace("hello hello world","(\\w+) \\1","DUP",[{return,binary}])`
    /// -> `<<"DUP world">>`.
    #[test]
    fn replace_backref_in_pattern_matches_otp() {
        let opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let r =
            bif_re_replace_4_inner(bin("hello hello world"), bin(r"(\w+) \1"), bin("DUP"), opts)
                .unwrap();
        assert_eq!(bin_content(&r), b"DUP world");
    }

    /// `re:replace` global with a zero-width lookahead. OTP:
    /// `re:replace("abc","(?=.)","-",[global,{return,binary}])`
    /// -> `<<"-a-b-c">>` (insert before each char, none at end).
    #[test]
    fn replace_global_zero_width_lookahead_matches_otp() {
        let opts = list(vec![
            atom("global"),
            Term::tuple(vec![atom("return"), atom("binary")]),
        ]);
        let r = bif_re_replace_4_inner(bin("abc"), bin("(?=.)"), bin("-"), opts).unwrap();
        assert_eq!(bin_content(&r), b"-a-b-c");
    }

    /// `re:replace` global with an empty pattern. OTP:
    /// `re:replace("abc","","-",[global,{return,binary}])`
    /// -> `<<"-a-b-c-">>` (insert at every position incl. end).
    #[test]
    fn replace_global_empty_pattern_matches_otp() {
        let opts = list(vec![
            atom("global"),
            Term::tuple(vec![atom("return"), atom("binary")]),
        ]);
        let r = bif_re_replace_4_inner(bin("abc"), bin(""), bin("-"), opts).unwrap();
        assert_eq!(bin_content(&r), b"-a-b-c-");
    }

    /// `re:split` with a lookbehind (zero-width) pattern. OTP:
    /// `re:split("a1b2c3","(?<=\\d)",[{return,binary}])`
    /// -> `[<<"a1">>,<<"b2">>,<<"c3">>,<<>>]`.
    #[test]
    fn split_lookbehind_zero_width_matches_otp() {
        let opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let r = bif_re_split_3_inner(bin("a1b2c3"), bin(r"(?<=\d)"), opts).unwrap();
        let parts = collect_binaries(&r);
        assert_eq!(
            parts,
            vec![b"a1".to_vec(), b"b2".to_vec(), b"c3".to_vec(), b"".to_vec()]
        );
    }

    /// Non-UTF-8 subject: `index`-capture offsets must remain *byte* offsets
    /// into the original binary (OTP non-`unicode` byte semantics), even
    /// though `fancy-regex` works on a latin1-decoded `str` where high bytes
    /// occupy two UTF-8 bytes. Subject `<<0xFF, "ab">>`, pattern `ab`: the
    /// match starts at original byte offset 1, length 2.
    #[test]
    fn run_latin1_subject_index_offsets_are_byte_offsets() {
        let subject = Term::binary(vec![0xFF, b'a', b'b']);
        let opts = list(vec![Term::tuple(vec![
            atom("capture"),
            atom("first"),
            atom("index"),
        ])]);
        let r = bif_re_run_3_inner(subject, bin("ab"), opts).unwrap();
        let captures = match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected {{match, _}}, got {:?}", r),
        };
        // First (and only) capture: {1, 2} -- byte offset 1, byte length 2.
        match captures.into_repr_owned() {
            ReprOwned::Cons(h, _) => match h.view() {
                ReprView::Tuple(span) if span.len() == 2 => {
                    assert!(
                        matches!(span[0].view(), ReprView::Int(1)),
                        "start must be byte offset 1, got {:?}",
                        span[0]
                    );
                    assert!(
                        matches!(span[1].view(), ReprView::Int(2)),
                        "len must be 2, got {:?}",
                        span[1]
                    );
                }
                _ => panic!("expected {{Start,Length}}, got {:?}", h),
            },
            _ => panic!("expected non-empty capture list"),
        }
    }

    /// `re:run/2` must accept a full `iodata()` SUBJECT, not just a binary or
    /// a flat codepoint charlist. OTP's subject spec is
    /// `iodata() | unicode:charlist()` (`re.erl:293`); the C BIF flattens it
    /// with `erts_iolist_to_buf` == `erlang:iolist_to_binary/1`
    /// (`erl_bif_re.c:1691,1702`). Ground truth probed against OTP 29.0.5
    /// (`re:run(Subject, "b")` and capture variants):
    ///   <<"abc">>                       -> {match,[{1,1}]}
    ///   "abc"                           -> {match,[{1,1}]}
    ///   [<<"ab">>, $c]                  -> {match,[{1,1}]}   (shallow iolist)
    ///   [<<"a">>, [$b, <<"c">>], $d]    -> {match,[{1,1}]}   (deep iolist)
    ///   [$a, $b | <<"c">>]              -> {match,[{1,1}]}   (improper tail)
    /// and the deep iolist with a captured group `(bc)`     -> {match,[{1,2},{1,2}]}.
    ///
    /// Before the fix the `Cons` subject arm delegated to `term_to_string`,
    /// which `badarg`s on every iolist that is not a flat codepoint list.
    fn assert_match_span(r: &Term, want: &[(i64, i64)]) {
        let captures = match r.view() {
            ReprView::Tuple(elems)
                if elems.len() == 2
                    && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match") =>
            {
                elems[1].clone()
            }
            _ => panic!("expected {{match, [...]}}, got {:?}", r),
        };
        let mut got: Vec<(i64, i64)> = Vec::new();
        let mut cur = captures;
        while let ReprOwned::Cons(h, tl) = cur.into_repr_owned() {
            match h.view() {
                ReprView::Tuple(span) if span.len() == 2 => {
                    let s = match span[0].view() {
                        ReprView::Int(n) => n,
                        _ => panic!("start not int: {:?}", span[0]),
                    };
                    let l = match span[1].view() {
                        ReprView::Int(n) => n,
                        _ => panic!("len not int: {:?}", span[1]),
                    };
                    got.push((s, l));
                }
                _ => panic!("expected {{Start,Length}}, got {:?}", h),
            }
            cur = tl;
        }
        assert_eq!(got, want, "capture spans diverge from OTP 29.0.5");
    }

    #[test]
    fn run_accepts_iodata_subject_matches_otp() {
        // Binary subject (already worked) -- baseline.
        assert_match_span(
            &bif_re_run_2_inner(bin("abc"), bin("b")).unwrap(),
            &[(1, 1)],
        );
        // Flat codepoint charlist (already worked).
        assert_match_span(
            &bif_re_run_2_inner(
                list(vec![
                    Term::int(b'a' as i64),
                    Term::int(b'b' as i64),
                    Term::int(b'c' as i64),
                ]),
                bin("b"),
            )
            .unwrap(),
            &[(1, 1)],
        );
        // Shallow iolist: [<<"ab">>, $c].
        let shallow = list(vec![bin("ab"), Term::int(b'c' as i64)]);
        assert_match_span(&bif_re_run_2_inner(shallow, bin("b")).unwrap(), &[(1, 1)]);
        // Deep iolist: [<<"a">>, [$b, <<"c">>], $d].
        let deep = || {
            list(vec![
                bin("a"),
                list(vec![Term::int(b'b' as i64), bin("c")]),
                Term::int(b'd' as i64),
            ])
        };
        assert_match_span(&bif_re_run_2_inner(deep(), bin("b")).unwrap(), &[(1, 1)]);
        // Deep iolist with a captured group: {match,[{1,2},{1,2}]}.
        assert_match_span(
            &bif_re_run_2_inner(deep(), bin("(bc)")).unwrap(),
            &[(1, 2), (1, 2)],
        );
        // Improper-tail-binary iolist: [$a, $b | <<"c">>].
        let improper = Term::cons(
            Term::int(b'a' as i64),
            Term::cons(Term::int(b'b' as i64), bin("c")),
        );
        assert_match_span(&bif_re_run_2_inner(improper, bin("b")).unwrap(), &[(1, 1)]);
    }

    /// High-byte iodata subject is treated as latin1 bytes (NOT UTF-8) without
    /// the `unicode` option, and index offsets stay byte-accurate. The
    /// subject `[200, <<201>>]` flattens to the two raw bytes `<<200, 201>>`;
    /// each is one byte to the byte-oriented engine. OTP 29.0.5 ground truth:
    ///   re:run([200, <<201>>], "^..$")  -> {match,[{0,2}]}  (exactly 2 bytes)
    ///   re:run([200, $b, <<201>>], "b") -> {match,[{1,1}]}  (byte at offset 1)
    /// Confirms the SUBJECT flattens to raw bytes 0..255 and `Subject::decode`'s
    /// latin1 path keeps capture offsets byte-oriented. (A high byte is a
    /// latin1 byte, not a UTF-8-encoded codepoint -- OTP only UTF-8-encodes a
    /// subject under the `unicode` option, and even then rejects codepoints
    /// > 255 in an iodata subject via `erts_iolist_to_buf`.)
    #[test]
    fn run_iodata_subject_high_bytes_are_latin1_matches_otp() {
        let subject = list(vec![Term::int(200), Term::binary(vec![201])]);
        assert_match_span(
            &bif_re_run_2_inner(subject, bin("^..$")).unwrap(),
            &[(0, 2)],
        );

        let subject2 = list(vec![
            Term::int(200),
            Term::int(b'b' as i64),
            Term::binary(vec![201]),
        ]);
        assert_match_span(&bif_re_run_2_inner(subject2, bin("b")).unwrap(), &[(1, 1)]);
    }

    /// GAP-8 follow-on: the PATTERN accepts `iodata()` like the SUBJECT does.
    /// OTP's `re:run`/`re:compile` pattern is `iodata() | unicode:charlist()`
    /// (`lib/stdlib/src/re.erl:283`); the C BIF flattens a non-MP pattern with
    /// `erts_iolist_to_buf` exactly like the subject. Before this fix DREAM's
    /// pattern path went through `term_to_string`, which rejected non-UTF-8
    /// binaries and real iolists (deep nesting, embedded binaries, improper
    /// tails). Ground truth probed against OTP 29.0.5:
    ///   re:run("abc", ["a", <<"b">>])  -> {match,[{0,2}]}   (iolist pattern "ab")
    ///   re:run("abc", ["ab"|<<"c">>])  -> {match,[{0,3}]}   (improper-tail "abc")
    ///   re:run(<<200,"abc">>, <<200>>) -> {match,[{0,1}]}   (high-byte binary pat)
    #[test]
    fn run_accepts_iodata_pattern_matches_otp() {
        // Iolist pattern [<<"a">>, $b] flattens to "ab".
        let iolist_pat = list(vec![bin("a"), Term::int(b'b' as i64)]);
        assert_match_span(
            &bif_re_run_2_inner(bin("abc"), iolist_pat).unwrap(),
            &[(0, 2)],
        );
        // Improper-tail-binary pattern [$a, $b | <<"c">>] flattens to "abc".
        let improper_pat = Term::cons(
            Term::int(b'a' as i64),
            Term::cons(Term::int(b'b' as i64), bin("c")),
        );
        assert_match_span(
            &bif_re_run_2_inner(bin("abc"), improper_pat).unwrap(),
            &[(0, 3)],
        );
    }

    /// High-byte (non-UTF-8) binary PATTERN is treated as a latin1 byte and
    /// matches the corresponding byte in a latin1 subject. OTP 29.0.5:
    ///   re:run(<<200,"abc">>, <<200>>) -> {match,[{0,1}]}
    /// Before the fix `term_to_string(<<200>>)` returned None (invalid UTF-8)
    /// and the run raised `badarg`. The flatten+latin1-decode pattern path
    /// matches OTP's byte semantics.
    #[test]
    fn run_high_byte_binary_pattern_matches_otp() {
        let subject = Term::binary(vec![200, b'a', b'b', b'c']);
        let pattern = Term::binary(vec![200]);
        assert_match_span(&bif_re_run_2_inner(subject, pattern).unwrap(), &[(0, 1)]);
    }

    /// `re:compile/1` accepts a high-byte (non-UTF-8) binary pattern. OTP
    /// 29.0.5: `element(1, re:compile(<<200>>))` -> `ok`. Before the fix the
    /// pattern was rejected by `term_to_string` and compile raised `badarg`.
    #[test]
    fn compile_high_byte_binary_pattern_returns_ok_mp() {
        let r = bif_re_compile_1_inner(Term::binary(vec![200])).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == ok_tag())
                );
                assert_mp_shape(&elems[1]);
            }
            _ => panic!("expected {{ok, MP}}, got {:?}", r),
        }
    }

    /// Regression check: dialyzer's `pp_spec/1` calls
    /// `re:run(Sig, RE, [{capture,all_but_first,list},dotall,unicode])` where
    /// `Sig` is the deep iolist `erl_pp:form/2` returns. Before the fix this
    /// `badarg`'d, so DREAM fell into the unwrapped-signature fallback and the
    /// default-indentation warning text diverged from C BEAM. With the iodata
    /// subject path, the captured group matches OTP byte-for-byte. Ground
    /// truth (OTP 29.0.5, both flat and deep subjects):
    ///   {match,["() -> {'tuple', 'here'}"]}
    #[test]
    fn run_dt3a_pp_spec_deep_iolist_subject_matches_otp() {
        // RE = <<"-spec a:b\s*(.*)\.\n*">>
        let re = bin(r"-spec a:b\s*(.*)\.\n*");
        let opts = list(vec![
            Term::tuple(vec![atom("capture"), atom("all_but_first"), atom("list")]),
            atom("dotall"),
            atom("unicode"),
        ]);
        // Deep iolist exactly as erl_pp:form returns it through pp_spec:
        // ["-spec a:b",[],[["() -> "],[["{"],["'tuple'",", ","'here'"],["}"]]],".\n"]
        let cl = |s: &str| {
            s.bytes()
                .rev()
                .fold(Term::nil(), |acc, b| Term::cons(Term::int(b as i64), acc))
        };
        let deep = list(vec![
            cl("-spec a:b"),
            Term::nil(),
            list(vec![
                list(vec![cl("() -> ")]),
                list(vec![
                    list(vec![cl("{")]),
                    list(vec![cl("'tuple'"), cl(", "), cl("'here'")]),
                    list(vec![cl("}")]),
                ]),
            ]),
            cl(".\n"),
        ]);
        let r = bif_re_run_3_inner(deep, re, opts).unwrap();
        // {match, ["() -> {'tuple', 'here'}"]} -- one capture, a charlist.
        let cap_list = match r.view() {
            ReprView::Tuple(elems)
                if elems.len() == 2
                    && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match") =>
            {
                elems[1].clone()
            }
            _ => panic!("expected {{match, [...]}}, got {:?}", r),
        };
        let ReprOwned::Cons(cap, _) = cap_list.into_repr_owned() else {
            panic!("expected non-empty capture list");
        };
        let mut got = String::new();
        let mut cur = cap;
        while let ReprOwned::Cons(h, tl) = cur.into_repr_owned() {
            match h.view() {
                ReprView::Int(n) => got.push(char::from_u32(n as u32).unwrap()),
                _ => panic!("capture charlist elem not int: {:?}", h),
            }
            cur = tl;
        }
        assert_eq!(got, "() -> {'tuple', 'here'}");
    }

    #[test]
    fn compile_with_caseless_option_matches_case_insensitive() {
        let opts = list(vec![atom("caseless")]);
        let r = bif_re_compile_2_inner(bin("hello"), opts).unwrap();
        let mp = match r.view() {
            ReprView::Tuple(elems) => elems[1].clone(),
            _ => panic!(),
        };
        let run = bif_re_run_2_inner(bin("HELLO"), mp).unwrap();
        match run.view() {
            ReprView::Tuple(elems) => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
            }
            _ => panic!("expected match, got {:?}", run),
        }
    }

    #[test]
    fn run_3_string_pattern_honours_caseless_option() {
        // OTP: re:run("HELLO", "hello", [caseless]) -> {match, [{0,5}]}.
        // Before the fix, Path B (raw string pattern) compiled flag-free and
        // returned `nomatch` -- the compile options in the run list were
        // dropped. The same options on `re:compile/2` already worked.
        let r =
            bif_re_run_3_inner(bin("HELLO"), bin("hello"), list(vec![atom("caseless")])).unwrap();
        let ReprView::Tuple(elems) = r.view() else {
            panic!("expected {{match, [...]}}, got {:?}", r);
        };
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match"),
            "caseless string pattern must match, got {:?}",
            r
        );
    }

    #[test]
    fn run_3_string_pattern_without_caseless_is_case_sensitive() {
        // Guard the negative direction: no `caseless` -> case-sensitive ->
        // nomatch, matching OTP.
        let r = bif_re_run_3_inner(bin("HELLO"), bin("hello"), Term::nil()).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "nomatch"),
            "without caseless the match must be case-sensitive, got {:?}",
            r
        );
    }

    #[test]
    fn run_returns_nomatch_when_pattern_absent() {
        let r = bif_re_run_2_inner(bin("abc"), bin("xyz")).unwrap();
        assert!(matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "nomatch"));
    }

    #[test]
    fn run_global_returns_match_list() {
        let r = bif_re_run_3_inner(
            bin("foo bar foo baz foo"),
            bin("foo"),
            list(vec![atom("global")]),
        )
        .unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
                // Three matches expected.
                let mut count = 0;
                let mut cur = elems[1].clone();
                while let ReprOwned::Cons(_cell_h, cell_t) = cur.into_repr_owned() {
                    count += 1;
                    cur = cell_t;
                }
                assert_eq!(count, 3);
            }
            _ => panic!("expected {{match, [...]}}, got {:?}", r),
        }
    }

    #[test]
    fn run_named_captures_returns_index_tuples() {
        let opts = list(vec![
            atom("global"),
            Term::tuple(vec![
                atom("capture"),
                list(vec![atom("head"), atom("tail")]),
            ]),
        ]);
        // Pattern with two named zero-width captures around a $word.
        let pattern = bin(r"(?<head>)\$[a-z]+(?<tail>)");
        let subject = bin("\n$time $msg\n");
        let r = bif_re_run_3_inner(subject, pattern, opts).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    #[test]
    fn re_import_5tuple_recompiles_from_source_and_matches() {
        // Build a synthetic re_exported_pattern carrying the source
        // "hello" + an empty options list. The header and encoded blob
        // bytes are placeholders -- DREAM ignores them (Rust regex is
        // RE2, not PCRE) and re-compiles via the OrigBin/OrigOpts pair.
        let exported = Term::tuple(vec![
            atom("re_exported_pattern"),
            bin("placeholder-header"),
            bin("hello"),
            Term::nil(),
            bin("placeholder-encoded-blob"),
        ]);
        let mp = bif_re_import_1_inner(exported).unwrap();
        assert_mp_shape(&mp);
        // Confirm the resource is a usable, real (matching) regex.
        let r = bif_re_run_2_inner(bin("say hello world"), mp).unwrap();
        match r.view() {
            ReprView::Tuple(elems) => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    #[test]
    fn re_import_respects_compile_options_in_4th_element() {
        // OrigOpts = [caseless] -- the re-compiled MP should match
        // case-insensitively.
        let exported = Term::tuple(vec![
            atom("re_exported_pattern"),
            bin("placeholder-header"),
            bin("hello"),
            list(vec![atom("caseless")]),
            bin("placeholder-encoded-blob"),
        ]);
        let mp = bif_re_import_1_inner(exported).unwrap();
        let r = bif_re_run_2_inner(bin("HELLO"), mp).unwrap();
        match r.view() {
            ReprView::Tuple(elems) => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    #[test]
    fn re_import_strips_export_option_inherited_from_elixir_escape() {
        // Elixir's Regex.__escape__/1 calls
        // `:re.compile(source, [:export] ++ opts)`, so the embedded
        // exported tuple's OrigOpts contains `:export`. Compile_inner
        // would reject it as unsupported -- re:import must drop it
        // before re-compiling.
        let exported = Term::tuple(vec![
            atom("re_exported_pattern"),
            bin("placeholder-header"),
            bin("hello"),
            list(vec![atom("export"), atom("caseless")]),
            bin("placeholder-encoded-blob"),
        ]);
        let mp = bif_re_import_1_inner(exported).expect("import must succeed despite :export");
        // The caseless option must still flow through.
        let r = bif_re_run_2_inner(bin("HELLO"), mp).unwrap();
        match r.view() {
            ReprView::Tuple(elems) => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    #[test]
    fn re_import_badarg_on_wrong_arity() {
        let bad = Term::tuple(vec![atom("re_exported_pattern"), bin("hello")]);
        assert!(bif_re_import_1_inner(bad).is_err());
    }

    #[test]
    fn re_import_badarg_on_wrong_head_atom() {
        let bad = Term::tuple(vec![
            atom("re_pattern"),
            bin("hdr"),
            bin("hello"),
            Term::nil(),
            bin("blob"),
        ]);
        assert!(bif_re_import_1_inner(bad).is_err());
    }

    #[test]
    fn re_compile_export_returns_re_exported_pattern_tuple() {
        // Elixir's `Regex.__escape__/1` calls
        // `:re.compile(source, [:export | opts])` at AST-escape time on
        // OTP 28.1+. Without the `:export` arm this returned `{error, badopt}`,
        // breaking EVERY `~r` sigil with a `MatchError` in `Regex.__escape__/1`.
        // The exportable shape mirrors OTP 29.0.5's 5-tuple
        // `{re_exported_pattern, HeaderBin, SourceBin, OrigOpts, EncodedBin}`.
        let result = bif_re_compile_2_inner(bin(r"\d+"), list(vec![atom("export")])).unwrap();
        let ReprView::Tuple(ok) = result.view() else {
            panic!("expected {{ok, _}}, got {:?}", result);
        };
        assert_eq!(ok.len(), 2);
        assert!(matches!(ok[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"));
        let ReprView::Tuple(exp) = ok[1].view() else {
            panic!("export payload must be a tuple, got {:?}", ok[1]);
        };
        assert_eq!(exp.len(), 5, "exported tuple is a 5-tuple");
        assert!(
            matches!(exp[0].view(), ReprView::Atom(a) if a.atom().as_str() == "re_exported_pattern")
        );
        // idx 2 carries the original source so `re:import/1` can recompile.
        assert_eq!(exp[2], bin(r"\d+"));
    }

    #[test]
    fn re_compile_export_round_trips_through_import() {
        // The full Elixir path: compile with `:export`, then re-materialise the
        // MP via `re:import/1`, then run. This is exactly what
        // `Regex.__escape__/1` + `Regex.__import_pattern__/1` do at module-load
        // and call time. The recompiled MP must be a usable matching regex.
        let exported = bif_re_compile_2_inner(bin(r"(\d+)"), list(vec![atom("export")])).unwrap();
        let ReprView::Tuple(ok) = exported.view() else {
            panic!("expected {{ok, _}}");
        };
        let mp = bif_re_import_1_inner(ok[1].clone()).expect("import of exported pattern");
        let r = bif_re_run_3_inner(
            bin("ab123cd"),
            mp,
            list(vec![Term::tuple(vec![
                atom("capture"),
                atom("all"),
                atom("list"),
            ])]),
        )
        .unwrap();
        let ReprView::Tuple(m) = r.view() else {
            panic!("expected {{match, _}}, got {:?}", r);
        };
        assert!(matches!(m[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match"));
    }

    #[test]
    fn re_compile_export_preserves_caseless_through_round_trip() {
        // `:export` must not swallow the other compile options: the exported
        // tuple records them in OrigOpts (idx 3) and `re:import/1` honours them.
        let exported =
            bif_re_compile_2_inner(bin("hello"), list(vec![atom("export"), atom("caseless")]))
                .unwrap();
        let ReprView::Tuple(ok) = exported.view() else {
            panic!("expected {{ok, _}}");
        };
        let mp = bif_re_import_1_inner(ok[1].clone()).expect("import of exported pattern");
        let r = bif_re_run_2_inner(bin("HELLO"), mp).unwrap();
        let ReprView::Tuple(m) = r.view() else {
            panic!("expected {{match, _}}, got {:?}", r);
        };
        assert!(matches!(m[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match"));
    }

    // -----------------------------------------------------------------------
    // Option coverage tests (newly-implemented options)
    // -----------------------------------------------------------------------

    fn compile_with_opts(pat: &str, opts: Vec<Term>) -> Term {
        let mp_result = bif_re_compile_2_inner(bin(pat), list(opts)).unwrap();
        match mp_result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
                ReprView::Atom(a) if a.atom().as_str() == "ok" => elems[1].clone(),
                _ => panic!("compile returned non-ok: {:?}", mp_result),
            },
            _ => panic!("unexpected compile result shape: {:?}", mp_result),
        }
    }

    fn matches(mp: Term, subject: &str) -> bool {
        let r = bif_re_run_2_inner(bin(subject), mp).unwrap();
        match r.view() {
            ReprView::Atom(a) if a.atom().as_str() == "nomatch" => false,
            ReprView::Tuple(_) => true,
            _ => panic!("unexpected run result: {:?}", r),
        }
    }

    // anchored: pattern must match at the very start of the subject.
    // OTP erl_bif_re.c line 447: `po->compile |= PCRE2_ANCHORED`.
    #[test]
    fn anchored_option_forces_start_of_string_match() {
        let mp = compile_with_opts("abc", vec![atom("anchored")]);
        // Match at start: ok.
        assert!(matches(mp.clone(), "abcdef"));
        // Match NOT at start: must fail with anchored.
        assert!(!matches(mp, "xyzabc"));
    }

    #[test]
    fn anchored_option_without_anchored_matches_anywhere() {
        // Sanity: without anchored the same pattern matches in the middle.
        let mp = compile_with_opts("abc", vec![]);
        assert!(matches(mp, "xyzabc"));
    }

    // no_auto_capture: unnamed `(` groups become non-capturing `(?:...)`.
    // OTP erl_bif_re.c line 495: `po->compile |= PCRE2_NO_AUTO_CAPTURE`.
    #[test]
    fn no_auto_capture_unnamed_group_is_non_capturing() {
        // With no_auto_capture the unnamed group is NOT a capture; only group 0
        // (the whole match) is returned via `{capture, all}`.
        let mp = compile_with_opts("(hello) (world)", vec![atom("no_auto_capture")]);
        let r = bif_re_run_3_inner(
            bin("hello world"),
            mp,
            list(vec![Term::tuple(vec![atom("capture"), atom("all")])]),
        )
        .unwrap();
        // Should be {match, [FullMatch]} -- exactly one entry (no sub-captures).
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
                let mut count = 0usize;
                let mut cur = elems[1].clone();
                while let ReprOwned::Cons(_cell_h, cell_t) = cur.into_repr_owned() {
                    count += 1;
                    cur = cell_t;
                }
                assert_eq!(count, 1, "expected exactly 1 capture (full match only)");
            }
            _ => panic!("expected {{match, [_]}}, got {:?}", r),
        }
    }

    #[test]
    fn no_auto_capture_named_groups_are_preserved() {
        // Named groups `(?P<name>...)` must survive no_auto_capture.
        let mp = compile_with_opts("(?P<word>[a-z]+)", vec![atom("no_auto_capture")]);
        let r = bif_re_run_3_inner(
            bin("hello"),
            mp,
            list(vec![Term::tuple(vec![
                atom("capture"),
                list(vec![atom("word")]),
            ])]),
        )
        .unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    // no_auto_capture must not mangle escaped parens or parens in char classes.
    #[test]
    fn no_auto_capture_ignores_escaped_parens_and_char_class_parens() {
        // `\(` is a literal paren -- must not be rewritten.
        // `[(]` is a char class containing `(` -- must not be rewritten.
        let mp = compile_with_opts(r"\([(]\)", vec![atom("no_auto_capture")]);
        // Pattern should match the literal string `(()`.
        // Actually: \( matches `(`, [(] matches `(`, \) matches `)` => matches `(()`.
        assert!(matches(mp.clone(), "(()"));
        assert!(!matches(mp, "abc"));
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

    // Integration: compile \Q(foo)\E with no_auto_capture -- must not error.
    // Before the fix this produced a broken pattern that regex::bytes::Regex would reject.
    #[test]
    fn no_auto_capture_q_e_compiles_without_error() {
        // A raw compile (not compile_with_opts which panics on error) so we can
        // inspect the result shape.
        let result =
            bif_re_compile_2_inner(bin(r"\Q(foo)\E"), list(vec![atom("no_auto_capture")])).unwrap();
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "expected ok tuple, got {:?}",
                    result
                );
            }
            _ => panic!("expected 2-tuple, got {:?}", result),
        }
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

    // [a-z\Q[\E] -- literal `[` inside char class via \Q quotation, followed by
    // closing `]`.  The \Q[\E span inside a class should still emit `\[` and not
    // advance the depth counter (we are already inside the class; `[` in a
    // quotation span is just a literal).
    #[test]
    fn no_auto_capture_q_e_bracket_inside_class_compiles() {
        // Pattern: `[a-z\Q[\E]` -- a class containing `a-z` and a literal `[`.
        // After rewrite the `\Q[\E` becomes `\[`, so the class is `[a-z\[]`.
        let mp = compile_with_opts(r"[a-z\Q[\E]", vec![atom("no_auto_capture")]);
        assert!(matches(mp.clone(), "a"));
        assert!(matches(mp.clone(), "["));
        assert!(!matches(mp, "1"));
    }

    // ungreedy: quantifiers match as few characters as possible.
    // OTP erl_bif_re.c line 503: `po->compile |= PCRE2_UNGREEDY`.
    #[test]
    fn ungreedy_quantifier_matches_minimal() {
        // Without ungreedy, `a.*b` on "aXbYb" captures "aXbYb" (greedy).
        // With ungreedy it captures "aXb" (lazy).
        let mp_greedy = compile_with_opts("a.*b", vec![]);
        let mp_ungreedy = compile_with_opts("a.*b", vec![atom("ungreedy")]);

        let run = |mp: Term, subj: &str| -> usize {
            let r = bif_re_run_3_inner(
                bin(subj),
                mp,
                list(vec![Term::tuple(vec![
                    atom("capture"),
                    atom("first"),
                    atom("binary"),
                ])]),
            )
            .unwrap();
            match r.view() {
                ReprView::Tuple(elems) if elems.len() == 2 => {
                    let cur = elems[1].clone();
                    if let ReprOwned::Cons(cell_h, _cell_t) = cur.into_repr_owned()
                        && let ReprView::Binary(b) = cell_h.view()
                    {
                        return b.len();
                    }
                    0
                }
                _ => 0,
            }
        };

        let greedy_len = run(mp_greedy, "aXbYb");
        let ungreedy_len = run(mp_ungreedy, "aXbYb");
        assert!(
            greedy_len > ungreedy_len,
            "greedy={greedy_len} ungreedy={ungreedy_len}: ungreedy should be shorter"
        );
    }

    // firstline: pattern must match before or at the first newline.
    // OTP erl_bif_re.c line 487: `po->compile |= PCRE2_FIRSTLINE`.
    #[test]
    fn firstline_matches_before_first_newline() {
        let mp = compile_with_opts("foo", vec![atom("firstline")]);
        // "foo\nbar" -- foo appears in the first line: match.
        assert!(matches(mp.clone(), "foo\nbar"));
        // "bar\nfoo" -- foo only appears after the first newline: no match.
        assert!(!matches(mp, "bar\nfoo"));
    }

    // multiline: `^` / `$` match at line boundaries.
    // OTP erl_bif_re.c line 491: `po->compile |= PCRE2_MULTILINE`.
    #[test]
    fn multiline_caret_matches_after_newline() {
        let mp = compile_with_opts("^bar", vec![atom("multiline")]);
        assert!(matches(mp.clone(), "foo\nbar\nbaz"));
        assert!(!matches(mp, "foobar"));
    }

    // dotall: `.` matches `\n`.
    // OTP erl_bif_re.c line 479: `po->compile |= PCRE2_DOTALL`.
    #[test]
    fn dotall_dot_matches_newline() {
        let mp_no = compile_with_opts("a.b", vec![]);
        let mp_yes = compile_with_opts("a.b", vec![atom("dotall")]);
        assert!(!matches(mp_no, "a\nb"));
        assert!(matches(mp_yes, "a\nb"));
    }

    // extended: whitespace and `#` comments are ignored in the pattern.
    // OTP erl_bif_re.c line 483: `po->compile |= PCRE2_EXTENDED`.
    #[test]
    fn extended_whitespace_and_comments_ignored() {
        // The pattern has literal spaces and a comment -- both should be
        // stripped when `extended` is set.
        let mp = compile_with_opts("hel # greeting\nlo", vec![atom("extended")]);
        assert!(matches(mp.clone(), "hello"));
        assert!(!matches(mp, "hel lo"));
    }

    // dupnames: PCRE2-only, accepted and discarded.
    // OTP erl_bif_re.c line 499: `po->compile |= PCRE2_DUPNAMES`.
    #[test]
    fn dupnames_option_is_accepted_without_error() {
        // Can't actually test the semantic effect (regex crate forbids duplicate
        // names), but the option must not cause `{error, badopt}`.
        let r = bif_re_compile_2_inner(bin("hello"), list(vec![atom("dupnames")])).unwrap();
        // Result is {ok, _} (not {error, badopt}).
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "expected ok, got {:?}",
                    r
                );
            }
            _ => panic!("expected 2-tuple, got {:?}", r),
        }
    }

    // -----------------------------------------------------------------------
    // re:replace/{3,4} tests
    // -----------------------------------------------------------------------

    /// Helper: extract the binary content from a binary Term.
    fn bin_content(t: &Term) -> Vec<u8> {
        match t.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => panic!("expected binary, got {:?}", t),
        }
    }

    /// Flatten an iodata Term (proper or improper-tail list of binaries/bytes,
    /// or a bare binary) to its bytes. Used to assert the `re:replace`
    /// default-`iodata` result's content independent of its cons structure.
    fn iodata_to_bytes(t: &Term) -> Vec<u8> {
        let mut buf = Vec::new();
        crate::stdlib::collect_iolist(t, &mut buf).expect("valid iodata");
        buf
    }

    // Basic replace: first match only (no `global`).
    // OTP stdlib/src/re.erl line 1286: replace(Subject, RE, Replacement).
    //
    // The DEFAULT return type is `iodata`, and OTP's `do_mlist`
    // (stdlib/src/re.erl:1533-1548) builds an UNFLATTENED improper iolist:
    // a prefix binary, the replacement binary, then the remaining-subject
    // tail as the improper-list cdr. Differential ground truth (OTP 29.0.5):
    //   re:replace("aabbcc","b+","X") -> [<<"aa">>,<<"X">>|<<"cc">>]
    #[test]
    fn replace_basic_first_match_only() {
        let r = bif_re_replace_3_inner(bin("aabbcc"), bin("b+"), bin("X")).unwrap();
        // Exact OTP cons structure: [<<"aa">>, <<"X">> | <<"cc">>].
        match r.view() {
            ReprView::Cons(h0, t0) => {
                assert_eq!(bin_content(h0), b"aa");
                match t0.view() {
                    ReprView::Cons(h1, t1) => {
                        assert_eq!(bin_content(h1), b"X");
                        // Improper tail: the remaining subject as a bare binary.
                        assert_eq!(bin_content(t1), b"cc");
                    }
                    other => panic!("expected [<<X>>|<<cc>>], got {:?}", other),
                }
            }
            other => panic!("expected unflattened iolist, got {:?}", other),
        }
        // ...and it flattens to the expected bytes.
        assert_eq!(iodata_to_bytes(&r), b"aaXcc");
    }

    // Replace with `global` replaces all matches.
    // OTP stdlib/src/re.erl line 1383: replace(Subject, RE, Replacement, [global]).
    #[test]
    fn replace_global_replaces_all_matches() {
        let opts = list(vec![
            atom("global"),
            Term::tuple(vec![atom("return"), atom("binary")]),
        ]);
        let r = bif_re_replace_4_inner(bin("aabbcc"), bin("[bc]"), bin("X"), opts).unwrap();
        assert_eq!(bin_content(&r), b"aaXXXX");
    }

    // Replace with backreference `\1` inserts capture group 1.
    // OTP stdlib/src/re.erl precomp_repl lines 1510-1512: `\\N` -> group N.
    #[test]
    fn replace_backreference_group_1() {
        // Pattern: `([a-z]+)` -- group 1 = the word.
        // Replacement: `[\1]` -- wraps the word in brackets.
        let opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let r = bif_re_replace_4_inner(bin("hello"), bin("([a-z]+)"), bin(r"[\1]"), opts).unwrap();
        assert_eq!(bin_content(&r), b"[hello]");
    }

    // Replace with `&` inserts the whole match.
    // OTP stdlib/src/re.erl precomp_repl line 1513: `$&` -> group 0.
    #[test]
    fn replace_ampersand_whole_match() {
        let opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let r = bif_re_replace_4_inner(bin("abcd"), bin("c"), bin("[&]"), opts).unwrap();
        // OTP docs example: re:replace("abcd","c","[&]",[{return,list}]) -> "ab[c]d"
        assert_eq!(bin_content(&r), b"ab[c]d");
    }

    // Escaped `\&` is a literal `&`, not a backreference.
    // OTP stdlib/src/re.erl precomp_repl line 1502: `\\X` where X < '1' -> literal X.
    #[test]
    fn replace_escaped_ampersand_is_literal() {
        let opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let r = bif_re_replace_4_inner(bin("abcd"), bin("c"), bin(r"[\&]"), opts).unwrap();
        // OTP docs example: re:replace("abcd","c","[\\&]",[{return,list}]) -> "ab[&]d"
        assert_eq!(bin_content(&r), b"ab[&]d");
    }

    // No match: subject returned unchanged.
    #[test]
    fn replace_no_match_returns_subject_unchanged() {
        let opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let r = bif_re_replace_4_inner(bin("hello"), bin("xyz"), bin("ZZZ"), opts).unwrap();
        assert_eq!(bin_content(&r), b"hello");
    }

    // -----------------------------------------------------------------------
    // re:split/{2,3} tests
    // -----------------------------------------------------------------------

    /// Collect a list Term into a Vec of byte strings.
    fn collect_binaries(list_term: &Term) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut cur = list_term.clone();
        loop {
            match cur.into_repr_owned() {
                ReprOwned::Nil => break,
                ReprOwned::Cons(cell_h, cell_t) => {
                    let (head, tail) = (cell_h, cell_t);
                    match head.view() {
                        ReprView::Binary(b) => out.push(b.to_vec()),
                        _ => panic!("expected binary element, got {:?}", head),
                    }
                    cur = tail;
                }
                other => panic!("expected list, got {:?}", Term::from_repr_owned(other)),
            }
        }
        out
    }

    // Basic split on a pattern.
    // OTP stdlib/src/re.erl line 914: split(Subject, RE).
    #[test]
    fn split_basic_on_whitespace() {
        let opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let r = bif_re_split_3_inner(bin("foo bar baz"), bin(r"\s+"), opts).unwrap();
        let parts = collect_binaries(&r);
        assert_eq!(
            parts,
            vec![b"foo".to_vec(), b"bar".to_vec(), b"baz".to_vec()]
        );
    }

    // Split with {parts, 2} produces at most 2 parts.
    // OTP stdlib/src/re.erl process_split_params line 1460: {parts, N} -> limit N-1 splits.
    #[test]
    fn split_with_parts_limit() {
        let opts = list(vec![
            Term::tuple(vec![atom("return"), atom("binary")]),
            Term::tuple(vec![atom("parts"), Term::int(2)]),
        ]);
        let r = bif_re_split_3_inner(bin("Erlang"), bin("[lg]"), opts).unwrap();
        let parts = collect_binaries(&r);
        // OTP docs: re:split("Erlang","[lg]",[{return,list},{parts,2}]) -> ["Er","ang"]
        // First separator at 'l' (index 2): "Er" | "ang" (remainder). 2 parts total.
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], b"Er");
        assert_eq!(parts[1], b"ang");
    }

    // Split with `trim` drops trailing empty strings.
    // OTP stdlib/src/re.erl process_split_params line 1456: trim -> strip trailing empties.
    #[test]
    fn split_trim_removes_trailing_empties() {
        // "a,,b,," split on "," gives ["a", "", "b", "", ""] without trim.
        // With trim the trailing empties are dropped: ["a", "", "b"].
        let opts_trim = list(vec![
            Term::tuple(vec![atom("return"), atom("binary")]),
            atom("trim"),
        ]);
        let r = bif_re_split_3_inner(bin("a,,b,,"), bin(","), opts_trim).unwrap();
        let parts = collect_binaries(&r);
        assert_eq!(parts, vec![b"a".to_vec(), b"".to_vec(), b"b".to_vec()]);
    }

    // Split with no matches returns the whole subject as a single part.
    #[test]
    fn split_no_match_returns_whole_subject() {
        let opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let r = bif_re_split_3_inner(bin("hello"), bin("xyz"), opts).unwrap();
        let parts = collect_binaries(&r);
        assert_eq!(parts, vec![b"hello".to_vec()]);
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

    /// OTP's ANSI_REGEXP (from `kernel/src/prim_tty.erl`) must compile.
    /// This is the pattern blocking `dreamvm erl` Phase 3 smoke.
    #[test]
    fn compile_otp_ansi_regexp_succeeds() {
        // ANSI_REGEXP bytes from prim_tty.erl line 146, with CSI bytes
        // 194,155 spliced into the alternation and BEL (\x07) preserved.
        let mut pat: Vec<u8> = Vec::new();
        pat.extend_from_slice(b"^[\x1b");
        pat.push(194);
        pat.push(155);
        pat.extend_from_slice(
            b"][[\\]()#;?]*(?:(?:(?:(?:;[-a-zA-Z\\d/#&.:=?%@~_]+)*|\
              [a-zA-Z\\d]+(?:;[-a-zA-Z\\d/#&.:=?%@~_]*)*)?\x07)|\
              (?:(?:\\d{1,4}(?:;\\d{0,4})*)?[\\dA-PR-TZcf-nq-uy=><~]))",
        );
        let opts = list(vec![atom("unicode")]);
        let r = bif_re_compile_2_inner(Term::binary(pat), opts).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "expected {{ok, MP}}, got {:?}",
                    r
                );
                assert_mp_shape(&elems[1]);
            }
            _ => panic!("expected {{ok, MP}}, got {:?}", r),
        }
    }

    /// ANSI_REGEXP-shape pattern actually matches an ANSI CSI sequence
    /// when compiled via the translator.
    #[test]
    fn run_translated_ansi_regexp_matches_csi_sequence() {
        // Simplified ANSI CSI: `\e[31m` (red FG). The class `[[\]()#;?]*`
        // is the PCRE-quirk piece we must translate.
        let pat = bin("^\x1b\\[[[\\]()#;?]*\\d{1,4}m");
        let mp_result = bif_re_compile_1_inner(pat).unwrap();
        let mp = match mp_result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected {{ok, MP}}, got {:?}", mp_result),
        };
        let r = bif_re_run_2_inner(bin("\x1b[31mhello"), mp).unwrap();
        // {match, [...]} or `match` on success; assert it's not `nomatch`.
        let is_match = matches!(r.view(), ReprView::Tuple(es) if matches!(es[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match"))
            || matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "match");
        assert!(is_match, "expected match, got {:?}", r);
    }

    /// Raw-pattern path (`re:run/2` with a binary pattern) also routes
    /// through the translator.
    #[test]
    fn run_raw_pattern_pcre_class_quirks_match() {
        // Subject contains `[` literal; pattern is the PCRE shape `[[\]]`.
        let r = bif_re_run_2_inner(bin("a[b"), bin("[[\\]]")).unwrap();
        let is_match = matches!(r.view(), ReprView::Tuple(es) if matches!(es[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match"))
            || matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "match");
        assert!(is_match, "expected match, got {:?}", r);
    }

    // -----------------------------------------------------------------------
    // re:internal_run/4 tests
    // -----------------------------------------------------------------------
    //
    // OTP source: lib/stdlib/src/re.erl line 850 (NIF stub); grun2/3 at
    // line 1817 calls it as `re:internal_run(Subject, RE, [{offset,X}|Opts], First)`
    // where First is `true` for the initial call and `false` for continuations.
    //
    // Signature: internal_run(Subject, RE, Options, FirstCall :: boolean())
    // Return shape: same as re:run/3.
    //
    // OTP probe (OTP 29.0.5):
    //   re:run("aaab", MP, [global])  -> {match,[[{0,4},{0,3}]]}
    //   re:run("xyz",  MP, [global])  -> nomatch
    // internal_run with Options=[] is equivalent to re:run/2.

    #[test]
    fn internal_run_4_basic_match_first_call_true() {
        // OTP probe: re:internal_run("aaab", MP, [], true) equivalent to re:run("aaab", MP)
        let compile_result = bif_re_compile_1_inner(bin("(a+)b")).unwrap();
        let mp = match compile_result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("compile failed"),
        };
        let r = bif_re_internal_run_4_inner(bin("aaab"), mp, Term::nil(), atom("true")).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    #[test]
    fn internal_run_4_nomatch_first_call_false() {
        let compile_result = bif_re_compile_1_inner(bin("(a+)b")).unwrap();
        let mp = match compile_result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("compile failed"),
        };
        let r = bif_re_internal_run_4_inner(bin("xyz"), mp, Term::nil(), atom("false")).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "nomatch"),
            "expected nomatch, got {:?}",
            r
        );
    }

    #[test]
    fn internal_run_4_with_global_option_returns_all_matches() {
        // OTP probe: re:run("aaabaaab", "(a+)b", [global]) -> {match,[[{0,4},{0,3}],[{4,4},{4,3}]]}
        let compile_result = bif_re_compile_1_inner(bin("(a+)b")).unwrap();
        let mp = match compile_result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("compile failed"),
        };
        let opts = list(vec![atom("global")]);
        let r = bif_re_internal_run_4_inner(bin("aaabaaab"), mp, opts, atom("true")).unwrap();
        match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match")
                );
                // Two matches.
                let mut count = 0;
                let mut cur = elems[1].clone();
                while let ReprOwned::Cons(_cell_h, cell_t) = cur.into_repr_owned() {
                    count += 1;
                    cur = cell_t;
                }
                assert_eq!(count, 2, "expected 2 global matches");
            }
            _ => panic!("expected {{match, _}}, got {:?}", r),
        }
    }

    // -----------------------------------------------------------------------
    // Differential fixes vs OTP 29.0.5 (empirical, golden output hardcoded).
    // Each golden was captured via `mise exec -- erl -noshell -eval`.
    // -----------------------------------------------------------------------

    /// #1 `re:run` `{offset, N}` on the SINGLE-match path. OTP starts the
    /// search N bytes in and reports ABSOLUTE offsets. Ground truth (29.0.5):
    ///   re:run("abcabc","bc",[{offset,3}]) -> {match,[{4,2}]}  (2nd "bc")
    ///   re:run("abcabc","bc",[{offset,0}]) -> {match,[{1,2}]}  (1st, unchanged)
    ///   re:run("abcabc","bc",[{offset,6}]) -> nomatch          (offset == end)
    ///   re:run("abcabc","bc",[{offset,3},global]) -> {match,[[{4,2}]]}
    #[test]
    fn run_offset_single_match_reports_absolute_offset_matches_otp() {
        // {offset,3}: skip the first "bc", find the second at absolute byte 4.
        let opts = list(vec![Term::tuple(vec![atom("offset"), Term::int(3)])]);
        assert_match_span(
            &bif_re_run_3_inner(bin("abcabc"), bin("bc"), opts).unwrap(),
            &[(4, 2)],
        );

        // {offset,0}: unchanged from the no-offset behaviour (first "bc").
        let opts0 = list(vec![Term::tuple(vec![atom("offset"), Term::int(0)])]);
        assert_match_span(
            &bif_re_run_3_inner(bin("abcabc"), bin("bc"), opts0).unwrap(),
            &[(1, 2)],
        );

        // {offset,6}: offset == subject length -> empty search -> nomatch.
        let opts_end = list(vec![Term::tuple(vec![atom("offset"), Term::int(6)])]);
        let r_end = bif_re_run_3_inner(bin("abcabc"), bin("bc"), opts_end).unwrap();
        assert!(
            matches!(r_end.view(), ReprView::Atom(a) if a.atom().as_str() == "nomatch"),
            "offset past end must be nomatch, got {:?}",
            r_end
        );

        // {offset,3} + global: the global path honours offset too -> {match,[[{4,2}]]}.
        let opts_g = list(vec![
            Term::tuple(vec![atom("offset"), Term::int(3)]),
            atom("global"),
        ]);
        let r_g = bif_re_run_3_inner(bin("abcabc"), bin("bc"), opts_g).unwrap();
        let cap_list = match r_g.view() {
            ReprView::Tuple(elems)
                if elems.len() == 2
                    && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match") =>
            {
                elems[1].clone()
            }
            _ => panic!("expected {{match, [...]}}, got {:?}", r_g),
        };
        // Exactly one capture-list `[{4,2}]`.
        let ReprOwned::Cons(first, rest) = cap_list.into_repr_owned() else {
            panic!("expected a non-empty global match list");
        };
        assert!(
            matches!(rest.view(), ReprView::Nil),
            "expected exactly one match"
        );
        assert_match_span(&Term::tuple(vec![atom("match"), first]), &[(4, 2)]);
    }

    /// #2 `re:split` inserts every capturing group's matched text between the
    /// separated parts (OTP `do_split`/`dig_subpatterns`, re.erl:1224-1255).
    /// Ground truth (29.0.5, `{return,list}`):
    ///   re:split("a1b","([0-9])")        -> ["a","1","b"]
    ///   re:split("a1b","([0-9])(b)")     -> ["a","1","b",[]]   (trailing empty remainder)
    ///   re:split("a1b","([0-9])|(x)")    -> ["a","1",[],"b"]   (unmatched group -> [])
    ///   re:split("a1b","(?:[0-9])")      -> ["a","b"]          (non-capturing adds nothing)
    /// And `{return,binary}` yields the same parts as binaries.
    #[test]
    fn split_inserts_capture_groups_matches_otp() {
        // Collect a `{return,list}` split result as a Vec of charlist byte-strings
        // (an unmatched group is `[]` -> empty Vec).
        let collect_charlists = |list_term: &Term| -> Vec<Vec<u8>> {
            let mut out = Vec::new();
            let mut cur = list_term.clone();
            while let ReprOwned::Cons(head, tail) = cur.into_repr_owned() {
                let mut part = Vec::new();
                let mut inner = head;
                while let ReprOwned::Cons(c, t) = inner.into_repr_owned() {
                    match c.view() {
                        ReprView::Int(n) => part.push(n as u8),
                        _ => panic!("charlist elem not int: {:?}", c),
                    }
                    inner = t;
                }
                out.push(part);
                cur = tail;
            }
            out
        };

        let list_opts = || list(vec![Term::tuple(vec![atom("return"), atom("list")])]);

        // 1 group: the captured "1" is inserted between "a" and "b".
        let r = bif_re_split_3_inner(bin("a1b"), bin("([0-9])"), list_opts()).unwrap();
        assert_eq!(
            collect_charlists(&r),
            vec![b"a".to_vec(), b"1".to_vec(), b"b".to_vec()]
        );

        // 2 groups: both captured texts inserted; trailing empty remainder kept.
        let r2 = bif_re_split_3_inner(bin("a1b"), bin("([0-9])(b)"), list_opts()).unwrap();
        assert_eq!(
            collect_charlists(&r2),
            vec![b"a".to_vec(), b"1".to_vec(), b"b".to_vec(), b"".to_vec()]
        );

        // Unmatched group -> empty list element.
        let r3 = bif_re_split_3_inner(bin("a1b"), bin("([0-9])|(x)"), list_opts()).unwrap();
        assert_eq!(
            collect_charlists(&r3),
            vec![b"a".to_vec(), b"1".to_vec(), b"".to_vec(), b"b".to_vec()]
        );

        // Non-capturing group adds nothing.
        let r4 = bif_re_split_3_inner(bin("a1b"), bin("(?:[0-9])"), list_opts()).unwrap();
        assert_eq!(collect_charlists(&r4), vec![b"a".to_vec(), b"b".to_vec()]);

        // {return,binary} yields the same parts as binaries.
        let bin_opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let rb = bif_re_split_3_inner(bin("a1b"), bin("([0-9])"), bin_opts).unwrap();
        assert_eq!(
            collect_binaries(&rb),
            vec![b"a".to_vec(), b"1".to_vec(), b"b".to_vec()]
        );
    }

    /// #3 A CHARLIST subject under `[unicode]` reports CODEPOINT-aware BYTE
    /// offsets (the charlist is UTF-8-encoded). Ground truth (29.0.5):
    ///   re:run("aéb","b",[unicode])  -> {match,[{3,1}]}  (é = 2 UTF-8 bytes)
    ///   re:run("a€b","b",[unicode])  -> {match,[{4,1}]}  (€ = 3 UTF-8 bytes)
    ///   re:run("aéb","b",[])         -> {match,[{2,1}]}  (latin1: é = 1 byte)
    #[test]
    fn run_charlist_unicode_reports_utf8_byte_offsets_matches_otp() {
        // Charlist "aéb" = [$a, 233, $b]. With [unicode] é -> 2 bytes, so "b"
        // is at absolute byte offset 3.
        let cl_e = list(vec![
            Term::int(b'a' as i64),
            Term::int(233),
            Term::int(b'b' as i64),
        ]);
        let uni = list(vec![atom("unicode")]);
        assert_match_span(&bif_re_run_3_inner(cl_e, bin("b"), uni).unwrap(), &[(3, 1)]);

        // Charlist "a€b" = [$a, 0x20AC, $b]. € -> 3 UTF-8 bytes, "b" at byte 4.
        let cl_euro = list(vec![
            Term::int(b'a' as i64),
            Term::int(0x20AC),
            Term::int(b'b' as i64),
        ]);
        let uni2 = list(vec![atom("unicode")]);
        assert_match_span(
            &bif_re_run_3_inner(cl_euro, bin("b"), uni2).unwrap(),
            &[(4, 1)],
        );

        // WITHOUT unicode, the charlist is latin1 bytes: é = 1 byte, "b" at 2.
        let cl_e_latin1 = list(vec![
            Term::int(b'a' as i64),
            Term::int(233),
            Term::int(b'b' as i64),
        ]);
        assert_match_span(
            &bif_re_run_3_inner(cl_e_latin1, bin("b"), Term::nil()).unwrap(),
            &[(2, 1)],
        );
    }

    /// #4 `re:replace/3` default (`iodata`) return builds OTP's UNFLATTENED
    /// improper iolist, not a flat binary. Ground truth (29.0.5):
    ///   re:replace("abc","b","X")  -> [<<"a">>,<<"X">>|<<"c">>]
    ///   re:replace("abc","a","X")  -> [<<"X">>|<<"bc">>]   (no empty prefix)
    /// And the `{return,binary}` / `{return,list}` paths flatten correctly.
    #[test]
    fn replace_default_iodata_builds_unflattened_iolist_matches_otp() {
        // [<<"a">>, <<"X">> | <<"c">>]
        let r = bif_re_replace_3_inner(bin("abc"), bin("b"), bin("X")).unwrap();
        match r.view() {
            ReprView::Cons(h0, t0) => {
                assert_eq!(bin_content(h0), b"a");
                match t0.view() {
                    ReprView::Cons(h1, t1) => {
                        assert_eq!(bin_content(h1), b"X");
                        assert_eq!(bin_content(t1), b"c");
                    }
                    other => panic!("expected [<<X>>|<<c>>], got {:?}", other),
                }
            }
            other => panic!("expected unflattened iolist, got {:?}", other),
        }
        assert_eq!(iodata_to_bytes(&r), b"aXc");

        // Match at start: no empty prefix element -> [<<"X">> | <<"bc">>].
        let r2 = bif_re_replace_3_inner(bin("abc"), bin("a"), bin("X")).unwrap();
        match r2.view() {
            ReprView::Cons(h0, t0) => {
                assert_eq!(bin_content(h0), b"X");
                assert_eq!(bin_content(t0), b"bc");
            }
            other => panic!("expected [<<X>>|<<bc>>], got {:?}", other),
        }
        assert_eq!(iodata_to_bytes(&r2), b"Xbc");

        // {return,binary} flattens to <<"aXc">>.
        let bin_opts = list(vec![Term::tuple(vec![atom("return"), atom("binary")])]);
        let rb = bif_re_replace_4_inner(bin("abc"), bin("b"), bin("X"), bin_opts).unwrap();
        assert_eq!(bin_content(&rb), b"aXc");

        // {return,list} flattens to the charlist "aXc".
        let list_opts = list(vec![Term::tuple(vec![atom("return"), atom("list")])]);
        let rl = bif_re_replace_4_inner(bin("abc"), bin("b"), bin("X"), list_opts).unwrap();
        let mut chars = Vec::new();
        let mut cur = rl;
        while let ReprOwned::Cons(c, t) = cur.into_repr_owned() {
            match c.view() {
                ReprView::Int(n) => chars.push(n as u8),
                _ => panic!("charlist elem not int: {:?}", c),
            }
            cur = t;
        }
        assert_eq!(chars, b"aXc");
    }

    // =======================================================================
    // Advanced PCRE surface -- differential vs OTP 29.0.5 (mise-pinned).
    // Each test cites the exact `re:run`/`re:replace` probed on C BEAM.
    // =======================================================================

    /// Run `re:run/3` and return the `{capture, ..., list}` results as a
    /// `Vec<String>` (one per capture), or `None` for `nomatch`. The bare
    /// `match` atom (`{capture, none}`) maps to `Some(vec![])`.
    fn run_list_captures(subject: &str, pattern: &str, opts: Vec<Term>) -> Option<Vec<String>> {
        let r = bif_re_run_3_inner(bin(subject), bin(pattern), list(opts)).unwrap();
        match r.view() {
            ReprView::Atom(a) if a.atom().as_str() == "nomatch" => None,
            ReprView::Atom(a) if a.atom().as_str() == "match" => Some(vec![]),
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let mut out = Vec::new();
                let mut cur = elems[1].clone();
                while let ReprOwned::Cons(h, tl) = cur.into_repr_owned() {
                    let mut s = String::new();
                    let mut inner = h.clone();
                    while let ReprOwned::Cons(c, t) = inner.into_repr_owned() {
                        if let ReprView::Int(n) = c.view() {
                            s.push(char::from_u32(n as u32).unwrap());
                        }
                        inner = t;
                    }
                    out.push(s);
                    cur = tl;
                }
                Some(out)
            }
            other => panic!("unexpected run result: {:?}", other),
        }
    }

    fn cap_list_first() -> Term {
        Term::tuple(vec![atom("capture"), atom("first"), atom("list")])
    }
    fn cap_binary_first() -> Term {
        Term::tuple(vec![atom("capture"), atom("first"), atom("binary")])
    }

    fn run_binary_first(subject: &str, pattern: &str, opts: Vec<Term>) -> Option<Vec<u8>> {
        let mut all = opts;
        all.push(cap_binary_first());
        let r = bif_re_run_3_inner(bin(subject), bin(pattern), list(all)).unwrap();
        match r.view() {
            ReprView::Atom(a) if a.atom().as_str() == "nomatch" => None,
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match elems[1].clone().into_repr_owned() {
                    ReprOwned::Cons(h, _) => Some(bin_content(&h)),
                    _ => panic!("expected non-empty capture list"),
                }
            }
            other => panic!("unexpected run result: {:?}", other),
        }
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
    fn backref_k_brace_numeric_is_rejected_like_otp() {
        // PCRE rejects a NUMERIC `\k{N}` (only `\g{N}` is numeric); OTP RAISES
        // `error:badarg` (probed OTP 29.0.5: `re:run("abcabc","(abc)\\k{1}",
        // [...])` -> `error:badarg`). DREAM's run path raises `badarg` on a
        // genuinely bad inline pattern too (it does not silently match, nor
        // degrade to `nomatch`, where OTP errors).
        let err = bif_re_run_3_inner(
            bin("abcabc"),
            bin(r"(abc)\k{1}"),
            list(vec![cap_list_first()]),
        )
        .expect_err("a numeric \\k{N} is a bad pattern -- must raise");
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "expected badarg, got {:?}",
            err.value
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

    // -- {capture, all_names} -------------------------------------------------
    // OTP returns ONLY the named groups, in SORTED name order (the order
    // re:inspect/2 namelist reports). Ground truth (OTP 29.0.5):
    //   re:run("ab","(?<x>a)(?<y>b)",[{capture,all_names,list}]) -> {match,["a","b"]}
    //   re:run("12","(?<z>1)(?<a>2)",[{capture,all_names,list}]) -> {match,["2","1"]}
    //   re:run("ab","(a)(b)",[{capture,all_names,list}]) -> match  (no named groups)

    #[test]
    fn capture_all_names_returns_named_groups_only() {
        assert_eq!(
            run_list_captures(
                "ab",
                r"(?<x>a)(?<y>b)",
                vec![Term::tuple(vec![
                    atom("capture"),
                    atom("all_names"),
                    atom("list")
                ])]
            ),
            Some(vec!["a".to_string(), "b".to_string()])
        );
    }

    #[test]
    fn capture_all_names_is_sorted_by_name_not_declaration() {
        // z declared first, a second; OTP returns them in name order (a, z),
        // so the captures are ["2","1"] (a captured "2", z captured "1").
        assert_eq!(
            run_list_captures(
                "12",
                r"(?<z>1)(?<a>2)",
                vec![Term::tuple(vec![
                    atom("capture"),
                    atom("all_names"),
                    atom("list")
                ])]
            ),
            Some(vec!["2".to_string(), "1".to_string()])
        );
    }

    #[test]
    fn capture_all_names_no_named_groups_is_bare_match() {
        // No named groups -> OTP returns the bare `match` atom.
        let r = bif_re_run_3_inner(
            bin("ab"),
            bin(r"(a)(b)"),
            list(vec![Term::tuple(vec![
                atom("capture"),
                atom("all_names"),
                atom("list"),
            ])]),
        )
        .unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "match"),
            "expected bare `match`, got {:?}",
            r
        );
    }

    // -- notempty -------------------------------------------------------------
    // PCRE2_NOTEMPTY: an empty whole-match is rejected; the engine scans on
    // for the first NON-empty match. Ground truth (OTP 29.0.5):
    //   re:run("abc","x*",[notempty]) -> nomatch  (only empties available)
    //   re:run("baa","a*",[notempty]) -> {match,[{1,2}]}  (skips empty at 0)
    //   re:run("  ab","\\s*",[notempty]) -> {match,[{0,2}]}

    fn run_index_first(subject: &str, pattern: &str, opts: Vec<Term>) -> Option<(i64, i64)> {
        let mut all = opts;
        all.push(Term::tuple(vec![
            atom("capture"),
            atom("first"),
            atom("index"),
        ]));
        let r = bif_re_run_3_inner(bin(subject), bin(pattern), list(all)).unwrap();
        match r.view() {
            ReprView::Atom(a) if a.atom().as_str() == "nomatch" => None,
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match elems[1].clone().into_repr_owned() {
                    ReprOwned::Cons(h, _) => match h.view() {
                        ReprView::Tuple(span) if span.len() == 2 => {
                            let s = if let ReprView::Int(n) = span[0].view() {
                                n
                            } else {
                                panic!()
                            };
                            let l = if let ReprView::Int(n) = span[1].view() {
                                n
                            } else {
                                panic!()
                            };
                            Some((s, l))
                        }
                        _ => panic!("expected {{Start,Length}}"),
                    },
                    _ => panic!("expected non-empty capture list"),
                }
            }
            other => panic!("unexpected run result: {:?}", other),
        }
    }

    #[test]
    fn notempty_rejects_only_empty_match() {
        assert_eq!(run_index_first("abc", "x*", vec![atom("notempty")]), None);
    }

    #[test]
    fn notempty_skips_empty_and_finds_later_nonempty() {
        // "baa" / a* : empty at 0 rejected, finds "aa" at offset 1.
        assert_eq!(
            run_index_first("baa", "a*", vec![atom("notempty")]),
            Some((1, 2))
        );
        // "  ab" / \s* : the two leading spaces are a non-empty match at 0.
        assert_eq!(
            run_index_first("  ab", r"\s*", vec![atom("notempty")]),
            Some((0, 2))
        );
    }

    #[test]
    fn notempty_global_skips_empties_between_matches() {
        // re:run("a,b,","[^,]*",[notempty,global,{capture,first,index}])
        //   -> {match,[[{0,1}],[{2,1}]]}
        let r = bif_re_run_3_inner(
            bin("a,b,"),
            bin("[^,]*"),
            list(vec![
                atom("notempty"),
                atom("global"),
                Term::tuple(vec![atom("capture"), atom("first"), atom("index")]),
            ]),
        )
        .unwrap();
        // Collect the [{S,L}] entries.
        let mut spans: Vec<(i64, i64)> = Vec::new();
        let mut cur = match r.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected {{match, _}}, got {:?}", r),
        };
        while let ReprOwned::Cons(entry, tl) = cur.into_repr_owned() {
            // entry is itself a one-element list [{S,L}].
            if let ReprOwned::Cons(span, _) = entry.into_repr_owned()
                && let ReprView::Tuple(t) = span.view()
                && let (ReprView::Int(s), ReprView::Int(l)) = (t[0].view(), t[1].view())
            {
                spans.push((s, l));
            }
            cur = tl;
        }
        assert_eq!(spans, vec![(0, 1), (2, 1)]);
    }

    #[test]
    fn without_notempty_empty_match_is_kept() {
        // Guard the negative direction: no `notempty` -> the empty match at 0
        // is returned (OTP: re:run("abc","x*",[]) -> {match,[{0,0}]}).
        assert_eq!(run_index_first("abc", "x*", vec![]), Some((0, 0)));
    }

    // -- ASCII-default \w \d \s (no ucp) --------------------------------------
    // OTP/PCRE2 keep \w \d \s ASCII-only by DEFAULT, even under `unicode`;
    // only `ucp` widens them. Ground truth (OTP 29.0.5):
    //   re:run("café","\\w+",[unicode,{cap,first,binary}]) -> {match,[<<"caf">>]}
    //   re:run("café","\\w+",[unicode,ucp,...])            -> {match,[<<"café">>]}
    //   re:run("１２３","\\d+",[unicode,...])                -> nomatch
    //   re:run("１２３","\\d+",[unicode,ucp,...])            -> {match,[<<...>>]}

    #[test]
    fn unicode_w_is_ascii_only_without_ucp() {
        assert_eq!(
            run_binary_first("café", r"\w+", vec![atom("unicode")]),
            Some(b"caf".to_vec())
        );
    }

    #[test]
    fn unicode_w_is_unicode_with_ucp() {
        assert_eq!(
            run_binary_first("café", r"\w+", vec![atom("unicode"), atom("ucp")]),
            Some("café".as_bytes().to_vec())
        );
    }

    #[test]
    fn unicode_d_rejects_fullwidth_digits_without_ucp() {
        // Fullwidth digits are NOT ASCII \d -> nomatch.
        assert_eq!(
            run_binary_first("１２３", r"\d+", vec![atom("unicode")]),
            None
        );
    }

    #[test]
    fn unicode_d_accepts_fullwidth_digits_with_ucp() {
        assert_eq!(
            run_binary_first("１２３", r"\d+", vec![atom("unicode"), atom("ucp")]),
            Some("１２３".as_bytes().to_vec())
        );
    }

    #[test]
    fn ascii_w_in_character_class_without_ucp() {
        // re:run("café_9","[\\w]+",[unicode,...]) -> {match,[<<"caf">>]}
        assert_eq!(
            run_binary_first("café_9", r"[\w]+", vec![atom("unicode")]),
            Some(b"caf".to_vec())
        );
    }

    #[test]
    fn ascii_d_mixed_in_character_class() {
        // re:run("a1b2","[\\dx]+",[unicode,...]) -> {match,[<<"1">>]}
        assert_eq!(
            run_binary_first("a1b2", r"[\dx]+", vec![atom("unicode")]),
            Some(b"1".to_vec())
        );
    }

    #[test]
    fn negated_w_standalone_is_ascii() {
        // re:run("a!b","\\W",[unicode,...]) -> {match,[<<"!">>]}  ('a' is ASCII \w)
        assert_eq!(
            run_binary_first("a!b", r"\W", vec![atom("unicode")]),
            Some(b"!".to_vec())
        );
    }

    #[test]
    fn ascii_s_set_matches_vt_and_ff() {
        // OTP's \s includes VT (0x0b) and FF (0x0c). Subjects with those bytes
        // between 'a' and 'b' must match "a\sb".
        for ws in [b'\t', b'\n', 0x0b, 0x0c, b'\r', b' '] {
            let subj = Term::binary(vec![b'a', ws, b'b']);
            let r = bif_re_run_3_inner(subj, bin(r"a\sb"), list(vec![cap_binary_first()])).unwrap();
            assert!(
                matches!(r.view(), ReprView::Tuple(_)),
                "byte 0x{ws:02x} should be ASCII \\s"
            );
        }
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

    // -- \p{...} property classes still work (NOT ASCII-fied) -----------------

    #[test]
    fn unicode_property_classes_still_match() {
        // \p{L} and \p{Greek} are explicit property escapes -- never ASCII-fied.
        assert_eq!(
            run_binary_first("héllo", r"\p{L}+", vec![atom("unicode")]),
            Some("héllo".as_bytes().to_vec())
        );
        assert_eq!(
            run_binary_first("αβγ", r"\p{Greek}+", vec![atom("unicode")]),
            Some("αβγ".as_bytes().to_vec())
        );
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

    /// `re:run(Subject, "(?<x>a)|(?<x>b)", [dupnames, {capture,[x],list}])`,
    /// flattened to the single captured string.
    fn dupnames_capture(subject: &str) -> String {
        let opts = list(vec![
            atom("dupnames"),
            Term::tuple(vec![atom("capture"), list(vec![atom("x")]), atom("list")]),
        ]);
        let r = bif_re_run_3_inner(bin(subject), bin(r"(?<x>a)|(?<x>b)"), opts).unwrap();
        let cap_list = match r.view() {
            ReprView::Tuple(elems)
                if elems.len() == 2
                    && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "match") =>
            {
                elems[1].clone()
            }
            _ => panic!("expected {{match, [...]}}, got {r:?}"),
        };
        let ReprOwned::Cons(cap, _) = cap_list.into_repr_owned() else {
            panic!("expected a non-empty capture list, got {r:?}");
        };
        let mut got = String::new();
        let mut cur = cap;
        while let ReprOwned::Cons(head, tail) = cur.into_repr_owned() {
            match head.view() {
                ReprView::Int(n) => got.push(char::from_u32(n as u32).expect("charlist codepoint")),
                other => panic!("capture charlist element is not an integer: {other:?}"),
            }
            cur = tail;
        }
        got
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

    // -- PCRE feature boundary: honest error on silent-mismatch features ------
    //
    // OTP's PCRE2 supports whole-pattern recursion `(?R)`; the `fancy-regex`
    // engine PARSES `(?R)` but does not recurse, so a balanced-paren pattern
    // matches the WRONG span (a silent wrong answer -- the worst case). DREAM
    // must instead raise an HONEST compile error. Probed OTP 29.0.5:
    // `re:run("(a(b)c)","\\((?:[^()]|(?R))*\\)")` -> `{match,[{0,7}]}`;
    // raw fancy-regex yields `{2,3}` (the inner `(b)`).

    /// `(?R)` recursion: `re:compile` returns `{error, {Reason, Pos}}` -- the
    /// OTP `re:compile` error shape (charlist message + integer position).
    ///
    /// Default-path (fancy-regex) behaviour only: the `c-pcre2` feature CLOSES
    /// this gap (libpcre2 compiles and matches `(?R)` exactly like OTP), so the
    /// honest-rejection assertion applies only when the feature is off.
    #[cfg(not(feature = "c-pcre2"))]
    #[test]
    fn recursion_paren_r_is_honest_compile_error() {
        let r = bif_re_compile_1_inner(bin(r"\((?:[^()]|(?R))*\)")).unwrap();
        let reason = match r.view() {
            ReprView::Tuple(e) if e.len() == 2 && is_error(&e[0]) => e[1].clone(),
            _ => panic!("expected {{error, _}} for (?R) recursion, got {:?}", r),
        };
        // Reason is the OTP-shaped {Charlist, Position} 2-tuple.
        match reason.view() {
            ReprView::Tuple(parts) if parts.len() == 2 => {
                assert!(
                    matches!(parts[0].view(), ReprView::Cons(_, _)),
                    "reason message must be a non-empty charlist, got {:?}",
                    parts[0]
                );
                assert!(
                    matches!(parts[1].view(), ReprView::Int(_)),
                    "reason position must be an integer, got {:?}",
                    parts[1]
                );
            }
            _ => panic!("expected {{Charlist, Pos}} reason, got {:?}", reason),
        }
    }

    /// The bare `(?R)` form is rejected too (offset 0). Default-path only; the
    /// `c-pcre2` feature compiles it via libpcre2 (see the note above).
    #[cfg(not(feature = "c-pcre2"))]
    #[test]
    fn recursion_bare_r_is_honest_compile_error() {
        let r = bif_re_compile_1_inner(bin(r"(?R)")).unwrap();
        assert!(
            matches!(r.view(), ReprView::Tuple(e) if e.len() == 2 && is_error(&e[0])),
            "bare (?R) must be {{error, _}}, got {:?}",
            r
        );
    }

    /// On the run path a `(?R)` pattern raises `badarg`, never a plausible
    /// `nomatch` or a `{match, _}` with the wrong span.
    ///
    /// Default-path only: with `c-pcre2` the run yields the CORRECT
    /// `{match, [{0,7}]}` (verified against OTP in the `re_c_pcre2_differential`
    /// integration test), so the rejection guard applies only off.
    #[cfg(not(feature = "c-pcre2"))]
    #[test]
    fn recursion_run_is_badarg_not_a_plausible_wrong_result() {
        let err = bif_re_run_2_inner(bin("(a(b)c)"), bin(r"\((?:[^()]|(?R))*\)"))
            .expect_err("unsupported inline recursion must raise");
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "(?R) run must raise badarg, got {:?}",
            err.value,
        );
    }

    /// A `(?R)` appearing as literal text INSIDE a character class is not a
    /// recursion group and must still compile (it is `(`, `?`, `R`, `)` chars).
    #[test]
    fn literal_paren_r_in_class_still_compiles() {
        let r = bif_re_compile_1_inner(bin(r"[(?R)]")).unwrap();
        assert!(
            matches!(r.view(), ReprView::Tuple(e) if e.len() == 2
                && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok")),
            "[(?R)] (literal class) must compile, got {:?}",
            r
        );
    }

    /// A `(?R)` that is QUOTED with `\Q...\E` is literal text, not recursion,
    /// so the honest-error guard must NOT false-reject it (probed OTP 29.0.5:
    /// `re:run("(?R)","\\Q(?R)\\E")` -> `{match,[{0,4}]}`). The rejection runs
    /// after `translate_quote_blocks`, so the quoted `(?R)` is already escaped
    /// literals by the time the guard sees it.
    #[test]
    fn quoted_recursion_compiles_and_is_literal() {
        let r = bif_re_compile_1_inner(bin(r"\Q(?R)\E")).unwrap();
        assert!(
            matches!(r.view(), ReprView::Tuple(e) if e.len() == 2
                && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok")),
            "quoted \\Q(?R)\\E must compile (literal text), got {:?}",
            r
        );
    }

    /// The `prim_tty:ANSI_REGEXP` `[[\]()#;?]*` shape must still compile -- the
    /// POSIX-class carve-out in `translate_pcre_quirks` must not regress the
    /// generic literal-`[`-in-class escaping. (kernel/src/prim_tty.erl:146)
    #[test]
    fn prim_tty_ansi_regexp_still_compiles() {
        let r = bif_re_compile_1_inner(bin(r"[[\]()#;?]*")).unwrap();
        assert!(
            matches!(r.view(), ReprView::Tuple(e) if e.len() == 2
                && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok")),
            "prim_tty ANSI_REGEXP must compile, got {:?}",
            r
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

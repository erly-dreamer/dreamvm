//! The `re` BIFs over `erly-pcre2` (pure-Rust, resumable PCRE2 10.47).
//!
//! The option mapping, the argument checks and their order, the hand-offs to
//! `re:ucompile/2`, `re:urun/3`, and `re:grun/3`, and the shape of every result
//! follow `erl_bif_re.c` in Erlang/OTP, so the Erlang half of `re` runs
//! unchanged on top of them.
//!
//! Execution runs Slice 0 inline against the calling process's remaining
//! reduction budget and cooperatively yields via [`CoreYieldingBif`] when a
//! match (UTF-8 validation, start-scan, or backtracking) outruns the slice,
//! keeping the process interruptible by `exit(Pid, kill)` and sandbox fuel
//! limits. Validated UTF-8 spans are cached lock-free on the immutable
//! [`TrackedBinBox`] so subsequent `re:grun/3` calls skip re-validation with
//! zero copies.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use dreamvm_core_bif::registry::{CoreBifEnv, set_error_cause};
use dreamvm_core_bif::term_ops::{AlignedBytes, MAX_BINARY_BYTES, MAX_CONTAINER_LEN};
use dreamvm_core_bif::yielding::{
    CoreYieldStep, CoreYieldingBif, ExcClass, TrapMfa, raise_cold_raw, trap_to, yield_core_bif,
};
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifErr, BifRet, BifVal, SandboxSurface};
use dreamvm_core_heap::bigint::from_i64;
use dreamvm_core_heap::binary::{extract_otp_bitstring_raw, try_alloc_binary_raw};
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::quota::{has_active_isolate_quota, with_current_isolate_quota};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec, TrackedBinBox};
use dreamvm_core_word::{AtomTable, RawWord, SMALL_MAX, SMALL_MIN};
use erly_pcre2::{
    Bsr, Captures, Code, CompileError, CompileOptions, DEFAULT_HEAP_LIMIT_KIB, Limits, MatchError,
    MatchOptions, MatchState, Newline, Step,
};

use crate::core_bifs::flatten_iodata_ref;

/// Matcher work units billed per BEAM reduction (matches OTP's `LOOP_FACTOR = 16`).
const WORK_UNITS_PER_REDUCTION: u32 = 16;

/// Magic prefix of `erly-pcre2`'s safe validated binary IR (`Code::to_bytes`).
const ERLYRE01_MAGIC: &[u8; 8] = b"ERLYRE01";

// ============================================================================
// Compiled patterns & per-VM cache
// ============================================================================

/// What a pattern is compiled from: the compiled code is a function of these.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Pattern {
    pub(crate) source: Arc<[u8]>,
    pub(crate) options: CompileOptions,
    pub(crate) newline: Option<Newline>,
    pub(crate) bsr: Option<Bsr>,
}

/// A compiled pattern with what it was compiled from, which a boot snapshot
/// stores in place of the compiled code.
#[derive(Debug)]
pub(crate) struct Program {
    pub(crate) pattern: Pattern,
    pub(crate) code: Code,
}

impl Program {
    /// Approximate owned memory of this compiled pattern in bytes, reported to
    /// `SharedColdResourceTable` and bounded by [`RegexProgramCache`].
    #[inline]
    pub(crate) fn byte_size(&self) -> usize {
        self.pattern
            .source
            .len()
            .saturating_add(self.code.byte_size())
    }
}

/// The resource behind the last element of a `{re_pattern, _, _, _, _}` tuple.
pub(crate) struct CoreRegexRes {
    pub(crate) program: Arc<Program>,
}

/// Patterns one cache generation holds on a trusted VM before it is retired.
const TRUSTED_CACHE_GEN_PATTERNS: usize = 256;
/// Source plus compiled bytes one cache generation holds on a trusted VM.
const TRUSTED_CACHE_GEN_BYTES: usize = 2 * 1024 * 1024;
/// Maximum source size cached on a trusted VM.
const TRUSTED_CACHE_MAX_SOURCE_BYTES: usize = 64 * 1024;

/// Tighter per-generation bounds used under restricted sandboxes / isolate quotas.
const SANDBOX_CACHE_GEN_PATTERNS: usize = 32;
const SANDBOX_CACHE_GEN_BYTES: usize = 256 * 1024;
const SANDBOX_CACHE_MAX_SOURCE_BYTES: usize = 16 * 1024;

/// Two-generation bounded cache of recently compiled patterns, owned per VM.
///
/// A new pattern goes into the young generation. When that reaches
/// `max_gen_patterns` or `max_gen_bytes`, it becomes the old generation and
/// the previous old generation is dropped; a hit in the old generation
/// promotes back to young. No global static cache is shared across VMs.
#[derive(Debug)]
pub(crate) struct RegexProgramCache {
    max_gen_patterns: usize,
    max_gen_bytes: usize,
    max_source_bytes: usize,
    inner: Mutex<CacheGenerations>,
}

#[derive(Debug, Default)]
struct CacheGenerations {
    young: HashMap<Pattern, Arc<Program>>,
    old: HashMap<Pattern, Arc<Program>>,
    young_bytes: usize,
}

impl Default for RegexProgramCache {
    fn default() -> Self {
        Self::trusted()
    }
}

impl RegexProgramCache {
    /// Creates a cache with trusted-node bounds (`256` patterns / `2 MiB` per generation).
    pub(crate) fn trusted() -> Self {
        Self::with_limits(
            TRUSTED_CACHE_GEN_PATTERNS,
            TRUSTED_CACHE_GEN_BYTES,
            TRUSTED_CACHE_MAX_SOURCE_BYTES,
        )
    }

    /// Creates a cache with tighter sandbox bounds (`32` patterns / `256 KiB` per generation).
    pub(crate) fn sandboxed() -> Self {
        Self::with_limits(
            SANDBOX_CACHE_GEN_PATTERNS,
            SANDBOX_CACHE_GEN_BYTES,
            SANDBOX_CACHE_MAX_SOURCE_BYTES,
        )
    }

    /// Creates a cache with explicit per-generation bounds.
    pub(crate) fn with_limits(
        max_gen_patterns: usize,
        max_gen_bytes: usize,
        max_source_bytes: usize,
    ) -> Self {
        Self {
            max_gen_patterns: max_gen_patterns.max(1),
            max_gen_bytes: max_gen_bytes.max(1024),
            max_source_bytes,
            inner: Mutex::new(CacheGenerations::default()),
        }
    }

    /// Chooses trusted or sandbox bounds based on the active sandbox surface and quota state.
    fn for_env(env: &CoreBifEnv<'_, '_, '_>) -> Self {
        if env.meta.sandbox_surface != SandboxSurface::TrustedNode || has_active_isolate_quota() {
            Self::sandboxed()
        } else {
            Self::trusted()
        }
    }

    fn get(&self, pattern: &Pattern) -> Option<Arc<Program>> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(program) = guard.young.get(pattern) {
            return Some(Arc::clone(program));
        }
        let program = guard.old.remove(pattern)?;
        self.insert_locked(&mut guard, Arc::clone(&program));
        Some(program)
    }

    fn insert(&self, program: Arc<Program>) {
        if program.pattern.source.len() > self.max_source_bytes {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        self.insert_locked(&mut guard, program);
    }

    fn insert_locked(&self, guard: &mut CacheGenerations, program: Arc<Program>) {
        let bytes = program.byte_size();
        if bytes > self.max_gen_bytes {
            return;
        }
        if guard.young.len() >= self.max_gen_patterns
            || guard.young_bytes.saturating_add(bytes) > self.max_gen_bytes
        {
            guard.old = std::mem::take(&mut guard.young);
            guard.young_bytes = 0;
        }
        if guard
            .young
            .insert(program.pattern.clone(), program)
            .is_none()
        {
            guard.young_bytes = guard.young_bytes.saturating_add(bytes);
        }
    }
}

/// Resolves the active VM's [`RegexProgramCache`] from `env.meta.regex_cache`.
///
/// Borrows the per-VM `OnceLock` slot owned by `CodeServerShared`, initializing
/// it lazily on first use with zero per-call `Arc` refcount traffic. Returns
/// `None` when no VM cache slot is attached (never falls back to a global static).
fn cache_for_env<'vm>(env: &CoreBifEnv<'_, '_, 'vm>) -> Option<&'vm RegexProgramCache> {
    let slot = env.meta.regex_cache?;
    let any = slot.get_or_init(|| Arc::new(RegexProgramCache::for_env(env)));
    any.downcast_ref::<RegexProgramCache>()
}

/// Checks whether the active isolate memory quota admits `bytes`.
fn check_isolate_quota(bytes: usize) -> Result<(), BifErr> {
    if !has_active_isolate_quota() {
        return Ok(());
    }
    let ok = with_current_isolate_quota(|acct| {
        if acct.would_fit_total_bytes(bytes) {
            true
        } else {
            acct.record_total_bytes_refusal(bytes, acct.total_live_bytes());
            false
        }
    })
    .unwrap_or(true);
    if ok { Ok(()) } else { Err(BifErr::SystemLimit) }
}

/// Clamps `Limits::heap_limit_kib` against the active isolate's remaining memory budget.
fn apply_isolate_match_limits(limits: &mut Limits) -> Result<(), BifErr> {
    if !has_active_isolate_quota() {
        return Ok(());
    }
    let remaining = with_current_isolate_quota(|acct| {
        let rem = acct.remaining_total_bytes();
        if rem < 1024 {
            acct.record_total_bytes_refusal(1024, acct.total_live_bytes());
            None
        } else {
            Some(rem)
        }
    })
    .flatten();
    let Some(remaining) = remaining else {
        return Err(BifErr::SystemLimit);
    };
    let max_kib = (remaining / 1024).min(u32::MAX as usize) as u32;
    let cur = limits.heap_limit_kib.unwrap_or(DEFAULT_HEAP_LIMIT_KIB);
    limits.heap_limit_kib = Some(cur.min(max_kib));
    Ok(())
}

/// Compiles `pattern` against an optional per-VM `cache`, respecting active isolate quotas.
enum CompileOutcome {
    Ok(Arc<Program>),
    Compile(CompileError),
    SystemLimit,
}

impl Program {
    fn compile_uncached(pattern: Pattern) -> Result<Arc<Self>, CompileError> {
        let code = Code::compile(
            &pattern.source,
            pattern.options,
            pattern.newline.unwrap_or_default(),
            pattern.bsr.unwrap_or_default(),
        )?;
        Ok(Arc::new(Self { pattern, code }))
    }

    /// Compiles `pattern`, consulting the per-VM `cache` when available. A failed
    /// compilation is never cached.
    fn compile_with_cache(pattern: Pattern, cache: Option<&RegexProgramCache>) -> CompileOutcome {
        let cacheable = cache.is_some_and(|c| pattern.source.len() <= c.max_source_bytes);
        if cacheable
            && let Some(cache) = cache
            && let Some(program) = cache.get(&pattern)
        {
            return CompileOutcome::Ok(program);
        }

        let pre_estimate = pattern.source.len().saturating_mul(4).max(256);
        if check_isolate_quota(pre_estimate).is_err() {
            return CompileOutcome::SystemLimit;
        }

        let program = match Self::compile_uncached(pattern) {
            Ok(program) => program,
            Err(error) => return CompileOutcome::Compile(error),
        };

        if check_isolate_quota(program.byte_size()).is_err() {
            return CompileOutcome::SystemLimit;
        }

        if cacheable && let Some(cache) = cache {
            cache.insert(Arc::clone(&program));
        }
        CompileOutcome::Ok(program)
    }
}

/// `[options: u32 LE, newline, bsr, source...]`: what a boot snapshot stores
/// for a compiled pattern. A zero newline or bsr byte is "not set".
pub(crate) fn encode_boot_spec(program: &Program) -> Vec<u8> {
    let pattern = &program.pattern;
    let mut out = Vec::with_capacity(6 + pattern.source.len());
    out.extend_from_slice(&pattern.options.bits().to_le_bytes());
    out.push(match pattern.newline {
        None => 0,
        Some(Newline::Cr) => 1,
        Some(Newline::Lf) => 2,
        Some(Newline::CrLf) => 3,
        Some(Newline::Any) => 4,
        Some(Newline::AnyCrLf) => 5,
        Some(Newline::Nul) => 6,
    });
    out.push(match pattern.bsr {
        None => 0,
        Some(Bsr::Unicode) => 1,
        Some(Bsr::AnyCrLf) => 2,
    });
    out.extend_from_slice(&pattern.source);
    out
}

/// Recompiles the pattern [`encode_boot_spec`] described.
pub(crate) fn decode_boot_spec(spec: &[u8]) -> Option<Arc<Program>> {
    let [o0, o1, o2, o3, newline, bsr, source @ ..] = spec else {
        return None;
    };
    let newline = match newline {
        0 => None,
        1 => Some(Newline::Cr),
        2 => Some(Newline::Lf),
        3 => Some(Newline::CrLf),
        4 => Some(Newline::Any),
        5 => Some(Newline::AnyCrLf),
        6 => Some(Newline::Nul),
        _ => return None,
    };
    let bsr = match bsr {
        0 => None,
        1 => Some(Bsr::Unicode),
        2 => Some(Bsr::AnyCrLf),
        _ => return None,
    };
    Program::compile_uncached(Pattern {
        source: source.into(),
        options: CompileOptions::from_bits(u32::from_le_bytes([*o0, *o1, *o2, *o3]))?,
        newline,
        bsr,
    })
    .ok()
}

// ============================================================================
// Options
// ============================================================================

/// An option list as `parse_options` in `erl_bif_re.c` reads it.
#[derive(Default)]
struct Options {
    compile: CompileOptions,
    newline: Option<Newline>,
    bsr: Option<Bsr>,
    exec: MatchOptions,
    /// An option only `re:compile/2` takes was given.
    compile_only: bool,
    /// An option only `re:run/3` takes was given.
    run_only: bool,
    unicode: bool,
    global: bool,
    report_errors: bool,
    export: bool,
    offset: usize,
    /// The values and the type of the last `capture` option, unchecked.
    capture: Option<(RawWord, RawWord)>,
    limits: Limits,
}

impl Options {
    fn pattern(&self, source: &[u8]) -> Pattern {
        Pattern {
            source: source.into(),
            options: self.compile,
            newline: self.newline,
            bsr: self.bsr,
        }
    }
}

/// A non-negative C `int`, as `term_to_int` accepts for offsets and limits.
fn as_c_int(term: RawWord) -> Option<u32> {
    let value = term.as_small()?;
    (0..=i64::from(i32::MAX))
        .contains(&value)
        .then_some(value as u32)
}

fn parse_options(env: &CoreBifEnv<'_, '_, '_>, list: RawWord) -> Option<Options> {
    let mut options = Options::default();
    let mut rest = list;
    while let Some((item, tail)) = env.as_cons(rest) {
        rest = tail;
        if let Some(elements) = env.tuple_elements(item) {
            let key = elements.first().and_then(|&key| env.atom_str(key));
            match (key.as_deref(), elements) {
                (Some("capture"), &[_, values, kind]) => {
                    options.capture = Some((values, kind));
                    options.run_only = true;
                }
                (Some("capture"), &[_, values]) => {
                    let index = RawWord::atom(env.meta.atoms.intern("index"));
                    options.capture = Some((values, index));
                    options.run_only = true;
                }
                (Some("offset"), &[_, value]) => {
                    options.offset = as_c_int(value)? as usize;
                    options.run_only = true;
                }
                (Some("match_limit"), &[_, value]) => {
                    options.limits.match_limit = Some(as_c_int(value)?);
                    options.run_only = true;
                }
                (Some("match_limit_recursion"), &[_, value]) => {
                    options.limits.depth_limit = Some(as_c_int(value)?);
                    options.run_only = true;
                }
                (Some("newline"), &[_, value]) => {
                    options.newline = Some(match env.atom_str(value)?.as_str() {
                        "cr" => Newline::Cr,
                        "crlf" => Newline::CrLf,
                        "lf" => Newline::Lf,
                        "nul" => Newline::Nul,
                        "anycrlf" => Newline::AnyCrLf,
                        "any" => Newline::Any,
                        _ => return None,
                    });
                }
                _ => return None,
            }
            continue;
        }
        let compile_option = match env.atom_str(item)?.as_str() {
            "anchored" => {
                options.compile = options.compile.union(CompileOptions::ANCHORED);
                options.exec = options.exec.union(MatchOptions::ANCHORED);
                continue;
            }
            "notempty" => {
                options.exec = options.exec.union(MatchOptions::NOTEMPTY);
                options.run_only = true;
                continue;
            }
            "notempty_atstart" => {
                options.exec = options.exec.union(MatchOptions::NOTEMPTY_ATSTART);
                options.run_only = true;
                continue;
            }
            "notbol" => {
                options.exec = options.exec.union(MatchOptions::NOTBOL);
                options.run_only = true;
                continue;
            }
            "noteol" => {
                options.exec = options.exec.union(MatchOptions::NOTEOL);
                options.run_only = true;
                continue;
            }
            "report_errors" => {
                options.report_errors = true;
                options.run_only = true;
                continue;
            }
            "global" => {
                options.global = true;
                options.run_only = true;
                continue;
            }
            "bsr_anycrlf" => {
                options.bsr = Some(Bsr::AnyCrLf);
                continue;
            }
            "bsr_unicode" => {
                options.bsr = Some(Bsr::Unicode);
                continue;
            }
            "export" => {
                options.export = true;
                CompileOptions::EMPTY
            }
            "unicode" => {
                options.unicode = true;
                CompileOptions::UTF
            }
            "no_start_optimize" => CompileOptions::NO_START_OPTIMIZE,
            "caseless" => CompileOptions::CASELESS,
            "dollar_endonly" => CompileOptions::DOLLAR_ENDONLY,
            "dotall" => CompileOptions::DOTALL,
            "extended" => CompileOptions::EXTENDED,
            "firstline" => CompileOptions::FIRSTLINE,
            "multiline" => CompileOptions::MULTILINE,
            "no_auto_capture" => CompileOptions::NO_AUTO_CAPTURE,
            "dupnames" => CompileOptions::DUPNAMES,
            "ungreedy" => CompileOptions::UNGREEDY,
            "ucp" => CompileOptions::UCP,
            "never_utf" => CompileOptions::NEVER_UTF,
            _ => return None,
        };
        options.compile = options.compile.union(compile_option);
        options.compile_only = true;
    }
    rest.is_nil().then_some(options)
}

// ============================================================================
// Capture selection
// ============================================================================

/// How a captured substring is returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReturnType {
    Index,
    Binary,
    List,
}

/// Which groups `re:run/3` returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Wanted {
    /// Only whether the subject matched.
    None,
    /// Every group up to the last one that took part in the match.
    All,
    /// The same without the whole match.
    AllButFirst,
    /// One result per entry: a group number, `-1` for a name the pattern does
    /// not have, or `-N` followed by the `N` numbers of the groups that share
    /// a name, of which the first that took part in the match is returned.
    Listed(Vec<i32>),
}

/// `PCRE2_ERROR_NOUNIQUESUBSTRING`: what a lookup by name answers for a name
/// several groups share in a pattern compiled without `dupnames` (one that
/// set `(?J)` itself). Erlang/OTP stores the code in the group list, where it
/// reads as fifty groups sharing the name, and so does this.
const NAME_NOT_UNIQUE: i32 = -50;

/// The bytes of a name up to its first NUL, as the C string PCRE2 compares.
fn c_name(name: &[u8]) -> &[u8] {
    let end = name
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(name.len());
    &name[..end]
}

/// Appends what selects the group or groups called `name`.
pub(crate) fn push_named(code: &Code, name: &[u8], listed: &mut Vec<i32>) {
    let name = c_name(name);
    let groups: Vec<i32> = code
        .names()
        .iter()
        .filter(|&(entry, _)| entry.as_bytes() == name)
        .map(|(_, group)| group as i32)
        .collect();
    match groups.as_slice() {
        [] => listed.push(-1),
        [group] => listed.push(*group),
        _ if code.options().contains(CompileOptions::DUPNAMES) => {
            listed.push(-(groups.len() as i32));
            listed.extend(groups);
        }
        _ => listed.push(NAME_NOT_UNIQUE),
    }
}

/// The names of the pattern in name-table order. A name several groups share
/// appears once when the pattern was compiled with `dupnames` and once per
/// group when the pattern set `(?J)` itself, as on Erlang/OTP.
pub(crate) fn name_list(code: &Code) -> Vec<&[u8]> {
    let mut names: Vec<&[u8]> = code
        .names()
        .iter()
        .map(|(name, _)| name.as_bytes())
        .collect();
    if code.options().contains(CompileOptions::DUPNAMES) {
        names.dedup();
    }
    names
}

/// `{capture, all_names, _}`.
pub(crate) fn all_names(code: &Code) -> Wanted {
    if code.names().is_empty() {
        return Wanted::None;
    }
    let mut listed = Vec::new();
    if code.options().contains(CompileOptions::DUPNAMES) {
        for name in name_list(code) {
            push_named(code, name, &mut listed);
        }
    } else {
        listed.extend(code.names().iter().map(|(_, group)| group as i32));
    }
    Wanted::Listed(listed)
}

/// Highest participating capture group index + 1 (matches PCRE2's `rc`).
#[inline]
fn active_capture_count(captures: &Captures<'_>) -> usize {
    captures
        .as_slice()
        .iter()
        .rposition(Option::is_some)
        .map_or(0, |idx| idx + 1)
}

/// The span of each wanted group, `None` for one that took no part in the
/// match. Not called for [`Wanted::None`].
pub(crate) fn select(wanted: &Wanted, captures: &Captures<'_>) -> Vec<Option<(usize, usize)>> {
    let count = active_capture_count(captures);
    let group = |number: i32| {
        usize::try_from(number)
            .ok()
            .and_then(|number| captures.get(number))
    };
    match wanted {
        Wanted::None => Vec::new(),
        Wanted::All => (0..count).map(|n| captures.get(n)).collect(),
        Wanted::AllButFirst => (1..count).map(|n| captures.get(n)).collect(),
        Wanted::Listed(listed) => {
            let mut spans = Vec::with_capacity(listed.len());
            let mut at = 0;
            while at < listed.len() {
                let mut number = listed[at];
                if number < -1 {
                    let end = at + number.unsigned_abs() as usize + 1;
                    let shared = &listed[at + 1..end.min(listed.len())];
                    if let Some(&set) = shared.iter().find(|&&number| group(number).is_some()) {
                        number = set;
                    }
                    at = end - 1;
                }
                spans.push(group(number));
                at += 1;
            }
            spans
        }
    }
}

/// Checks a `capture` option against the compiled pattern (`build_capture`).
fn build_capture(
    env: &mut CoreBifEnv<'_, '_, '_>,
    values: RawWord,
    kind: RawWord,
    code: &Code,
) -> Option<(Wanted, ReturnType)> {
    let kind = match env.atom_str(kind)?.as_str() {
        "index" => ReturnType::Index,
        "list" => ReturnType::List,
        "binary" => ReturnType::Binary,
        _ => return None,
    };
    if values.is_nil() {
        return Some((Wanted::None, kind));
    }
    if let Some(keyword) = env.atom_str(values) {
        let wanted = match keyword.as_str() {
            "all" => Wanted::All,
            "none" => Wanted::None,
            "all_but_first" => Wanted::AllButFirst,
            "first" => Wanted::Listed(vec![0]),
            "all_names" => all_names(code),
            _ => return None,
        };
        return Some((wanted, kind));
    }
    let mut listed = Vec::new();
    let mut rest = values;
    let _ = env.as_cons(rest)?;
    while let Some((value, tail)) = env.as_cons(rest) {
        rest = tail;
        if let Some(number) = as_c_int(value) {
            listed.push(number as i32);
        } else if let Some(name) = env.atom_str(value) {
            push_named(code, name.as_bytes(), &mut listed);
        } else if env.bit_size(value).is_some() || env.as_cons(value).is_some() {
            let name = flatten_iodata_ref(env, value)?;
            push_named(code, &name, &mut listed);
        } else {
            return None;
        }
    }
    rest.is_nil().then_some((Wanted::Listed(listed), kind))
}

// ============================================================================
// Terms
// ============================================================================

fn badarg<'call>() -> BifRet<'call> {
    BifRet::err(BifErr::BadArg)
}

/// `badarg` whose `error_info` says the options are what was wrong.
fn badopt<'call>() -> BifRet<'call> {
    set_error_cause("badopt");
    BifRet::err(BifErr::BadArg)
}

#[inline]
fn atom_word(atoms: &AtomTable, name: &str) -> RawWord {
    RawWord::atom(atoms.intern(name))
}

#[inline]
fn alloc_i64_ctx(ctx: &mut BifCtx<'_>, value: i64) -> RawWord {
    if (SMALL_MIN..=SMALL_MAX).contains(&value) {
        RawWord::small(value)
    } else {
        from_i64(&mut ctx.heap, value)
    }
}

#[inline]
fn alloc_bytes_ctx(ctx: &mut BifCtx<'_>, data: &[u8]) -> Result<RawWord, BifErr> {
    if data.len() > MAX_BINARY_BYTES {
        return Err(BifErr::SystemLimit);
    }
    try_alloc_binary_raw(&mut ctx.heap, data).map_err(|_| BifErr::SystemLimit)
}

#[inline]
fn alloc_proper_list_ctx(ctx: &mut BifCtx<'_>, elems: &[RawWord]) -> Result<RawWord, BifErr> {
    if elems.len() > MAX_CONTAINER_LEN {
        return Err(BifErr::SystemLimit);
    }
    let mut acc = RawWord::nil();
    for &elem in elems.iter().rev() {
        acc = ctx.heap.alloc_cons(elem, acc);
    }
    Ok(acc)
}

fn is_bitstring(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> bool {
    env.bit_size(term).is_some()
}

/// The bytes of a binary or of iodata; `None` for anything else.
fn iodata_bytes(env: &mut CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<Vec<u8>> {
    match env.as_aligned_bytes(term) {
        Some(bytes) => Some(bytes.into_vec()),
        None => flatten_iodata_ref(env, term),
    }
}

/// `{re_pattern, Groups, Unicode, UseCrLf, Program}`.
fn build_mp(
    env: &mut CoreBifEnv<'_, '_, '_>,
    program: Arc<Program>,
    unicode: bool,
) -> Result<RawWord, BifErr> {
    let groups = env.alloc_i64(i64::from(program.code.capture_count()));
    let use_crlf = matches!(
        program.code.newline(),
        Newline::Any | Newline::CrLf | Newline::AnyCrLf
    );
    let tag = atom_word(env.meta.atoms, "re_pattern");
    let backing_bytes = program.byte_size();
    let resource = env.alloc_resource_sized(CoreRegexRes { program }, backing_bytes);
    env.alloc_tuple(&[
        tag,
        groups,
        RawWord::small(i64::from(unicode)),
        RawWord::small(i64::from(use_crlf)),
        resource,
    ])
}

/// The parts of a `{re_pattern, Groups, Unicode, UseCrLf, Program}` tuple.
fn read_mp(env: &CoreBifEnv<'_, '_, '_>, term: RawWord) -> Option<(Arc<Program>, i64, bool)> {
    let &[tag, groups, unicode, use_crlf, resource] = env.tuple_elements(term)? else {
        return None;
    };
    if !env.is_atom_str(tag, "re_pattern") {
        return None;
    }
    let groups = groups.as_small()?;
    let unicode = unicode.as_small()?;
    use_crlf.as_small()?;
    let program = env.with_resource::<CoreRegexRes, _>(resource, |res| Arc::clone(&res.program))?;
    Some((program, groups, unicode != 0))
}

/// `{Message, Offset}` for a pattern that did not compile.
fn compile_error_term(
    env: &mut CoreBifEnv<'_, '_, '_>,
    error: &CompileError,
) -> Result<RawWord, BifErr> {
    let message = env.alloc_charlist(&error.message)?;
    let offset = env.alloc_i64(i64::try_from(error.offset).unwrap_or(i64::MAX));
    Ok(env.ctx.heap.alloc_tuple2(message, offset))
}

// ============================================================================
// re:version/0, re:compile/1,2, re:import/1, re:inspect/2
// ============================================================================

pub(crate) fn impl_re_version_0<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    env.ret_bytes(erly_pcre2::version().as_bytes())
}

/// The encode version of serialized programs in `{re_exported_pattern, ...}`.
const EXPORT_SERIALIZED: u8 = 1;

/// `re_compile` in `erl_bif_re.c`. An import answers the bare pattern and
/// `badarg` for a source that does not compile.
fn compile<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    source: RawWord,
    options_term: RawWord,
    is_import: bool,
) -> BifRet<'call> {
    let Some(options) = parse_options(env, options_term).filter(|options| !options.run_only) else {
        return badopt();
    };
    if options.unicode && !is_bitstring(env, source) {
        return trap_to("re", "ucompile", &[source, options_term]);
    }
    let Some(bytes) = iodata_bytes(env, source) else {
        return badarg();
    };
    let cache = cache_for_env(env);
    let program = match Program::compile_with_cache(options.pattern(&bytes), cache) {
        CompileOutcome::Ok(program) => program,
        CompileOutcome::SystemLimit => return BifRet::err(BifErr::SystemLimit),
        CompileOutcome::Compile(_) if is_import => return badarg(),
        CompileOutcome::Compile(error) => {
            return match compile_error_term(env, &error) {
                Ok(reason) => env.ret_error_tuple(reason),
                Err(error) => BifRet::err(error),
            };
        }
    };
    let result = if options.export && !is_import {
        export_term(
            env,
            source,
            &bytes,
            options_term,
            &program.code,
            options.unicode,
        )
    } else {
        build_mp(env, program, options.unicode)
    };
    match result {
        Ok(term) if is_import => env.ret_raw(term),
        Ok(term) => env.ret_ok_tuple(term),
        Err(error) => BifRet::err(error),
    }
}

/// `{re_exported_pattern, Header, Source, Options, Encoded}` carrying
/// `erly-pcre2`'s validated `ERLYRE01` binary IR and its CRC-32 checksum.
fn export_term(
    env: &mut CoreBifEnv<'_, '_, '_>,
    source: RawWord,
    bytes: &[u8],
    options: RawWord,
    code: &Code,
    unicode: bool,
) -> Result<RawWord, BifErr> {
    let encoded_bytes = code.to_bytes();
    let checksum = crate::checksum::crc32_bytes(0, &encoded_bytes);
    let mut header = *b"re-PCRE2\0\0\0\0\0\0";
    header[8..12].copy_from_slice(&checksum.to_be_bytes());
    header[12] = EXPORT_SERIALIZED;
    header[13] = u8::from(unicode);

    let tag = atom_word(env.meta.atoms, "re_exported_pattern");
    let header = env.alloc_bytes(&header)?;
    let source = if env.is_binary(source) {
        source
    } else {
        env.alloc_bytes(bytes)?
    };
    let encoded = env.alloc_bytes(&encoded_bytes)?;
    env.alloc_tuple(&[tag, header, source, options, encoded])
}

pub(crate) fn impl_re_compile_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[source] = args else {
        return badarg();
    };
    compile(env, source.raw(BIF_RAW), RawWord::nil(), false)
}

pub(crate) fn impl_re_compile_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[source, options] = args else {
        return badarg();
    };
    compile(env, source.raw(BIF_RAW), options.raw(BIF_RAW), false)
}

pub(crate) fn impl_re_import_1<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let Some(&[tag, header, source, options, encoded]) = args
        .first()
        .and_then(|term| env.tuple_elements(term.raw(BIF_RAW)))
    else {
        return badarg();
    };
    if !env.is_atom_str(tag, "re_exported_pattern") {
        return badarg();
    }
    let Some(header) = env.as_aligned_bytes(header) else {
        return badarg();
    };
    if header.len() < 14 || &header[..8] != b"re-PCRE2" {
        return badarg();
    }
    let version = header[12];
    let header_unicode = header[13] != 0;
    let checksum = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);

    if !is_bitstring(env, source) {
        return badarg();
    }

    if version == EXPORT_SERIALIZED {
        let Some(encoded) = env.as_aligned_bytes(encoded) else {
            return badarg();
        };
        if checksum != crate::checksum::crc32_bytes(0, &encoded) {
            return badarg();
        }
        if encoded.starts_with(ERLYRE01_MAGIC) {
            let Some(parsed_opts) = parse_options(env, options).filter(|parsed| !parsed.run_only)
            else {
                return badopt();
            };
            let Some(source_bytes) = iodata_bytes(env, source) else {
                return badarg();
            };
            if let Err(err) = check_isolate_quota(encoded.len()) {
                return BifRet::err(err);
            }
            let Ok(code) = Code::from_bytes(&encoded) else {
                return badarg();
            };
            let program = Arc::new(Program {
                pattern: parsed_opts.pattern(&source_bytes),
                code,
            });
            if let Err(err) = check_isolate_quota(program.byte_size()) {
                return BifRet::err(err);
            }
            return match build_mp(env, program, header_unicode || parsed_opts.unicode) {
                Ok(term) => env.ret_raw(term),
                Err(error) => BifRet::err(error),
            };
        }
    }

    // Non-ERLYRE01 serialized exports (e.g. host OTP / Elixir C-PCRE2 blobs) or
    // source-only exports compile cleanly from `(Source, Options)`.
    compile(env, source, options, true)
}

pub(crate) fn impl_re_inspect_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[pattern, item] = args else {
        return badarg();
    };
    let Some((program, _, _)) = read_mp(env, pattern.raw(BIF_RAW)) else {
        return badarg();
    };
    if !env.is_atom_str(item.raw(BIF_RAW), "namelist") {
        return badarg();
    }
    let mut names = Vec::new();
    for name in name_list(&program.code) {
        match env.alloc_bytes(name) {
            Ok(name) => names.push(name),
            Err(error) => return BifRet::err(error),
        }
    }
    let list = match env.alloc_proper_list(&names) {
        Ok(list) => list,
        Err(error) => return BifRet::err(error),
    };
    let tag = atom_word(env.meta.atoms, "namelist");
    let result = env.ctx.heap.alloc_tuple2(tag, list);
    env.ret_raw(result)
}

// ============================================================================
// re:run/2,3 and re:internal_run/4 (with cooperative CoreYieldingBif preemption)
// ============================================================================

/// A binary subject longer than this many bytes lends its storage to binary
/// captures; a shorter one is copied, as Erlang/OTP does for a binary it
/// keeps on the process heap.
const SUB_BINARY_MIN_SUBJECT: usize = 64;

/// Subject bytes held by a parked [`YieldingReMatch`] across scheduler turns.
enum SubjectStorage {
    /// Zero-copy shared off-heap binary window (`RefcBin` / `SubBin`).
    Shared {
        arc: Arc<TrackedBinBox>,
        range: Range<usize>,
    },
    /// Owned copy for small `HeapBin` or flattened iodata subjects that yielded.
    Owned(Vec<u8>),
}

impl SubjectStorage {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        match self {
            Self::Shared { arc, range } => &arc[range.clone()],
            Self::Owned(bytes) => bytes.as_slice(),
        }
    }

    #[inline]
    fn mark_verified_utf8(&self, verified_sub: Range<usize>) {
        if let Self::Shared { arc, range } = self {
            let start = range.start.saturating_add(verified_sub.start);
            let end = range.start.saturating_add(verified_sub.end).min(range.end);
            arc.mark_verified_utf8(start..end);
        }
    }
}

/// Result of converting a finished [`Step`] into an Erlang term or error.
enum MatchFinish {
    Ok(RawWord),
    Err(BifErr),
    Exception(ExcClass, RawWord),
}

/// Formats a finished [`MatchState`] step into an Erlang return term (`match`,
/// `{match, Captures}`, `nomatch`, `{error, Limit}`, or `BadArg` / `internal_error`).
#[allow(clippy::too_many_arguments)]
fn finish_match_step(
    ctx: &mut BifCtx<'_>,
    atoms: &AtomTable,
    subject: RawWord,
    bytes: &[u8],
    shares_subject: bool,
    state: &MatchState,
    step: Step,
    pairs: u32,
    wanted: &Wanted,
    kind: ReturnType,
    report_errors: bool,
) -> MatchFinish {
    let spans = match step {
        Step::Match { .. } => {
            let captures = state.captures();
            let count = active_capture_count(&captures);
            // A match that set more groups than a `{re_pattern, Groups, ...}`
            // tuple claims to have is `nomatch`, as on Erlang/OTP (`rc == 0`).
            if count == 0 || count > pairs as usize {
                return MatchFinish::Ok(atom_word(atoms, "nomatch"));
            }
            select(wanted, &captures)
        }
        Step::NoMatch { .. } | Step::Error(MatchError::RecurseLoop, _) => {
            return MatchFinish::Ok(atom_word(atoms, "nomatch"));
        }
        Step::Error(MatchError::HeapLimit, _) => {
            if let Err(err) = check_isolate_quota(state.frame_bytes().max(1024)) {
                return MatchFinish::Err(err);
            }
            return MatchFinish::Ok(atom_word(atoms, "nomatch"));
        }
        Step::Error(limit @ (MatchError::MatchLimit | MatchError::DepthLimit), _) => {
            if !report_errors {
                return MatchFinish::Ok(atom_word(atoms, "nomatch"));
            }
            let reason = atom_word(
                atoms,
                if limit == MatchError::MatchLimit {
                    "match_limit"
                } else {
                    "match_limit_recursion"
                },
            );
            let err_tag = atom_word(atoms, "error");
            return MatchFinish::Ok(ctx.heap.alloc_tuple2(err_tag, reason));
        }
        Step::Error(MatchError::InvalidUtf | MatchError::BadOffset, _) => {
            return MatchFinish::Err(BifErr::BadArg);
        }
        Step::Yielded { .. } => {
            return MatchFinish::Exception(ExcClass::Error, atom_word(atoms, "internal_error"));
        }
    };

    if *wanted == Wanted::None {
        return MatchFinish::Ok(atom_word(atoms, "match"));
    }

    let mut values = Vec::with_capacity(spans.len());
    for span in spans {
        let value = match (kind, span) {
            (ReturnType::Index, None) => {
                Ok(ctx.heap.alloc_tuple2(RawWord::small(-1), RawWord::small(0)))
            }
            (ReturnType::Index, Some((start, end))) => {
                let len = end.saturating_sub(start);
                let start_term = alloc_i64_ctx(ctx, start as i64);
                let length = alloc_i64_ctx(ctx, len as i64);
                Ok(ctx.heap.alloc_tuple2(start_term, length))
            }
            (ReturnType::Binary, None) => alloc_bytes_ctx(ctx, &[]),
            (ReturnType::Binary, Some((start, end)))
                if shares_subject && start <= end && end <= bytes.len() =>
            {
                let Some(bit_offset) = start.checked_mul(8) else {
                    return MatchFinish::Err(BifErr::BadArg);
                };
                let Some(bit_len) = (end - start).checked_mul(8) else {
                    return MatchFinish::Err(BifErr::BadArg);
                };
                extract_otp_bitstring_raw(&mut ctx.heap, subject, bit_offset, bit_len)
                    .map_err(BifErr::from_heap_err)
            }
            (ReturnType::Binary, Some((start, end))) => {
                alloc_bytes_ctx(ctx, bytes.get(start..end).unwrap_or(&[]))
            }
            (ReturnType::List, None) => Ok(RawWord::nil()),
            (ReturnType::List, Some((start, end))) => {
                let slice = bytes.get(start..end).unwrap_or(&[]);
                let codes: Vec<RawWord> = slice
                    .iter()
                    .map(|&byte| RawWord::small(i64::from(byte)))
                    .collect();
                alloc_proper_list_ctx(ctx, &codes)
            }
        };
        match value {
            Ok(value) => values.push(value),
            Err(error) => return MatchFinish::Err(error),
        }
    }
    let list = match alloc_proper_list_ctx(ctx, &values) {
        Ok(list) => list,
        Err(error) => return MatchFinish::Err(error),
    };
    let result = ctx.heap.alloc_tuple2(atom_word(atoms, "match"), list);
    MatchFinish::Ok(result)
}

/// Parked regex match resumed across scheduler turns via [`CoreYieldingBif`].
///
/// `roots[0]` holds the GC-traced `subject` term so sub-binary capture extraction
/// stays valid if a minor or major GC runs while the match is parked.
struct YieldingReMatch {
    program: Arc<Program>,
    state: MatchState,
    subject: SubjectStorage,
    pairs: u32,
    wanted: Wanted,
    kind: ReturnType,
    report_errors: bool,
    shares_subject: bool,
    trap_mfa: TrapMfa,
}

impl CoreYieldingBif for YieldingReMatch {
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        _resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep {
        let slice_budget = reductions_budget
            .max(1)
            .saturating_mul(WORK_UNITS_PER_REDUCTION);
        let step = self
            .state
            .step(&self.program.code, self.subject.as_slice(), slice_budget);

        if let Step::Yielded { units_spent } = step {
            if check_isolate_quota(self.state.frame_bytes()).is_err() {
                return CoreYieldStep::Failed {
                    err: BifErr::SystemLimit,
                    culprit: RawWord::nil(),
                    reductions: reductions_budget.max(1),
                };
            }
            let spent_reds = units_spent
                .div_ceil(WORK_UNITS_PER_REDUCTION)
                .max(reductions_budget)
                .max(1);
            return CoreYieldStep::BudgetExhausted {
                reductions: spent_reds,
            };
        }

        if let Some(verified) = self.state.verified_utf8_range() {
            self.subject.mark_verified_utf8(verified);
        }

        let spent_units = match step {
            Step::Match { units_spent }
            | Step::NoMatch { units_spent }
            | Step::Error(_, units_spent)
            | Step::Yielded { units_spent } => units_spent,
        };
        let reductions = spent_units.div_ceil(WORK_UNITS_PER_REDUCTION).max(1);
        let subject_word = roots[0];

        match finish_match_step(
            ctx,
            atoms,
            subject_word,
            self.subject.as_slice(),
            self.shares_subject,
            &self.state,
            step,
            self.pairs,
            &self.wanted,
            self.kind,
            self.report_errors,
        ) {
            MatchFinish::Ok(result) => CoreYieldStep::Complete { result, reductions },
            MatchFinish::Err(err) => CoreYieldStep::Failed {
                err,
                culprit: RawWord::nil(),
                reductions,
            },
            MatchFinish::Exception(class, reason_raw) => CoreYieldStep::Exception {
                class,
                reason_raw,
                is_nif_error: false,
                reductions,
            },
        }
    }

    fn trap_mfa(&self) -> Option<TrapMfa> {
        Some(self.trap_mfa)
    }
}

/// Checks whether a shared off-heap binary already has verified UTF-8 covering
/// what this match needs, allowing zero-copy `MatchOptions::TRUST_UTF8`.
fn can_trust_shared_utf8(
    code: &Code,
    arc: &TrackedBinBox,
    range: &Range<usize>,
    offset: usize,
) -> bool {
    if !code.options().contains(CompileOptions::UTF)
        || code.options().contains(CompileOptions::MATCH_INVALID_UTF)
    {
        return false;
    }
    if arc.has_verified_utf8(range) {
        return true;
    }
    if offset > 0
        && code.max_lookbehind() == 0
        && let Some(sub_start) = range.start.checked_add(offset)
        && sub_start <= range.end
    {
        return arc.has_verified_utf8(&(sub_start..range.end));
    }
    false
}

/// `re_run` in `erl_bif_re.c`. `trap_mfa` names the public BIF reported in
/// `running` traces if the match yields across turns.
fn run<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    subject: RawWord,
    pattern: RawWord,
    options_term: RawWord,
    trap_mfa: TrapMfa,
) -> BifRet<'call> {
    let Some(mut options) = parse_options(env, options_term).filter(|options| !options.export)
    else {
        return badopt();
    };
    let list_capture = options
        .capture
        .is_some_and(|(_, kind)| env.is_atom_str(kind, "list"));
    // Unicode lists, and Unicode list captures, are converted in Erlang.
    let converts = |env: &CoreBifEnv<'_, '_, '_>| {
        !is_bitstring(env, subject) || (list_capture && !options.global)
    };

    let (program, pairs) = if env.tuple_len(pattern) == Some(5) {
        if options.compile_only {
            return badarg();
        }
        let Some((program, groups, unicode)) = read_mp(env, pattern) else {
            return badarg();
        };
        if unicode && converts(env) {
            return trap_to("re", "urun", &[subject, pattern, options_term]);
        }
        if options.global {
            let state = env
                .ctx
                .heap
                .alloc_tuple2(options_term, atom_word(env.meta.atoms, "false"));
            return trap_to("re", "grun", &[subject, pattern, state]);
        }
        // PCRE2 takes the newline convention and `\R` only when it compiles.
        // Passing the ones the pattern was compiled with is accepted.
        if options
            .newline
            .is_some_and(|newline| newline != program.code.newline())
            || options.bsr.is_some_and(|bsr| bsr != program.code.bsr())
        {
            return badarg();
        }
        // The tuple's group count sizes the match data, wrapped to 32 bits
        // as the C `int` it is on Erlang/OTP (and clamped to >= 1 by PCRE2's
        // `pcre2_match_data_create` so group 0 always fits when `Groups = -1`).
        (program, (groups.wrapping_add(1) as u32).max(1))
    } else {
        if !is_bitstring(env, pattern) && env.as_cons(pattern).is_none() && !pattern.is_nil() {
            return badarg();
        }
        if options.unicode && (!is_bitstring(env, pattern) || converts(env)) {
            return trap_to("re", "urun", &[subject, pattern, options_term]);
        }
        let Some(source) = iodata_bytes(env, pattern) else {
            return badarg();
        };
        let cache = cache_for_env(env);
        let program = match Program::compile_with_cache(options.pattern(&source), cache) {
            CompileOutcome::Ok(program) => program,
            CompileOutcome::SystemLimit => return BifRet::err(BifErr::SystemLimit),
            CompileOutcome::Compile(error) if options.report_errors => {
                let reason = match compile_error_term(env, &error) {
                    Ok(reason) => reason,
                    Err(error) => return BifRet::err(error),
                };
                let tagged = env
                    .ctx
                    .heap
                    .alloc_tuple2(atom_word(env.meta.atoms, "compile"), reason);
                return env.ret_error_tuple(tagged);
            }
            CompileOutcome::Compile(_) => return badarg(),
        };
        if options.global {
            // `re:grun/3` runs the matches one by one against the compiled
            // pattern. The source rides along for its exceptions, and the
            // flag says whether its options hold compile options to remove.
            let compiled = match build_mp(env, program, options.unicode) {
                Ok(compiled) => compiled,
                Err(error) => return BifRet::err(error),
            };
            let need_clean = atom_word(
                env.meta.atoms,
                if options.compile_only {
                    "true"
                } else {
                    "false"
                },
            );
            let state = match env.alloc_tuple(&[options_term, need_clean, pattern]) {
                Ok(state) => state,
                Err(error) => return BifRet::err(error),
            };
            return trap_to("re", "grun", &[subject, compiled, state]);
        }
        let pairs = program.code.capture_count() + 1;
        (program, pairs)
    };

    let (wanted, kind) = match options.capture {
        None => (Wanted::All, ReturnType::Index),
        Some((values, kind)) => match build_capture(env, values, kind, &program.code) {
            Some(capture) => capture,
            None => return badarg(),
        },
    };

    if let Err(err) = apply_isolate_match_limits(&mut options.limits) {
        return BifRet::err(err);
    }

    let binary = env.as_aligned_bytes(subject);
    let mut flattened: Option<Vec<u8>> = None;
    let bytes: &[u8] = match &binary {
        Some(bytes) => bytes,
        None => match flatten_iodata_ref(env, subject) {
            Some(bytes) => flattened.insert(bytes).as_slice(),
            None => return badarg(),
        },
    };

    let mut exec_opts = options.exec;
    if let Some(AlignedBytes::Shared { arc, range }) = &binary
        && can_trust_shared_utf8(&program.code, arc, range, options.offset)
    {
        exec_opts = exec_opts.union(MatchOptions::TRUST_UTF8);
    }

    let shares_subject = binary.is_some() && bytes.len() > SUB_BINARY_MIN_SUBJECT;

    // Slice 0: run inline against the calling process's remaining reduction budget.
    let cap_slots = program.code.capture_count().saturating_add(1);
    let est_state_bytes =
        std::mem::size_of::<MatchState>().saturating_add((cap_slots as usize).saturating_mul(32));
    if let Err(err) = check_isolate_quota(est_state_bytes) {
        return BifRet::err(err);
    }
    let mut state = MatchState::new(cap_slots);
    state.reset(&program.code, options.offset, exec_opts, options.limits);
    let inline_reds = env.reductions_remaining().max(1);
    let inline_budget = inline_reds.saturating_mul(WORK_UNITS_PER_REDUCTION);
    let step = state.step(&program.code, bytes, inline_budget);

    if let Step::Yielded { units_spent } = step {
        if let Err(err) = check_isolate_quota(state.frame_bytes()) {
            return BifRet::err(err);
        }
        let spent_reds = units_spent.div_ceil(WORK_UNITS_PER_REDUCTION).max(1);
        env.ctx.charge_work(spent_reds);

        let subject_storage = match binary {
            Some(AlignedBytes::Shared { arc, range }) => SubjectStorage::Shared { arc, range },
            Some(AlignedBytes::Owned(vec)) => SubjectStorage::Owned(vec),
            Some(AlignedBytes::Inline { buf, len }) => SubjectStorage::Owned(buf[..len].to_vec()),
            None => SubjectStorage::Owned(flattened.unwrap_or_default()),
        };
        let mut roots = ProcWordVec::with_capacity_in(1, OriginAlloc::new());
        roots.push(subject);
        let work = YieldingReMatch {
            program,
            state,
            subject: subject_storage,
            pairs,
            wanted,
            kind,
            report_errors: options.report_errors,
            shares_subject,
            trap_mfa,
        };
        return yield_core_bif(Box::new(work), roots);
    }

    // Completed inline on Slice 0 (zero boxing).
    if let Err(err) = check_isolate_quota(state.frame_bytes()) {
        return BifRet::err(err);
    }
    if let Some(verified) = state.verified_utf8_range()
        && let Some(AlignedBytes::Shared { arc, range }) = &binary
    {
        let start = range.start.saturating_add(verified.start);
        let end = range.start.saturating_add(verified.end).min(range.end);
        arc.mark_verified_utf8(start..end);
    }

    let spent_units = match step {
        Step::Match { units_spent }
        | Step::NoMatch { units_spent }
        | Step::Error(_, units_spent)
        | Step::Yielded { units_spent } => units_spent,
    };
    let spent_reds = spent_units / WORK_UNITS_PER_REDUCTION;
    if spent_reds > 0 {
        env.ctx.charge_work(spent_reds);
    }

    let atoms = env.meta.atoms;
    match finish_match_step(
        env.ctx,
        atoms,
        subject,
        bytes,
        shares_subject,
        &state,
        step,
        pairs,
        &wanted,
        kind,
        options.report_errors,
    ) {
        MatchFinish::Ok(result) => env.ret_raw(result),
        MatchFinish::Err(err) => BifRet::err(err),
        MatchFinish::Exception(class, reason_raw) => raise_cold_raw(class, reason_raw),
    }
}

pub(crate) fn impl_re_run_2<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[subject, pattern] = args else {
        return badarg();
    };
    run(
        env,
        subject.raw(BIF_RAW),
        pattern.raw(BIF_RAW),
        RawWord::nil(),
        ("re", "run", 3),
    )
}

pub(crate) fn impl_re_run_3<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[subject, pattern, options] = args else {
        return badarg();
    };
    run(
        env,
        subject.raw(BIF_RAW),
        pattern.raw(BIF_RAW),
        options.raw(BIF_RAW),
        ("re", "run", 3),
    )
}

/// `re:internal_run/4`, which `re:grun/3` calls for each match of a `global`
/// run. Its last argument says whether this is the first match on the subject;
/// validated UTF-8 spans are tracked lock-free on [`TrackedBinBox`] so later
/// calls skip re-validation with zero copies and zero trust assumptions.
pub(crate) fn impl_re_internal_run_4<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let &[subject, pattern, options, first] = args else {
        return badarg();
    };
    let is_first = env.is_atom_str(first.raw(BIF_RAW), "true");
    if !is_first && !env.is_atom_str(first.raw(BIF_RAW), "false") {
        return badarg();
    }
    run(
        env,
        subject.raw(BIF_RAW),
        pattern.raw(BIF_RAW),
        options.raw(BIF_RAW),
        ("re", "internal_run", 4),
    )
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::sync::OnceLock;

    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_bif::registry::take_error_cause;
    use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};
    use dreamvm_core_heap::RegionOwner;
    use dreamvm_core_heap::cold_resources::ColdResourceTable;
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_word::AtomTable;

    use super::*;

    // ------------------------------------------------------------------
    // Recorded Erlang/OTP results
    // ------------------------------------------------------------------

    #[derive(serde::Deserialize)]
    struct Oracle {
        provenance: Provenance,
        entries: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Provenance {
        otp_version: String,
        pcre2_version: String,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        name: String,
        subject: String,
        pattern: String,
        options: Vec<String>,
        offset: usize,
        capture: Selection,
        capture_type: String,
        expected: Expected,
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Selection {
        Keyword(String),
        Listed(Vec<Listed>),
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Listed {
        Number(i32),
        Name(String),
    }
    #[derive(Debug, PartialEq, serde::Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum Expected {
        Nomatch,
        Match,
        MatchGroups { groups: Vec<Span> },
        MatchBinaries { binaries: Vec<String> },
        MatchLists { lists: Vec<String> },
    }
    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Span {
        start: i64,
        len: i64,
    }

    fn oracle_pattern(entry: &Entry) -> Pattern {
        let mut pattern = Pattern {
            source: entry.pattern.as_bytes().into(),
            options: CompileOptions::EMPTY,
            newline: None,
            bsr: None,
        };
        for option in &entry.options {
            let bits = match option.as_str() {
                "unicode" => CompileOptions::UTF,
                "ucp" => CompileOptions::UCP,
                "caseless" => CompileOptions::CASELESS,
                "dotall" => CompileOptions::DOTALL,
                "extended" => CompileOptions::EXTENDED,
                "firstline" => CompileOptions::FIRSTLINE,
                "multiline" => CompileOptions::MULTILINE,
                "ungreedy" => CompileOptions::UNGREEDY,
                "dollar_endonly" => CompileOptions::DOLLAR_ENDONLY,
                "anchored" => CompileOptions::ANCHORED,
                "no_auto_capture" => CompileOptions::NO_AUTO_CAPTURE,
                "dupnames" => CompileOptions::DUPNAMES,
                "never_utf" => CompileOptions::NEVER_UTF,
                "no_start_optimize" => CompileOptions::NO_START_OPTIMIZE,
                "bsr_anycrlf" => {
                    pattern.bsr = Some(Bsr::AnyCrLf);
                    continue;
                }
                "bsr_unicode" => {
                    pattern.bsr = Some(Bsr::Unicode);
                    continue;
                }
                "newline_crlf" => {
                    pattern.newline = Some(Newline::CrLf);
                    continue;
                }
                "newline_any" => {
                    pattern.newline = Some(Newline::Any);
                    continue;
                }
                other => panic!("{}: unknown option {other}", entry.name),
            };
            pattern.options = pattern.options.union(bits);
        }
        pattern
    }

    #[test]
    fn run_matches_recorded_otp_results() {
        let oracle: Oracle = toml::from_str(include_str!("../tests/oracles/re_oracle.toml"))
            .expect("the recorded results parse");
        assert_eq!(oracle.provenance.otp_version, "29.1.2");
        assert_eq!(oracle.provenance.pcre2_version, erly_pcre2::version());
        assert!(oracle.entries.len() > 90, "entries went missing");
        for entry in &oracle.entries {
            let name = &entry.name;
            let program = Program::compile_uncached(oracle_pattern(entry))
                .unwrap_or_else(|error| panic!("{name} does not compile: {error}"));
            let code = &program.code;
            let wanted = match &entry.capture {
                Selection::Keyword(keyword) => match keyword.as_str() {
                    "all" => Wanted::All,
                    "first" => Wanted::Listed(vec![0]),
                    "none" => Wanted::None,
                    "all_but_first" => Wanted::AllButFirst,
                    "all_names" => all_names(code),
                    other => panic!("{name}: unknown capture {other}"),
                },
                Selection::Listed(values) if values.is_empty() => Wanted::None,
                Selection::Listed(values) => {
                    let mut listed = Vec::new();
                    for value in values {
                        match value {
                            Listed::Number(number) => listed.push(*number),
                            Listed::Name(group) => push_named(code, group.as_bytes(), &mut listed),
                        }
                    }
                    Wanted::Listed(listed)
                }
            };
            let subject = entry.subject.as_bytes();
            let anchored = if entry.options.iter().any(|option| option == "anchored") {
                MatchOptions::ANCHORED
            } else {
                MatchOptions::EMPTY
            };
            let mut state = MatchState::new(code.capture_count() + 1);
            state.reset(code, entry.offset, anchored, Limits::default());
            let spans = loop {
                match state.step(code, subject, 100_000) {
                    Step::Match { .. } => break Some(select(&wanted, &state.captures())),
                    Step::NoMatch { .. } => break None,
                    Step::Yielded { .. } => continue,
                    Step::Error(error, _) => panic!("{name} does not run: {error}"),
                }
            };
            let text = |span: &Option<(usize, usize)>| {
                let bytes = span.map_or(&[][..], |(start, end)| &subject[start..end]);
                String::from_utf8(bytes.to_vec()).expect("recorded captures are UTF-8")
            };
            let actual = match spans {
                None => Expected::Nomatch,
                Some(_) if wanted == Wanted::None => Expected::Match,
                Some(spans) => match entry.capture_type.as_str() {
                    "index" => Expected::MatchGroups {
                        groups: spans
                            .iter()
                            .map(|span| match span {
                                Some((start, end)) => Span {
                                    start: *start as i64,
                                    len: (end - start) as i64,
                                },
                                None => Span { start: -1, len: 0 },
                            })
                            .collect(),
                    },
                    "binary" => Expected::MatchBinaries {
                        binaries: spans.iter().map(text).collect(),
                    },
                    "list" => Expected::MatchLists {
                        lists: spans.iter().map(text).collect(),
                    },
                    other => panic!("{name}: unknown capture type {other}"),
                },
            };
            assert_eq!(actual, entry.expected, "{name}");
        }
    }

    // ------------------------------------------------------------------
    // The BIFs
    // ------------------------------------------------------------------

    /// A term to build for a call.
    enum T {
        Atom(&'static str),
        Int(i64),
        Bin(&'static [u8]),
        Str(&'static str),
        List(Vec<T>),
        Tuple(Vec<T>),
        Raw(RawWord),
    }
    use T::{Atom, Bin, Int, List, Raw, Str, Tuple};

    fn build(env: &mut CoreBifEnv<'_, '_, '_>, term: &T) -> RawWord {
        match term {
            Atom(name) => atom_word(env.meta.atoms, name),
            Int(value) => env.alloc_i64(*value),
            Bin(bytes) => env.alloc_bytes(bytes).unwrap(),
            Str(text) => env.alloc_charlist(text).unwrap(),
            Raw(word) => *word,
            List(items) => {
                let items: Vec<_> = items.iter().map(|item| build(env, item)).collect();
                env.alloc_proper_list(&items).unwrap()
            }
            Tuple(items) => {
                let items: Vec<_> = items.iter().map(|item| build(env, item)).collect();
                env.alloc_tuple(&items).unwrap()
            }
        }
    }

    /// A term as Erlang would print it; a resource prints as `#Ref`.
    fn show(env: &mut CoreBifEnv<'_, '_, '_>, term: RawWord) -> String {
        if term.is_nil() {
            return "[]".to_owned();
        }
        if let Some(name) = env.atom_str(term) {
            return name;
        }
        if let Some(value) = env.as_i64(term) {
            return value.to_string();
        }
        if let Some(bytes) = env.as_aligned_bytes(term) {
            return format!("<<{:?}>>", String::from_utf8_lossy(&bytes));
        }
        if let Some(items) = env.tuple_elements(term).map(<[RawWord]>::to_vec) {
            let items: Vec<_> = items.into_iter().map(|item| show(env, item)).collect();
            return format!("{{{}}}", items.join(","));
        }
        let mut items = Vec::new();
        let mut rest = term;
        while let Some((head, tail)) = env.as_cons(rest) {
            items.push(head);
            rest = tail;
        }
        if items.is_empty() {
            return "#Ref".to_owned();
        }
        if items
            .iter()
            .all(|item| env.as_i64(*item).is_some_and(|c| (0x20..0x7f).contains(&c)))
        {
            let text: String = items
                .iter()
                .map(|item| env.as_i64(*item).unwrap() as u8 as char)
                .collect();
            return format!("{text:?}");
        }
        let items: Vec<_> = items.into_iter().map(|item| show(env, item)).collect();
        format!("[{}]", items.join(","))
    }

    type Bif = for<'call> fn(&mut CoreBifEnv<'_, 'call, '_>, &[BifVal<'call>]) -> BifRet<'call>;

    /// What a call answered: a printed value, `badarg` with its cause, a raised
    /// reason, or the Erlang function it continues in.
    fn call(env: &mut CoreBifEnv<'_, '_, '_>, bif: Bif, args: &[T]) -> String {
        let args: Vec<_> = args
            .iter()
            .map(|arg| BifVal::from_raw_unchecked_call(BIF_RAW, build(env, arg)))
            .collect();
        let _ = take_error_cause();
        let result = bif(env, &args);
        match take_pending_cold_outcome().map(|outcome| *outcome) {
            Some(BifColdOutcome::Trap {
                module, function, ..
            }) => format!("trap {module}:{function}"),
            Some(BifColdOutcome::Exception { reason_raw, .. }) => {
                format!("raise {}", show(env, reason_raw))
            }
            Some(BifColdOutcome::Yield {
                mut work,
                mut roots,
            }) => {
                let mut res_tbl = ColdResourceTable::new();
                loop {
                    match work.step(env.ctx, env.meta.atoms, &mut res_tbl, &mut roots, 4000) {
                        CoreYieldStep::Complete { result, .. } => return show(env, result),
                        CoreYieldStep::Failed { err, .. } => return format!("{err:?}"),
                        CoreYieldStep::Exception { reason_raw, .. } => {
                            return format!("raise {}", show(env, reason_raw));
                        }
                        CoreYieldStep::Yielded { .. }
                        | CoreYieldStep::BudgetExhausted { .. }
                        | CoreYieldStep::GiveUp { .. } => continue,
                        CoreYieldStep::Decline { .. } => panic!("unexpected decline"),
                    }
                }
            }
            Some(_) => panic!("unexpected cold outcome"),
            None => match result.into_result() {
                Ok(value) => show(env, value.raw(BIF_RAW)),
                Err(error) => match take_error_cause() {
                    Some(cause) => format!("{error:?} {cause}"),
                    None => format!("{error:?}"),
                },
            },
        }
    }

    /// The compiled pattern of `{ok, Pattern}`.
    fn compiled(env: &mut CoreBifEnv<'_, '_, '_>, source: &'static str, options: Vec<T>) -> T {
        let args = [build(env, &Str(source)), build(env, &List(options))]
            .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
        let result = impl_re_compile_2(env, &args)
            .into_result()
            .unwrap()
            .raw(BIF_RAW);
        Raw(env.tuple_element(result, 1).expect("the pattern compiles"))
    }

    fn with_env(test: impl FnOnce(&mut CoreBifEnv<'_, '_, '_>)) {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = Arc::new(EtsRegistry::new());
        let cache_slot: OnceLock<Arc<dyn Any + Send + Sync>> = OnceLock::new();
        let mut owner = RegionOwner::with_capacity(16 * 1024, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                env.meta.regex_cache = Some(&cache_slot);
                test(&mut env);
            })
            .unwrap();
    }

    fn capture(values: T, kind: &'static str) -> T {
        Tuple(vec![Atom("capture"), values, Atom(kind)])
    }
    fn pair(key: &'static str, value: T) -> T {
        Tuple(vec![Atom(key), value])
    }

    #[test]
    fn run_returns_what_the_capture_option_asks_for() {
        with_env(|env| {
            let run = |env: &mut CoreBifEnv<'_, '_, '_>, options| {
                call(
                    env,
                    impl_re_run_3,
                    &[Bin(b"xab"), Bin(b"(a)(z)?(b)"), List(options)],
                )
            };
            assert_eq!(run(env, vec![]), "{match,[{1,2},{1,1},{-1,0},{2,1}]}");
            assert_eq!(
                run(env, vec![capture(Atom("all"), "binary")]),
                r#"{match,[<<"ab">>,<<"a">>,<<"">>,<<"b">>]}"#
            );
            assert_eq!(
                run(env, vec![capture(Atom("all_but_first"), "list")]),
                r#"{match,["a",[],"b"]}"#
            );
            // The two-element form returns indexes whatever came before it.
            assert_eq!(
                run(
                    env,
                    vec![
                        capture(Atom("all"), "binary"),
                        pair("capture", Atom("first"))
                    ]
                ),
                "{match,[{1,2}]}"
            );
            assert_eq!(run(env, vec![capture(Atom("none"), "index")]), "match");
            assert_eq!(run(env, vec![capture(List(vec![]), "index")]), "match");
            assert_eq!(
                run(
                    env,
                    vec![capture(List(vec![Int(3), Atom("nope"), Int(9)]), "list")]
                ),
                r#"{match,["b",[],[]]}"#
            );
            assert_eq!(run(env, vec![pair("offset", Int(2))]), "nomatch");
            // The type and the values are checked against the pattern, not as options.
            assert_eq!(run(env, vec![capture(Atom("all"), "bogus")]), "BadArg");
            assert_eq!(
                run(env, vec![pair("capture", List(vec![Int(-1)]))]),
                "BadArg"
            );
            assert_eq!(run(env, vec![pair("offset", Int(4))]), "BadArg");
            assert_eq!(run(env, vec![pair("offset", Int(-1))]), "BadArg badopt");
            assert_eq!(run(env, vec![Atom("export")]), "BadArg badopt");
            assert_eq!(run(env, vec![Atom("bogus")]), "BadArg badopt");
        });
    }

    #[test]
    fn run_reports_limits_only_when_asked() {
        with_env(|env| {
            let run = |env: &mut CoreBifEnv<'_, '_, '_>, subject, pattern, options| {
                call(
                    env,
                    impl_re_run_3,
                    &[Bin(subject), Bin(pattern), List(options)],
                )
            };
            let subject = b"aaaaaaaaaaaaaaaaaaaaaaacb";
            let pattern = br"(a+)\1+b";
            assert_eq!(
                run(
                    env,
                    subject,
                    pattern,
                    vec![pair("match_limit", Int(5)), Atom("report_errors")]
                ),
                "{error,match_limit}"
            );
            assert_eq!(
                run(env, subject, pattern, vec![pair("match_limit", Int(5))]),
                "nomatch"
            );
            assert_eq!(
                run(
                    env,
                    subject,
                    pattern,
                    vec![pair("match_limit_recursion", Int(5)), Atom("report_errors")]
                ),
                "nomatch"
            );
            assert_eq!(
                run(
                    env,
                    b"a",
                    b"a",
                    vec![pair("match_limit", Int(0)), Atom("report_errors")]
                ),
                "{error,match_limit}"
            );
            assert_eq!(
                run(
                    env,
                    b"a",
                    b"a",
                    vec![pair("match_limit_recursion", Int(0)), Atom("report_errors")]
                ),
                "{error,match_limit_recursion}"
            );
        });
    }

    #[test]
    fn compile_errors_are_values_from_compile_and_badarg_from_run() {
        with_env(|env| {
            let err = call(env, impl_re_compile_1, &[Str("a(b")]);
            assert!(err.starts_with("{error,{"), "got {err}");
            assert!(err.ends_with(",3}}"), "got {err}");
            let err_run = call(
                env,
                impl_re_run_3,
                &[Str("x"), Str("a(b"), List(vec![Atom("report_errors")])],
            );
            assert!(err_run.starts_with("{error,{compile,{"), "got {err_run}");
            assert_eq!(call(env, impl_re_run_2, &[Str("x"), Str("a(b")]), "BadArg");
            let utf_err = call(
                env,
                impl_re_compile_2,
                &[Bin(b"\xff"), List(vec![Atom("unicode")])],
            );
            assert!(utf_err.starts_with("{error,{"), "got {utf_err}");
            assert_eq!(
                call(
                    env,
                    impl_re_run_3,
                    &[Bin(b"\xff"), Bin(b"."), List(vec![Atom("unicode")])]
                ),
                "BadArg"
            );
            for run_only in ["global", "notbol", "report_errors"] {
                assert_eq!(
                    call(
                        env,
                        impl_re_compile_2,
                        &[Str("a"), List(vec![Atom(run_only)])]
                    ),
                    "BadArg badopt"
                );
            }
            assert_eq!(
                call(env, impl_re_compile_2, &[Str("a"), Atom("unicode")]),
                "BadArg badopt"
            );
            assert_eq!(call(env, impl_re_compile_1, &[Atom("a")]), "BadArg");
            // `never_utf` is a prohibition of its own, whichever side of `unicode` it is on.
            for options in [
                vec![Atom("unicode"), Atom("never_utf")],
                vec![Atom("never_utf"), Atom("unicode")],
            ] {
                assert_eq!(
                    call(env, impl_re_compile_2, &[Bin(b"a"), List(options)]),
                    r#"{error,{"using UTF is disabled by the application",0}}"#
                );
            }
            // An offset is a C `int`: one past it is a bad option, the last one a bad range.
            let offset = |n| List(vec![pair("offset", Int(n))]);
            assert_eq!(
                call(env, impl_re_run_3, &[Bin(b"a"), Bin(b"a"), offset(1 << 31)]),
                "BadArg badopt"
            );
            assert_eq!(
                call(
                    env,
                    impl_re_run_3,
                    &[Bin(b"a"), Bin(b"a"), offset((1 << 31) - 1)]
                ),
                "BadArg"
            );
        });
    }

    #[test]
    fn unicode_conversion_and_global_runs_continue_in_erlang() {
        with_env(|env| {
            let unicode = || List(vec![Atom("unicode")]);
            assert_eq!(
                call(env, impl_re_compile_2, &[Str("a"), unicode()]),
                "trap re:ucompile"
            );
            assert_eq!(
                call(env, impl_re_run_3, &[Str("a"), Bin(b"a"), unicode()]),
                "trap re:urun"
            );
            assert_eq!(
                call(env, impl_re_run_3, &[Bin(b"a"), Str("a"), unicode()]),
                "trap re:urun"
            );
            assert_eq!(
                call(
                    env,
                    impl_re_run_3,
                    &[
                        Bin(b"a"),
                        Bin(b"a"),
                        List(vec![Atom("unicode"), capture(Atom("all"), "list")])
                    ]
                ),
                "trap re:urun"
            );
            assert_eq!(
                call(env, impl_re_run_3, &[Bin(b"a"), Bin(b"a"), unicode()]),
                "{match,[{0,1}]}"
            );
            let pattern = compiled(env, "a", vec![]);
            assert_eq!(
                call(
                    env,
                    impl_re_run_3,
                    &[Bin(b"aa"), pattern, List(vec![Atom("global")])]
                ),
                "trap re:grun"
            );
            assert_eq!(
                call(
                    env,
                    impl_re_run_3,
                    &[Bin(b"aa"), Bin(b"a"), List(vec![Atom("global")])]
                ),
                "trap re:grun"
            );
        });
    }

    #[test]
    fn a_compiled_pattern_keeps_what_it_was_compiled_with() {
        with_env(|env| {
            let pattern = compiled(env, "(?<b>x)|(?<a>y)", vec![pair("newline", Atom("crlf"))]);
            let Raw(word) = pattern else { unreachable!() };
            assert_eq!(show(env, word), "{re_pattern,2,0,1,#Ref}");
            let run = |env: &mut CoreBifEnv<'_, '_, '_>, options| {
                call(env, impl_re_run_3, &[Str("y"), Raw(word), List(options)])
            };
            assert_eq!(
                run(
                    env,
                    vec![
                        pair("newline", Atom("crlf")),
                        capture(Atom("all_names"), "list")
                    ]
                ),
                r#"{match,["y",[]]}"#
            );
            assert_eq!(run(env, vec![pair("newline", Atom("lf"))]), "BadArg");
            assert_eq!(run(env, vec![Atom("bsr_anycrlf")]), "BadArg");
            assert_eq!(
                run(env, vec![Atom("bsr_unicode")]),
                "{match,[{0,1},{-1,0},{0,1}]}"
            );
            assert_eq!(run(env, vec![Atom("caseless")]), "BadArg");
            assert_eq!(
                call(env, impl_re_inspect_2, &[Raw(word), Atom("namelist")]),
                r#"{namelist,[<<"a">>,<<"b">>]}"#
            );
            assert_eq!(
                call(env, impl_re_inspect_2, &[Raw(word), Atom("other")]),
                "BadArg"
            );
            // A name several groups share is listed once only under `dupnames`.
            let inline = compiled(env, "(?J)(?<n>a)|(?<n>b)", vec![]);
            assert_eq!(
                call(env, impl_re_inspect_2, &[inline, Atom("namelist")]),
                r#"{namelist,[<<"n">>,<<"n">>]}"#
            );
            let option = compiled(env, "(?<n>a)|(?<n>b)", vec![Atom("dupnames")]);
            assert_eq!(
                call(env, impl_re_inspect_2, &[option, Atom("namelist")]),
                r#"{namelist,[<<"n">>]}"#
            );
            assert_eq!(
                call(env, impl_re_version_0, &[]),
                r#"<<"10.47 2025-10-21">>"#
            );
        });
    }

    #[test]
    fn exported_pattern_serializes_erlyre01_and_imports_foreign_exports() {
        with_env(|env| {
            let args = [
                build(env, &Bin(b"a.c")),
                build(env, &List(vec![Atom("export"), Atom("caseless")])),
            ]
            .map(|w| BifVal::from_raw_unchecked_call(BIF_RAW, w));
            let result = impl_re_compile_2(env, &args)
                .into_result()
                .unwrap()
                .raw(BIF_RAW);
            let exported = env.tuple_element(result, 1).unwrap();
            let header_bytes = env
                .as_aligned_bytes(env.tuple_element(exported, 1).unwrap())
                .unwrap();
            let encoded_bytes = env
                .as_aligned_bytes(env.tuple_element(exported, 4).unwrap())
                .unwrap();
            assert_eq!(&header_bytes[..8], b"re-PCRE2");
            assert_eq!(header_bytes[12], EXPORT_SERIALIZED);
            assert_eq!(header_bytes[13], 0);
            assert!(encoded_bytes.starts_with(ERLYRE01_MAGIC));
            let crc = crate::checksum::crc32_bytes(0, &encoded_bytes);
            assert_eq!(&header_bytes[8..12], &crc.to_be_bytes());

            // Native ERLYRE01 import decodes safely and matches identically.
            let imported = BifVal::from_raw_unchecked_call(BIF_RAW, exported);
            let pattern = impl_re_import_1(env, &[imported])
                .into_result()
                .unwrap()
                .raw(BIF_RAW);
            assert_eq!(show(env, pattern), "{re_pattern,0,0,0,#Ref}");
            assert_eq!(
                call(env, impl_re_run_2, &[Str("xABC"), Raw(pattern)]),
                "{match,[{1,3}]}"
            );

            // Corrupt ERLYRE01 payload with valid CRC is rejected cleanly (`BadArg`).
            let corrupt_payload = b"ERLYRE01\xff\xff\xff\xff";
            let corrupt_crc = crate::checksum::crc32_bytes(0, corrupt_payload);
            let mut corrupt_hdr = *b"re-PCRE2\0\0\0\0\x01\x00";
            corrupt_hdr[8..12].copy_from_slice(&corrupt_crc.to_be_bytes());
            let corrupt_hdr_w = env.alloc_bytes(&corrupt_hdr).unwrap();
            let corrupt_src_w = env.alloc_bytes(b"a").unwrap();
            let corrupt_enc_w = env.alloc_bytes(corrupt_payload).unwrap();
            let corrupt_tup = Tuple(vec![
                Atom("re_exported_pattern"),
                Raw(corrupt_hdr_w),
                Raw(corrupt_src_w),
                List(vec![]),
                Raw(corrupt_enc_w),
            ]);
            assert_eq!(call(env, impl_re_import_1, &[corrupt_tup]), "BadArg");

            let import = |env: &mut CoreBifEnv<'_, '_, '_>, header: &'static [u8], source: T| {
                let exported = Tuple(vec![
                    Atom("re_exported_pattern"),
                    Bin(header),
                    source,
                    List(vec![]),
                    Bin(b"serialized"),
                ]);
                call(env, impl_re_import_1, &[exported])
            };
            // A foreign C-PCRE2 export is checked against its checksum, then compiled from source.
            assert_eq!(
                import(env, b"re-PCRE2\xca\x2c\x24\xc2\x01\x00", Bin(b"a")),
                "{re_pattern,0,0,0,#Ref}"
            );
            assert_eq!(
                import(env, b"re-PCRE2\0\0\0\0\x01\x00", Bin(b"a")),
                "BadArg"
            );
            assert_eq!(
                import(env, b"re-PCRE2\0\0\0\0\x07\x00", Bin(b"a(")),
                "BadArg"
            );
            assert_eq!(import(env, b"re-PCRE2\0\0\0\0\x07\x00", Str("a")), "BadArg");
            assert_eq!(
                import(env, b"re-PCRE1\0\0\0\0\x07\x00", Bin(b"a")),
                "BadArg"
            );
            assert_eq!(import(env, b"re-PCRE2", Bin(b"a")), "BadArg");
        });
    }

    #[test]
    fn a_boot_spec_recompiles_the_same_pattern() {
        let program = Program::compile_uncached(Pattern {
            source: b"^(?<n>a).\\R".as_slice().into(),
            options: CompileOptions::CASELESS.union(CompileOptions::UTF),
            newline: Some(Newline::AnyCrLf),
            bsr: Some(Bsr::AnyCrLf),
        })
        .expect("compiles");
        let spec = encode_boot_spec(&program);
        let restored = decode_boot_spec(&spec).expect("decodes");
        assert_eq!(restored.pattern, program.pattern);
        assert_eq!(restored.code.newline(), Newline::AnyCrLf);

        assert!(decode_boot_spec(&spec[..5]).is_none());
        let mut unknown_option = spec.clone();
        unknown_option[3] |= 0x80;
        assert!(decode_boot_spec(&unknown_option).is_none());
        let mut unknown_newline = spec.clone();
        unknown_newline[4] = 7;
        assert!(decode_boot_spec(&unknown_newline).is_none());
        let mut broken_source = spec;
        broken_source.push(b'(');
        assert!(decode_boot_spec(&broken_source).is_none());
    }

    #[test]
    fn a_later_match_of_a_run_uses_tracked_bin_box_utf8_cache() {
        with_env(|env| {
            let Raw(pattern) = compiled(env, r"(*UTF)[^a]+", vec![]) else {
                unreachable!()
            };
            let mut bytes = "é".repeat(40).into_bytes();
            let valid = env.alloc_bytes(&bytes).unwrap();
            bytes[10] = 0xff;
            let invalid = env.alloc_bytes(&bytes).unwrap();
            let run = |env: &mut CoreBifEnv<'_, '_, '_>, subject, offset, first| {
                call(
                    env,
                    impl_re_internal_run_4,
                    &[
                        Raw(subject),
                        Raw(pattern),
                        List(vec![pair("offset", Int(offset))]),
                        Atom(first),
                    ],
                )
            };
            // First run on `valid` marks its `TrackedBinBox` span verified zero-copy.
            assert_eq!(run(env, valid, 0, "true"), "{match,[{0,80}]}");
            if let Some(AlignedBytes::Shared { arc, range }) = env.as_aligned_bytes(valid) {
                assert!(
                    arc.has_verified_utf8(&range),
                    "TrackedBinBox should be marked verified after UTF-8 match"
                );
            } else {
                panic!("expected off-heap RefcBin for 80-byte subject");
            }
            for offset in [0, 1, 2, 80, 81] {
                assert_eq!(
                    run(env, valid, offset, "false"),
                    run(env, valid, offset, "true"),
                    "from {offset}"
                );
            }
            assert_eq!(run(env, valid, 2, "false"), "{match,[{2,78}]}");
            assert_eq!(run(env, valid, 1, "false"), "BadArg");
            // Only the validated suffix is marked; offset 0 still fails on byte 10.
            assert_eq!(run(env, invalid, 12, "false"), "{match,[{12,68}]}");
            assert_eq!(run(env, invalid, 0, "false"), "BadArg");
        });
    }

    #[test]
    fn large_utf8_subject_yields_and_completes_via_core_yielding_bif() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let ets = Arc::new(EtsRegistry::new());
        let cache_slot: OnceLock<Arc<dyn Any + Send + Sync>> = OnceLock::new();
        let mut owner = RegionOwner::with_capacity(16 * 1024, 256);
        owner
            .with_bif_ctx(|ctx| {
                ctx.reductions_remaining = 100;
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::nil(), &atoms, &ets);
                env.meta.regex_cache = Some(&cache_slot);
                let big = vec![b'a'; 100_000];
                let subj = env.alloc_bytes(&big).unwrap();
                let pat = env.alloc_bytes(b"z").unwrap();
                let opts = build(&mut env, &List(vec![Atom("unicode")]));

                let _ = take_pending_cold_outcome();
                let ret = impl_re_run_3(
                    &mut env,
                    &[
                        BifVal::from_raw_unchecked_call(BIF_RAW, subj),
                        BifVal::from_raw_unchecked_call(BIF_RAW, pat),
                        BifVal::from_raw_unchecked_call(BIF_RAW, opts),
                    ],
                );
                assert!(ret.is_cold_outcome(), "large subject must yield");
                let Some(cold) = take_pending_cold_outcome() else {
                    panic!("expected Yield cold outcome");
                };
                let BifColdOutcome::Yield {
                    mut work,
                    mut roots,
                } = *cold
                else {
                    panic!("expected Yield, got {cold:?}");
                };
                assert_eq!(work.trap_mfa(), Some(("re", "run", 3)));
                assert_eq!(roots.len(), 1);

                let mut res_tbl = ColdResourceTable::new();
                let mut slices = 0usize;
                let final_word = loop {
                    slices += 1;
                    match work.step(env.ctx, env.meta.atoms, &mut res_tbl, &mut roots, 500) {
                        CoreYieldStep::BudgetExhausted { .. } | CoreYieldStep::Yielded { .. } => {
                            continue;
                        }
                        CoreYieldStep::Complete { result, .. } => break result,
                        other => panic!(
                            "unexpected step: {}",
                            matches!(other, CoreYieldStep::Failed { .. })
                        ),
                    }
                };
                assert!(
                    slices >= 10,
                    "expected multiple yielding slices, got {slices}"
                );
                assert!(env.is_atom_str(final_word, "nomatch"));
            })
            .unwrap();
    }

    #[test]
    fn per_vm_cache_isolates_vms_and_holds_two_generations() {
        let program = |n: usize| {
            let pattern = Pattern {
                source: format!("cache generation test {n}").into_bytes().into(),
                options: CompileOptions::EMPTY,
                newline: None,
                bsr: None,
            };
            Program::compile_uncached(pattern).unwrap()
        };
        let cache_a = RegexProgramCache::trusted();
        let cache_b = RegexProgramCache::trusted();

        let first = program(0);
        cache_a.insert(Arc::clone(&first));
        assert!(cache_a.get(&first.pattern).is_some());
        assert!(
            cache_b.get(&first.pattern).is_none(),
            "separate VM caches must not share compiled programs"
        );

        for n in 1..TRUSTED_CACHE_GEN_PATTERNS {
            cache_a.insert(program(n));
        }
        {
            let guard = cache_a.inner.lock().unwrap();
            assert_eq!((guard.young.len(), guard.old.len()), (256, 0));
        }

        // The next pattern retires the generation; a hit brings one back.
        cache_a.insert(program(1000));
        {
            let guard = cache_a.inner.lock().unwrap();
            assert_eq!((guard.young.len(), guard.old.len()), (1, 256));
        }
        let hit = cache_a.get(&first.pattern).expect("still held");
        assert!(Arc::ptr_eq(&hit, &first));
        {
            let guard = cache_a.inner.lock().unwrap();
            assert_eq!((guard.young.len(), guard.old.len()), (2, 255));
        }

        // A pattern unused for two generations is dropped.
        for n in 2000..2000 + 2 * TRUSTED_CACHE_GEN_PATTERNS {
            cache_a.insert(program(n));
        }
        assert!(cache_a.get(&first.pattern).is_none());
        {
            let guard = cache_a.inner.lock().unwrap();
            assert!(guard.young.len() + guard.old.len() <= 2 * TRUSTED_CACHE_GEN_PATTERNS);
        }
        assert_eq!(
            Arc::strong_count(&first),
            2,
            "only `first` and `hit` remain"
        );
    }

    #[test]
    fn isolate_quota_enforced_for_import_and_heap_limit() {
        use dreamvm_core_heap::quota::{
            ExhaustionPolicy, IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };

        // 1. Tiny isolate quota refuses `re:import/1` before decoding the IR payload.
        let tight_quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 32,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        with_env(|env| {
            let exported = compiled(env, "(a|b|c){1,5}", vec![Atom("export")]);
            let exported_word = build(env, &exported);
            with_isolate_quota(Some(&tight_quota), || {
                assert_eq!(
                    call(env, impl_re_import_1, &[Raw(exported_word)]),
                    "SystemLimit"
                );
            });
        });

        // 2. Remaining isolate quota < 1 KiB refuses match instead of rounding up to 1 KiB.
        let sub_1k_quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 512,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        with_env(|env| {
            let sub = build(env, &Bin(b"abc"));
            let pat = build(env, &Bin(b"a"));
            with_isolate_quota(Some(&sub_1k_quota), || {
                assert_eq!(
                    call(env, impl_re_run_2, &[Raw(sub), Raw(pat)]),
                    "SystemLimit"
                );
            });
        });

        // 3. Genuine pattern `(*LIMIT_HEAP=1)` without quota exhaustion still returns `nomatch`.
        let generous_quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 64 * 1024 * 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        let mut long_ab = vec![b'a'; 2000];
        long_ab.push(b'b');
        with_env(|env| {
            let sub = env.alloc_bytes(&long_ab).unwrap();
            let pat = build(env, &Bin(b"(*LIMIT_HEAP=1)(a)*b"));
            with_isolate_quota(Some(&generous_quota), || {
                assert_eq!(call(env, impl_re_run_2, &[Raw(sub), Raw(pat)]), "nomatch");
            });
        });

        // 4. Quota-capped `HeapLimit` surfaces `system_limit` rather than silent `nomatch`.
        let small_heap_quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 2 * 1024,
            on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
            ..IsolateMemoryQuota::unlimited()
        });
        with_env(|env| {
            let sub = env.alloc_bytes(&long_ab).unwrap();
            let pat = build(env, &Bin(b"(a)*b"));
            with_isolate_quota(Some(&small_heap_quota), || {
                assert_eq!(
                    call(env, impl_re_run_2, &[Raw(sub), Raw(pat)]),
                    "SystemLimit"
                );
            });
        });
    }
}

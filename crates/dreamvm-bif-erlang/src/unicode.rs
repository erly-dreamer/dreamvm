//! `unicode:` module BIFs.
//!
//! The pinned `unicode.beam` owns the public `/1` and `/3` wrappers. Its
//! `characters_to_binary/2` and `characters_to_list/2` bodies are NIF stubs;
//! these selected leaves supply their UTF-8 and Latin-1 conversion. The
//! interpreter redirects UTF-16 and UTF-32 inputs to the BEAM `*_int/2`
//! helpers, matching the C NIF trap. The native walk retains source roots for
//! exact error tails and builds its result in the caller's destination.
//!
//! Synchronous inline fast paths (Part C of `docs/design/s5-bounded-data-operations.md`)
//! handle flat binaries within `UNICODE_SLICE_BYTE_BUDGET` (4,000 bytes) without
//! entering the yielding continuation machinery:
//! - `characters_to_binary/2` on valid UTF-8 binary `<= UNICODE_SLICE_BYTE_BUDGET`:
//!   returns argument 0 directly via `call.return_argument(args, 0)` with zero copy and zero allocation.
//! - `characters_to_list/2` on flat binary `<= UNICODE_SLICE_BYTE_BUDGET`:
//!   - `Latin1`: builds the cons list directly in `call.return_built` in reverse from byte values without allocating `UnicodeListTrapState` or intermediate `Vec<char>`.
//!   - `Utf8`: validates via `std::str::from_utf8` and builds the cons list directly from `s.chars().rev()` in `call.return_built` without allocating `UnicodeListTrapState` or intermediate `Vec<char>`.
//! Invalid UTF-8 sequences and inputs exceeding the budget fall through to the streaming trap
//! continuation, preserving exact OTP `{error, ...}` and `{incomplete, ...}` error tails.

use dreamvm_alloc::{AllocationCategory, with_current_category};
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};

use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};

// ---------------------------------------------------------------------------
// chardata conversion -- errors-as-values
// ---------------------------------------------------------------------------
//
// OTP's `unicode:characters_to_binary/{1,2,3}` and `characters_to_list/{1,2}`
// do NOT raise on malformed input: they return a 3-tuple
// `{error, EncodedSoFar, Rest}` for an INVALID byte sequence mid-stream, or
// `{incomplete, EncodedSoFar, IncompleteTail}` for a VALID-so-far multi-byte
// sequence that was truncated at the very end of the input. A type error (a
// non-chardata leaf like an atom or float) still raises `error:badarg`.
//
// This mirrors `erts/emulator/beam/erl_unicode.c`:
//   - `do_build_utf8` -- the chardata walk + partition point.
//   - `copy_utf8_bin` -- the per-binary UTF-8 decode + leftover carry.
//   - `analyze_utf8` / `check_leftovers` -- the validity + incomplete tests.
//   - `build_utf8_return` / `finalize_list_to_list` -- the tuple shapes.
//
// `EncodedSoFar` is a binary (for `characters_to_binary`) or a codepoint list
// (for `characters_to_list`). `Rest` is the UNPROCESSED chardata structure
// from the failure point onward -- a sub-binary when the failure is mid-binary,
// or the remaining list when the failure is at a list element. Any partial
// leftover bytes carried across a binary boundary are prepended to `Rest` as a
// binary cons (`erl_unicode.c` `build_utf8_return`, the `num_leftovers > 0`
// arm).

/// Input binary encoding for the two primitive conversion NIFs.

#[derive(Clone, Copy, PartialEq)]
enum InEnc {
    Utf8,
    Latin1,
}

/// Validate a bare codepoint (a list element). Returns `false` for the
/// surrogate range and anything above the Unicode max -- those become an
/// `{error, ...}` value, not a `badarg`.
fn codepoint_in_range(cp: i64) -> bool {
    (0..=0x10FFFF).contains(&cp) && !(0xD800..=0xDFFF).contains(&cp)
}

/// `utf8_len`: how many bytes the sequence starting with `b` occupies, or 0 if
/// `b` is not a valid lead byte. (`erl_unicode.c` `utf8_len`.)
fn utf8_len(b: u8) -> usize {
    if b & 0x80 == 0 {
        1
    } else if b & 0xE0 == 0xC0 {
        2
    } else if b & 0xF0 == 0xE0 {
        3
    } else if b & 0xF8 == 0xF0 {
        4
    } else {
        0
    }
}

/// `check_leftovers`: given a partial sequence held in `src`, decide whether it
/// is still a *valid prefix* of a longer sequence (`true` -> `incomplete`) or
/// already malformed (`false` -> `error`). Mirrors `erl_unicode.c`
/// `check_leftovers` (which returns 0 for "could still complete").
fn leftover_is_incomplete(src: &[u8]) -> bool {
    if src.is_empty() {
        return false;
    }
    let b = src[0];
    if b & 0xE0 == 0xC0 {
        true
    } else if b & 0xF0 == 0xE0 {
        src.len() < 2 || (src.len() < 3 && src[1] & 0xC0 == 0x80)
    } else if b & 0xF8 == 0xF0 {
        src.len() < 2
            || (src.len() < 3 && src[1] & 0xC0 == 0x80)
            || (src.len() < 4 && src[1] & 0xC0 == 0x80 && src[2] & 0xC0 == 0x80)
    } else {
        false
    }
}

/// Result of decoding the single UTF-8 sequence at the head of a byte slice.
enum DecodeOne {
    /// A valid codepoint.
    Char(i64),
    /// A valid lead byte but the slice is too short to hold the whole sequence.
    NeedMore,
    /// A malformed sequence (bad lead/continuation byte, overlong, surrogate,
    /// or above the Unicode max).
    Invalid,
}

/// Decode the UTF-8 sequence at the start of `src`, applying OTP's exact
/// validity rules (`erl_unicode.c` `analyze_utf8` / `copy_utf8_bin`):
/// rejects overlong forms, the surrogate range, and codepoints above U+10FFFF.
fn decode_one(src: &[u8]) -> DecodeOne {
    let b0 = src[0];
    if b0 & 0x80 == 0 {
        return DecodeOne::Char(b0 as i64);
    }
    if b0 & 0xE0 == 0xC0 {
        if src.len() < 2 {
            return DecodeOne::NeedMore;
        }
        if src[1] & 0xC0 != 0x80 || b0 < 0xC2 {
            return DecodeOne::Invalid;
        }
        let cp = (((b0 & 0x1F) as i64) << 6) | (src[1] & 0x3F) as i64;
        return DecodeOne::Char(cp);
    }
    if b0 & 0xF0 == 0xE0 {
        if src.len() < 3 {
            return DecodeOne::NeedMore;
        }
        if src[1] & 0xC0 != 0x80
            || src[2] & 0xC0 != 0x80
            || (b0 == 0xE0 && src[1] < 0xA0)
            || (b0 & 0x0F == 0x0D && src[1] & 0x20 != 0)
        {
            return DecodeOne::Invalid;
        }
        let cp =
            (((b0 & 0x0F) as i64) << 12) | (((src[1] & 0x3F) as i64) << 6) | (src[2] & 0x3F) as i64;
        return DecodeOne::Char(cp);
    }
    if b0 & 0xF8 == 0xF0 {
        if src.len() < 4 {
            return DecodeOne::NeedMore;
        }
        if src[1] & 0xC0 != 0x80
            || src[2] & 0xC0 != 0x80
            || src[3] & 0xC0 != 0x80
            || (b0 == 0xF0 && src[1] < 0x90)
            || (b0 & 0x07) > 0x04
            || ((b0 & 0x07) == 0x04 && (src[1] & 0x3F) > 0x0F)
        {
            return DecodeOne::Invalid;
        }
        let cp = (((b0 & 0x07) as i64) << 18)
            | (((src[1] & 0x3F) as i64) << 12)
            | (((src[2] & 0x3F) as i64) << 6)
            | (src[3] & 0x3F) as i64;
        return DecodeOne::Char(cp);
    }
    DecodeOne::Invalid
}

// ---------------------------------------------------------------------------
// unicode:bin_is_7bit/1
// ---------------------------------------------------------------------------

/// `unicode:bin_is_7bit(Binary) -> boolean()`
///
/// Returns `true` if every byte in `Binary` is less than 128 (i.e. fits in
/// 7-bit ASCII), `false` otherwise.
///
/// **Non-binary argument behaviour**: the OTP NIF (`erl_unicode.c:unicode_bin_is_7bit_1`)
/// calls `erts_get_aligned_binary_bytes` which returns NULL for non-binary inputs,
/// causing the BIF to return `am_false` -- NOT `badarg`. The spec says
/// `Binary :: binary()` but the implementation is permissive.  DREAM matches
/// the observable NIF behaviour: non-binaries return `false`.
///
/// OTP probe (OTP 29.0.5):
/// - `unicode:bin_is_7bit(<<1,2,127>>)` -> `true`
/// - `unicode:bin_is_7bit(<<1,2,128>>)` -> `false`
/// - `unicode:bin_is_7bit(<<>>)` -> `true`
/// - `unicode:bin_is_7bit(foo)` -> `false` (not badarg)
///
/// OTP source: `erts/emulator/beam/erl_unicode.c` `unicode_bin_is_7bit_1`;
/// `erts/emulator/beam/bif.tab` line 510.

#[dreamvm_bif_macro::bif(module = "unicode", name = "bin_is_7bit", arity = 1, cost = 1)]
pub fn bif_bin_is_7bit_1_selected<'call>(
    _call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(BinIs7BitSeed))
}

struct BinIs7BitSeed;

impl YieldingBifSeed for BinIs7BitSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(0))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(BinIs7BitContinuation {
            source: *source,
            length: None,
            offset: 0,
            result: true,
        }))
    }
}

struct BinIs7BitContinuation {
    source: YieldingRootId,
    length: Option<usize>,
    offset: usize,
    result: bool,
}

impl BinIs7BitContinuation {
    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        const WINDOW: usize = 32_768;
        let length = match self.length {
            Some(length) => length,
            None => {
                let Some(length) = context.binary_len(self.source)? else {
                    self.result = false;
                    self.length = Some(0);
                    return self.publish(context, 0);
                };
                self.length = Some(length);
                length
            }
        };
        let take = (length - self.offset).min(WINDOW);
        if take > 0 {
            let all_7bit = context
                .with_binary_window(self.source, self.offset, take, |bytes| {
                    bytes.iter().all(|byte| *byte < 128)
                })?
                .ok_or(YieldingResumeFailure::Projection)?;
            self.offset += take;
            self.result = all_7bit;
        }
        if !self.result || self.offset == length {
            self.publish(context, take)
        } else {
            Ok(YieldingBifStep::Yielded {
                reductions: u32::try_from(take.div_ceil(32))
                    .expect("one binary window has bounded length"),
            })
        }
    }
}

impl BinIs7BitContinuation {
    fn publish(
        &self,
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = self.result;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, roots| {
            debug_assert!(roots.is_empty());
            let value = builder.atom(erly_symbols::Atom::known(if result {
                "true"
            } else {
                "false"
            }))?;
            builder.select_result(value)
        })
        .map_err(|_| YieldingResumeFailure::Build)?;
        context.return_prepared_term_plan(plan)?;
        Ok(YieldingBifStep::Complete {
            reductions: u32::try_from(work.div_ceil(32))
                .expect("one binary window has bounded length"),
        })
    }
}

impl YieldingBifContinuation for BinIs7BitContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

// The two conversion NIFs share one retained-root walk. The loaded OTP
// unicode.beam owns /1 and /3; its /2 stubs are the only native boundary.

#[derive(Clone, Copy)]
enum SelectedUnicodeOutput {
    Binary,
    List,
}

struct SelectedUnicodeSeed {
    input: InEnc,
    output: SelectedUnicodeOutput,
}

impl YieldingBifSeed for SelectedUnicodeSeed {
    fn root_seed_count(&self) -> usize {
        3
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        match index {
            0 => Some(YieldingRootSeed::Argument(0)),
            1 | 2 => Some(YieldingRootSeed::Nil),
            _ => None,
        }
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [source, output, scratch] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedUnicodeContinuation {
            input: self.input,
            output_kind: self.output,
            source: *source,
            output: *output,
            scratch: *scratch,
            started: false,
            stack: Vec::new(),
            utf8: Vec::new(),
            codepoints: Vec::new(),
            pending: Vec::new(),
            phase: SelectedUnicodePhase::Walk,
            stop: None,
            rest: None,
            rest_unwind: 0,
            scratch_has_part: false,
            build_index: 0,
            build_started: false,
            fast_binary: None,
        }))
    }
}

#[derive(Clone, Copy)]
struct SelectedUnicodeFrame {
    root: YieldingRootId,
    /// True for a head of an outer list, even after this frame is advanced to
    /// its own tail. It controls source-tail reconstruction on failure.
    entered_as_head: bool,
    accepts_integer: bool,
    binary: Option<SelectedUnicodeBinary>,
}

#[derive(Clone, Copy)]
struct SelectedUnicodeBinary {
    len: usize,
    offset: usize,
    /// The lead byte's offset in this binary. None means carry from a prior
    /// binary leaf and an invalid completion leaves this whole binary intact.
    pending_start: Option<usize>,
    carry_prefix_len: usize,
}

#[derive(Clone, Copy)]
enum SelectedUnicodePhase {
    Walk,
    MakeRest,
    BuildOutput,
    WrapResult,
    Publish,
    PublishFastBinary,
}

#[derive(Clone, Copy)]
enum SelectedUnicodeReason {
    Error,
    Incomplete,
}

enum SelectedUnicodeRest {
    Whole,
    Binary { start: usize, len: usize },
    CarryOnly(Vec<u8>),
}

struct SelectedUnicodeStop {
    reason: SelectedUnicodeReason,
    source: SelectedUnicodeRest,
    /// OTP wraps a failed cross-binary completion as [Carry, Rest].
    carry_before_rest: Option<Vec<u8>>,
}

struct SelectedUnicodeContinuation {
    input: InEnc,
    output_kind: SelectedUnicodeOutput,
    source: YieldingRootId,
    output: YieldingRootId,
    scratch: YieldingRootId,
    started: bool,
    stack: Vec<SelectedUnicodeFrame>,
    utf8: Vec<u8>,
    codepoints: Vec<i64>,
    pending: Vec<u8>,
    phase: SelectedUnicodePhase,
    stop: Option<SelectedUnicodeStop>,
    rest: Option<YieldingRootId>,
    rest_unwind: usize,
    scratch_has_part: bool,
    build_index: usize,
    build_started: bool,
    fast_binary: Option<YieldingRootId>,
}

/// Maximum byte length for synchronous inline conversion of a flat binary
/// before trapping into the streaming continuation (Part C of bounded data operations).
const UNICODE_SLICE_BYTE_BUDGET: usize = 4000;

fn selected_unicode_body<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    output: SelectedUnicodeOutput,
) -> NativeOutcome<'call> {
    let prepared = (|| {
        // erl_unicode.c selects the encoding before it validates chardata.
        // UTF16/32 calls are intercepted by the selected interpreter and run
        // unicode.beam's *_int/2 body, as OTP's NIF trap does.
        let input = args
            .with_term_ref(1, |encoding| {
                let input = match encoding.as_atom()? {
                    Some(atom) if atom.as_str() == "latin1" => Ok(InEnc::Latin1),
                    Some(atom) if matches!(atom.as_str(), "utf8" | "unicode") => Ok(InEnc::Utf8),
                    _ => Err(ExceptionSpec::Badarg),
                };
                Ok::<_, dreamvm_term::RegionSetTermProjectionRejection>(input)
            })
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)??;
        let valid_input = args
            .with_term_ref(0, |data| {
                if data.is_nil() || data.with_cons(|_, _| ())?.is_some() {
                    return Ok(true);
                }
                Ok(data.bitstring_bit_len()?.is_some_and(|bits| bits % 8 == 0))
            })
            .map_err(crate::arith::selected_access_exception)?
            .map_err(crate::arith::selected_projection_exception)?;
        if !valid_input {
            return Err(ExceptionSpec::Badarg);
        }
        Ok::<_, ExceptionSpec>(SelectedUnicodeSeed { input, output })
    })();
    let seed = match prepared {
        Ok(seed) => seed,
        Err(error) => {
            return call
                .raise(error)
                .expect("unicode failure terminal available");
        }
    };

    let fast_work: Option<usize> = args
        .with_term_ref(0, |data| {
            match data.with_binary_bytes(|bytes| {
                let valid = bytes.len() <= UNICODE_SLICE_BYTE_BUDGET
                    && match seed.input {
                        InEnc::Latin1 => true,
                        InEnc::Utf8 => std::str::from_utf8(bytes).is_ok(),
                    };
                valid.then_some(bytes.len())
            }) {
                Ok(Some(Some(len))) => Some(len),
                _ => None,
            }
        })
        .ok()
        .flatten();

    match output {
        SelectedUnicodeOutput::Binary => {
            // Fast path 2 (characters_to_binary/2 on a flat binary <= 4000 bytes):
            // When input == InEnc::Utf8 (where in_enc == out_enc == utf8): if valid UTF-8,
            // return argument 0 directly via call.return_argument(args, 0) with zero copy/allocation.
            if seed.input == InEnc::Utf8 {
                if let Some(work) = fast_work {
                    call.charge_extra_reductions(SelectedUnicodeContinuation::reductions(work));
                    match call.return_argument(args, 0) {
                        Ok(outcome) => return outcome,
                        Err(rejection) => {
                            return call
                                .raise(crate::arith::selected_install_exception(rejection))
                                .expect("unicode failure terminal available");
                        }
                    }
                }
            }
        }
        SelectedUnicodeOutput::List => {
            // Fast path 1 (characters_to_list/2 on a flat binary <= 4000 bytes):
            // - InEnc::Latin1: build cons list directly in call.return_built from byte values in reverse
            //   without allocating UnicodeListTrapState or intermediate Vec<char>/Vec<u8>.
            // - InEnc::Utf8: if std::str::from_utf8(bytes) succeeds, build cons list directly from
            //   s.chars().rev() in call.return_built without allocating UnicodeListTrapState or intermediate Vec<char>/String.
            //   If invalid UTF-8, fall through to streaming trap path.
            if let Some(work) = fast_work {
                call.charge_extra_reductions(SelectedUnicodeContinuation::reductions(work));
                match call.return_built(args, &[], move |builder| {
                    let mut list = builder.nil()?;
                    let build_res = args.with_term_ref(0, |data| {
                        data.with_binary_bytes(|bytes| match seed.input {
                            InEnc::Latin1 => {
                                for &b in bytes.iter().rev() {
                                    let ch = builder.small(i64::from(b))?;
                                    list = builder.cons(ch, list)?;
                                }
                                Ok::<_, dreamvm_term::RegionSetTermBuildRejection>(())
                            }
                            InEnc::Utf8 => {
                                let s = std::str::from_utf8(bytes).map_err(|_| {
                                    dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm
                                })?;
                                for ch in s.chars().rev() {
                                    let cp = builder.small(i64::from(u32::from(ch)))?;
                                    list = builder.cons(cp, list)?;
                                }
                                Ok::<_, dreamvm_term::RegionSetTermBuildRejection>(())
                            }
                        })
                    });
                    match build_res {
                        Ok(Ok(Some(Ok(())))) => builder.select(list),
                        _ => Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm),
                    }
                }) {
                    Ok(outcome) => return outcome,
                    Err(rejection) => {
                        return call
                            .raise(crate::arith::selected_install_exception(rejection))
                            .expect("unicode failure terminal available");
                    }
                }
            }
        }
    }

    NativeOutcome::YieldingBifStart(YieldingBifStart::new(seed))
}

/// OTP's unicode:characters_to_binary/2 NIF, with a destination-owned result.

#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_binary", arity = 2, cost = 1)]
pub fn bif_characters_to_binary_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_unicode_body(call, args, SelectedUnicodeOutput::Binary)
}

/// OTP's unicode:characters_to_list/2 NIF, with a destination-owned result.

#[dreamvm_bif_macro::bif(module = "unicode", name = "characters_to_list", arity = 2, cost = 1)]
pub fn bif_characters_to_list_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_unicode_body(call, args, SelectedUnicodeOutput::List)
}

impl SelectedUnicodeContinuation {
    /// A character costs this slice two work units. OTP spends one unit per
    /// character converting and a fifth of a unit counting its size
    /// (`LOOP_FACTOR_SIMPLE` is five times `LOOP_FACTOR`), ten units a
    /// reduction: 1.2 units for the two work units, so 3 reductions per 50.
    fn reductions(work: usize) -> u32 {
        u32::try_from((work * 3).div_ceil(50)).expect("one Unicode slice has bounded work")
    }

    fn badarg(
        context: &mut YieldingResumeContext<'_>,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        context.raise_badarg()?;
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn start(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        let fast_binary = matches!(self.output_kind, SelectedUnicodeOutput::Binary)
            && context.binary_len(self.source)?.is_some();
        self.stack
            .try_reserve(1)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        let root = context.retain_root(self.source)?;
        self.stack.push(SelectedUnicodeFrame {
            root,
            entered_as_head: false,
            accepts_integer: false,
            binary: None,
        });
        if fast_binary {
            self.fast_binary = Some(self.source);
        }
        self.started = true;
        Ok(())
    }

    fn outer_tail_is_nil(
        &self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<bool, YieldingResumeFailure> {
        // OTP inspects CDR without consuming it (erl_unicode.c). The selected
        // list projection advances its source slot, so inspect a temporary
        // retained cursor instead of dropping the original following element.
        let probe = context.retain_root(self.stack[0].root)?;
        let singleton = match context.pop_list_root(probe) {
            Ok(YieldingListCell::Nil) => Ok(true),
            Ok(YieldingListCell::Cons { head }) => context.release_root(head).map(|()| false),
            Ok(YieldingListCell::Improper) => Ok(false),
            Err(error) => Err(error),
        };
        // Release the probe on both successful classification and refusal.
        // Every surviving source role stays in the original traversal stack.
        let released = context.release_root(probe);
        let singleton = singleton?;
        released?;
        Ok(singleton)
    }

    fn reserve_output(&mut self, input_bytes: usize) -> Result<(), YieldingResumeFailure> {
        match self.output_kind {
            SelectedUnicodeOutput::Binary => {
                let reserve = input_bytes
                    .checked_mul(4)
                    .and_then(|value| value.checked_add(4))
                    .ok_or(YieldingResumeFailure::Build)?;
                self.utf8
                    .try_reserve(reserve)
                    .map_err(|_| YieldingResumeFailure::Allocation)
            }
            SelectedUnicodeOutput::List => self
                .codepoints
                .try_reserve(input_bytes.saturating_add(1))
                .map_err(|_| YieldingResumeFailure::Allocation),
        }
    }

    /// All allocation is reserved before this is called within one input
    /// window, so consuming source bytes cannot be undone by a host refusal.
    fn push_codepoint(&mut self, cp: i64) {
        match self.output_kind {
            SelectedUnicodeOutput::Binary => {
                let ch = char::from_u32(cp as u32).expect("validated Unicode scalar");
                let mut encoded = [0_u8; 4];
                self.utf8
                    .extend_from_slice(ch.encode_utf8(&mut encoded).as_bytes());
            }
            SelectedUnicodeOutput::List => self.codepoints.push(cp),
        }
    }

    fn stop(
        &mut self,
        index: usize,
        reason: SelectedUnicodeReason,
        source: SelectedUnicodeRest,
        carry_before_rest: Option<Vec<u8>>,
    ) {
        self.stop = Some(SelectedUnicodeStop {
            reason,
            source,
            carry_before_rest,
        });
        self.rest_unwind = index;
        self.phase = SelectedUnicodePhase::MakeRest;
    }

    fn copy_binary_window(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        index: usize,
        work: &mut usize,
    ) -> Result<(), YieldingResumeFailure> {
        const WINDOW: usize = 4_096;
        let frame = self.stack[index];
        let Some(mut binary) = frame.binary else {
            return Err(YieldingResumeFailure::BackendInvariant);
        };
        if binary.offset == binary.len {
            if self.fast_binary != Some(frame.root) {
                context.release_root(frame.root)?;
            }
            self.stack.pop();
            // A leftover at a binary boundary is carried into the next leaf.
            *work += 1;
            return Ok(());
        }
        let take = (binary.len - binary.offset).min(WINDOW).min(WINDOW - *work);
        self.reserve_output(take)?;
        self.pending
            .try_reserve(4)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        context
            .with_binary_window(frame.root, binary.offset, take, |bytes| {
                for (local, &byte) in bytes.iter().enumerate() {
                    let offset = binary.offset + local;
                    if self.input == InEnc::Latin1 {
                        self.push_codepoint(i64::from(byte));
                        continue;
                    }
                    if self.pending.is_empty() {
                        if byte < 128 {
                            self.push_codepoint(i64::from(byte));
                            continue;
                        }
                        if utf8_len(byte) == 0 {
                            self.stop(
                                index,
                                SelectedUnicodeReason::Error,
                                SelectedUnicodeRest::Binary {
                                    start: offset,
                                    len: binary.len,
                                },
                                None,
                            );
                            *work += local + 1;
                            return;
                        }
                        binary.pending_start = Some(offset);
                    }
                    self.pending.push(byte);
                    match decode_one(&self.pending) {
                        DecodeOne::Char(cp) => {
                            self.push_codepoint(cp);
                            self.pending.clear();
                            binary.pending_start = None;
                        }
                        DecodeOne::NeedMore => {}
                        DecodeOne::Invalid => {
                            let carry = if binary.pending_start.is_none() {
                                // Preserve the exact earlier-leaf prefix and
                                // the current binary's original rest boundary.
                                Some(self.pending[..binary.carry_prefix_len].to_vec())
                            } else {
                                None
                            };
                            self.stop(
                                index,
                                SelectedUnicodeReason::Error,
                                SelectedUnicodeRest::Binary {
                                    start: binary.pending_start.unwrap_or(0),
                                    len: binary.len,
                                },
                                carry,
                            );
                            *work += local + 1;
                            return;
                        }
                    }
                }
                binary.offset += take;
                self.stack[index].binary = Some(binary);
                *work += take;
            })
            .map_err(|failure| match failure {
                YieldingResumeFailure::Allocation => YieldingResumeFailure::Projection,
                other => other,
            })?
            .ok_or(YieldingResumeFailure::Projection)?;
        Ok(())
    }

    fn walk(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        const WORK_PER_SLICE: usize = 4_096;
        if !self.started {
            self.start(context)?;
        }
        let mut work = 0;
        while work < WORK_PER_SLICE && matches!(self.phase, SelectedUnicodePhase::Walk) {
            let Some(index) = self.stack.len().checked_sub(1) else {
                if self.pending.is_empty() {
                    self.phase = if let Some(root) = self.fast_binary {
                        if context.binary_len(root)? == Some(self.utf8.len()) {
                            SelectedUnicodePhase::PublishFastBinary
                        } else {
                            SelectedUnicodePhase::BuildOutput
                        }
                    } else {
                        SelectedUnicodePhase::BuildOutput
                    };
                } else {
                    let pending = self.pending.clone();
                    let reason = if leftover_is_incomplete(&pending) {
                        SelectedUnicodeReason::Incomplete
                    } else {
                        SelectedUnicodeReason::Error
                    };
                    self.stop(0, reason, SelectedUnicodeRest::CarryOnly(pending), None);
                }
                break;
            };
            let frame = self.stack[index];
            if frame.binary.is_some() {
                self.copy_binary_window(context, index, &mut work)?;
                continue;
            }
            if let Some(len) = context.binary_len(frame.root)? {
                if matches!(self.output_kind, SelectedUnicodeOutput::Binary)
                    && index == 1
                    && frame.entered_as_head
                    && self.outer_tail_is_nil(context)?
                {
                    // erl_unicode.c unwraps [Binary] as its subject before
                    // checking whether the encoded bytes can be returned as
                    // the original binary with its full backing intact.
                    self.fast_binary = Some(frame.root);
                }
                self.stack[index].binary = Some(SelectedUnicodeBinary {
                    len,
                    offset: 0,
                    pending_start: None,
                    carry_prefix_len: self.pending.len(),
                });
                work += 1;
                continue;
            }
            if frame.accepts_integer {
                match context.integer_sign_magnitude(frame.root)? {
                    dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(cp)
                        if cp <= 0x10_FFFF
                            && codepoint_in_range(cp as i64)
                            && (self.input != InEnc::Latin1 || cp <= 255)
                            && self.pending.is_empty() =>
                    {
                        self.reserve_output(1)?;
                        self.push_codepoint(cp as i64);
                        context.release_root(frame.root)?;
                        self.stack.pop();
                        work += 1;
                        continue;
                    }
                    dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(_)
                    | dreamvm_term::RegionSetIntegerSignMagnitude::Negative(_)
                    | dreamvm_term::RegionSetIntegerSignMagnitude::PositiveOverflow
                    | dreamvm_term::RegionSetIntegerSignMagnitude::NegativeOverflow => {
                        self.stop(
                            index,
                            SelectedUnicodeReason::Error,
                            SelectedUnicodeRest::Whole,
                            (!self.pending.is_empty()).then(|| self.pending.clone()),
                        );
                        break;
                    }
                    _ => {}
                }
            }
            self.stack
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
            match context.pop_list_root(frame.root)? {
                YieldingListCell::Nil => {
                    context.release_root(frame.root)?;
                    self.stack.pop();
                }
                YieldingListCell::Cons { head } => {
                    self.stack[index].accepts_integer = false;
                    self.stack.push(SelectedUnicodeFrame {
                        root: head,
                        entered_as_head: true,
                        accepts_integer: true,
                        binary: None,
                    });
                }
                YieldingListCell::Improper => return Self::badarg(context, work),
            }
            work += 1;
        }
        if matches!(self.phase, SelectedUnicodePhase::Walk) {
            Ok(YieldingBifStep::Yielded {
                reductions: Self::reductions(work),
            })
        } else {
            self.resume_after_walk(context, work)
        }
    }

    fn make_rest(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut usize,
    ) -> Result<(), YieldingResumeFailure> {
        let stop = self
            .stop
            .as_ref()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if self.rest.is_none() {
            let root = match &stop.source {
                SelectedUnicodeRest::Whole => {
                    let frame = self
                        .stack
                        .get(self.rest_unwind)
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    context.retain_root(frame.root)?
                }
                SelectedUnicodeRest::Binary { start, len } => {
                    let frame = self
                        .stack
                        .get(self.rest_unwind)
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    if !self.scratch_has_part {
                        context.prepend_binary_part(
                            frame.root,
                            self.scratch,
                            *start as u64,
                            (len - start) as u64,
                        )?;
                        self.scratch_has_part = true;
                    }
                    let YieldingListCell::Cons { head } = context.pop_list_root(self.scratch)?
                    else {
                        return Err(YieldingResumeFailure::BackendInvariant);
                    };
                    self.scratch_has_part = false;
                    head
                }
                SelectedUnicodeRest::CarryOnly(bytes) => {
                    if !self.scratch_has_part {
                        let bytes =
                            with_current_category(AllocationCategory::Binary, || bytes.clone());
                        context.replace_root(self.scratch, &[], move |builder, roots| {
                            debug_assert!(roots.is_empty());
                            let binary =
                                builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                            builder.select_result(binary)
                        })?;
                        self.scratch_has_part = true;
                    }
                    context.retain_root(self.scratch)?
                }
            };
            self.rest = Some(root);
            *work += 1;
        }
        while self.rest_unwind > 0 && *work < 64 {
            let child = self.stack[self.rest_unwind];
            if child.entered_as_head {
                let parent = self.stack[self.rest_unwind - 1];
                let rest = self.rest.ok_or(YieldingResumeFailure::BackendInvariant)?;
                context.replace_root(rest, &[rest, parent.root], |builder, roots| {
                    let head =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let tail =
                        builder.existing(roots.get(1).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let list = builder.cons(head, tail)?;
                    builder.select_result(list)
                })?;
            }
            self.rest_unwind -= 1;
            *work += 1;
        }
        if self.rest_unwind > 0 {
            return Ok(());
        }
        if let Some(carry) = self
            .stop
            .as_ref()
            .and_then(|stop| stop.carry_before_rest.as_ref())
        {
            let carry = carry.clone();
            let rest = self.rest.ok_or(YieldingResumeFailure::BackendInvariant)?;
            context.replace_root(rest, &[rest], move |builder, roots| {
                let old_rest = builder.existing(
                    roots
                        .get(0)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let carry = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(carry))?;
                let nil = builder.nil()?;
                let tail = builder.cons(old_rest, nil)?;
                let list = builder.cons(carry, tail)?;
                builder.select_result(list)
            })?;
            self.stop
                .as_mut()
                .ok_or(YieldingResumeFailure::BackendInvariant)?
                .carry_before_rest = None;
            *work += 1;
        }
        self.phase = SelectedUnicodePhase::BuildOutput;
        Ok(())
    }

    fn build_output(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        work: &mut usize,
    ) -> Result<(), YieldingResumeFailure> {
        match self.output_kind {
            SelectedUnicodeOutput::Binary => {
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(self.utf8.len())
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                bytes.extend_from_slice(&self.utf8);
                context.replace_root(self.output, &[], move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let binary = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(bytes))?;
                    builder.select_result(binary)
                })?;
                self.phase = SelectedUnicodePhase::WrapResult;
                *work += 1;
            }
            SelectedUnicodeOutput::List => {
                if !self.build_started {
                    self.build_index = self.codepoints.len();
                    self.build_started = true;
                }
                if self.build_index == 0 {
                    self.phase = SelectedUnicodePhase::WrapResult;
                    return Ok(());
                }
                // The selected destination admits bounded cons plans up to
                // 64 cells. Keep each publication within that existing bound.
                let from = self.build_index.saturating_sub(64);
                let chunk_len = self.build_index - from;
                let chunk = &self.codepoints[from..self.build_index];
                context.replace_root(self.output, &[self.output], move |builder, roots| {
                    let mut tail =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    for &cp in chunk.iter().rev() {
                        let head = builder.small(cp)?;
                        tail = builder.cons(head, tail)?;
                    }
                    builder.select_result(tail)
                })?;
                self.build_index = from;
                *work += chunk_len;
                if self.build_index == 0 {
                    self.phase = SelectedUnicodePhase::WrapResult;
                }
            }
        }
        Ok(())
    }

    fn wrap_result(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<(), YieldingResumeFailure> {
        if let Some(stop) = &self.stop {
            let rest = self.rest.ok_or(YieldingResumeFailure::BackendInvariant)?;
            let reason = match stop.reason {
                SelectedUnicodeReason::Error => "error",
                SelectedUnicodeReason::Incomplete => "incomplete",
            };
            context.replace_root(self.output, &[self.output, rest], move |builder, roots| {
                let partial = builder.existing(
                    roots
                        .get(0)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let rest = builder.existing(
                    roots
                        .get(1)
                        .ok_or(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let reason = builder.atom(erly_symbols::Atom::known(reason))?;
                let tuple = builder.tuple(&[reason, partial, rest])?;
                builder.select_result(tuple)
            })?;
        }
        self.phase = SelectedUnicodePhase::Publish;
        Ok(())
    }

    fn resume_after_walk(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
        mut work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        while work < 4_096 {
            match self.phase {
                SelectedUnicodePhase::Walk => return self.walk(context),
                SelectedUnicodePhase::MakeRest => self.make_rest(context, &mut work)?,
                SelectedUnicodePhase::BuildOutput => self.build_output(context, &mut work)?,
                SelectedUnicodePhase::WrapResult => {
                    self.wrap_result(context)?;
                    work += 1;
                }
                SelectedUnicodePhase::Publish => {
                    context.return_root(self.output)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions(work),
                    });
                }
                SelectedUnicodePhase::PublishFastBinary => {
                    let root = self
                        .fast_binary
                        .ok_or(YieldingResumeFailure::BackendInvariant)?;
                    context.return_root(root)?;
                    return Ok(YieldingBifStep::Complete {
                        reductions: Self::reductions(work),
                    });
                }
            }
        }
        Ok(YieldingBifStep::Yielded {
            reductions: Self::reductions(work),
        })
    }
}

impl YieldingBifContinuation for SelectedUnicodeContinuation {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = match self.phase {
            SelectedUnicodePhase::Walk => self.walk(context),
            _ => self.resume_after_walk(context, 0),
        };
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

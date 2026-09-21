//! The process-local BEAM exception value and its owned transfer form.
//!
//! Prebuilt constructors match OTP's expanded reasons and reason-code indices
//! from `erts/emulator/beam/error.h` and `beam_common.c::expand_error_value`.
//! Generic [`Exception::error`], [`Exception::exit`], and [`Exception::throw`]
//! preserve an arbitrary reason term.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{ExecutionWord, OwnedTermCohort};

use crate::class::Class;
use crate::flags::ExceptionFlags;
use crate::stack_trace::StackTrace;

/// The runtime exception value.
///
/// Process-local: set on raise, cleared on catch. Carries the exception
/// class, packed `freason` flags, the reason term, and the raw stack trace.
///
/// Prefer the named constructors for OTP prebuilt reasons and the generic
/// [`Self::error`], [`Self::exit`], or [`Self::throw`] constructors for
/// arbitrary terms.
#[derive(Debug, Clone, PartialEq)]
pub struct Exception {
    /// The exception class.
    pub class: Class,
    /// Packed `freason` flags (OTP `EXF_*` bits and pre-built code index).
    pub flags: ExceptionFlags,
    /// The exception reason term (the `fvalue` on OTP's `Process` struct).
    pub value: Term,
    /// The raw stack trace, captured at raise time.
    pub stack_trace: StackTrace,
    /// The argument list to substitute for the arity of the *top* stacktrace
    /// frame, set by `erlang:error/2` and `erlang:error/3`.
    ///
    /// OTP carries this in the `{Reason, Args}` `fvalue` under the
    /// `EXF_ARGLIST` flag; `save_stacktrace` (`beam_common.c:477-494`) splits
    /// it so `Reason` stays the caught value and `Args` becomes the top frame's
    /// argument list (`build_stacktrace`, `beam_common.c:1247-1252`). DREAM
    /// keeps the split apart: `value` is `Reason`, and this holds `Args`. `None`
    /// for every other exception, where the top frame reports the function
    /// arity as usual. The accompanying flag bit is
    /// [`ExceptionFlags::FLAG_ARGLIST`](crate::ExceptionFlags::FLAG_ARGLIST).
    ///
    /// Boxed: `Exception` is the `Err` variant returned from every BIF, so it
    /// stays on the hot path and must remain small. The arglist is `None` for
    /// all but the rare `error/2`/`error/3` call, so the box keeps the
    /// common-case `Exception` pointer-sized here and only allocates on the
    /// rare arglist path.
    pub top_frame_args: Option<Box<Term>>,
    /// A synthesised top stack frame to prepend BEFORE the raise-site frame
    /// when materialising the stacktrace.
    ///
    /// Used when DREAM raises from a runtime path that bypasses the BEAM
    /// callee frame OTP would normally report. Missing dispatch routes are
    /// the main case: OTP's `call_error_handler` (`beam_emu.c`) routes a
    /// missing `call_ext`/`apply` through
    /// `error_handler:undefined_function/3`, whose stacktrace starts with
    /// `{Module, Function, Args, []}` for the MFA the runtime failed to
    /// resolve. Intercepts such as `init:stop/1` use the same slot for
    /// badarg raised outside the callee bytecode.
    ///
    /// `None` for ordinary exceptions whose top frame is recovered from the
    /// live instruction pointer.
    ///
    /// The tuple is `(Module, Function, ArgsOrArity)`. Materialisation uses an
    /// empty location list for this synthetic frame, matching the shape OTP
    /// uses when no source location is available.
    ///
    /// Boxed so the common-case `None` keeps `Exception` pointer-sized,
    /// matching the same trade-off as `top_frame_args`.
    pub synthetic_top_frame: Option<Box<(Term, Term, Term)>>,
    /// A fully assembled innermost stack frame, emitted verbatim.
    ///
    /// [`Self::synthetic_top_frame`] covers every frame OTP reports as an MFA,
    /// which is almost all of them. A few are not MFA-shaped at all:
    /// `error_handler:crash(Fun, Args)` builds `{Fun, Args, []}` for a local
    /// fun whose module has no current generation
    /// (`lib/kernel/src/error_handler.erl`), a three-element frame naming the
    /// fun VALUE where an MFA frame would name a module and a function. This
    /// slot carries such a frame already built.
    ///
    /// At most one of the two is set. `None` for every ordinary exception.
    ///
    /// Boxed for the same reason [`Self::top_frame_args`] is.
    pub prebuilt_top_frame: Option<Box<Term>>,
    /// Materialised stacktrace term captured at the uncaught-raise site, in
    /// OTP's `[{M, F, Args_or_Arity, Loc}, ...]` shape.
    ///
    /// Set by `raise_exception` when no catch frame is found AND
    /// `exc.class == Error`, so the exception bubbling up through any
    /// `apply_fun` re-throws carries the *original* stack to the
    /// scheduler. The scheduler reads it at exit-propagation time and
    /// builds the exit reason as `{value, captured_stack}` -- mirroring
    /// OTP `beam_common.c::handle_error`'s `terminate_proc` with
    /// `{Value, Stack}` for error class.
    ///
    /// Capturing at raise (not in the scheduler) keeps the wrap idempotent
    /// across re-throws and preserves the *innermost* stack (the frames at
    /// raise time are the ones that name the failure site); a re-throw
    /// from an outer dispatch_loop would have a shallower stack with no
    /// diagnostic value.
    ///
    /// `None` for the common in-flight case (caught, throw / exit class,
    /// uncaught but not yet bubbled to the top). Boxed to keep the
    /// `Exception` hot path pointer-sized; the stack list itself is the
    /// only large allocation here.
    pub captured_stack: Option<Box<Term>>,

    /// EEP-54 `error_info` map carried by `erlang:error/3`.
    ///
    /// When set, `build_stacktrace` prepends `{error_info, Map}` to the
    /// Extra proplist of the *top* stacktrace frame, producing
    /// `{M, F, Args, [{error_info, Map}]}` instead of `{M, F, Args, []}`.
    ///
    /// OTP stores this in `c_p->fvalue` as `{Reason, Args, error_info}` under
    /// `EXC_ERROR_3 = EXC_ERROR | EXF_ARGLIST | EXF_HAS_EXT_INFO`
    /// (`error.h:126`). `save_stacktrace` (`beam_common.c:1030-1051`) lifts
    /// it into `c_p->ftrace` as `{StackBig, Args, [{error_info, Map}]}`.
    /// `build_stacktrace` (`beam_common.c:1253,1285`) passes it to
    /// `erts_build_mfa_item` as the `loc` argument for the top frame only;
    /// deeper frames always receive `NIL`.
    ///
    /// DREAM keeps the split apart: `value` is `Reason`, `top_frame_args`
    /// is `Args`, and this field is `Some(Map)` when the options list
    /// contained a valid `{error_info, #{...}}` entry. `None` for every
    /// other exception.
    ///
    /// Boxed so the common-case `None` keeps `Exception` pointer-sized,
    /// matching the same trade-off as `top_frame_args`.
    pub top_frame_error_info: Option<Box<Term>>,

    /// A caller-supplied stacktrace term to re-raise *verbatim*, set only by
    /// `erlang:raise/3` (the `raw_raise` opcode and the `bif_raise_3` BIF).
    ///
    /// OTP's `raise_3` (`bif.c:1539`) takes a `Stacktrace` argument and stores
    /// it as the process's `ftrace`: when the trace fits within
    /// `erts_backtrace_depth` it is stored *unchanged* (`c_p->ftrace =
    /// stacktrace`, line 1634); a deeper trace is truncated to the depth. The
    /// later `try ... catch C:R:S` (or `build_stacktrace`) then returns this
    /// exact term, so wrappers that catch an exception and re-raise it with a
    /// doctored trace are preserved. Without this, DREAM rebuilds the trace
    /// from the live call stack and the caller-supplied term is lost.
    ///
    /// `Some(Trace)` only on the `raise/3` path; `None` for every
    /// runtime-generated exception, where the stacktrace is built from the
    /// live call stack at raise time. Boxed to keep the common-case
    /// `Exception` pointer-sized, matching the other materialised-term slots.
    pub provided_stacktrace: Option<Box<Term>>,

    /// Omit the live raise-site (running-`ip`) frame when materialising the
    /// stacktrace.
    ///
    /// Set only when a dispatch failure (`undef`) is raised at a TAIL-call
    /// site -- `call_ext_only`, `call_fun_last`, the `apply`-last forms, and
    /// the tail `apply/2,3` intercepts. A tail call does NOT save the caller's
    /// continuation pointer (BEAM emits `i_call_ext_only` / `i_call_fun_last`,
    /// which reuse the current frame's CP rather than pushing a new one), so
    /// the calling function is gone from the stack by the time the missing
    /// callee raises `undef`. OTP's `build_stacktrace` therefore reports
    /// `[{M, F, A, []} | CallerOfTheTailCaller...]` with the tail-caller's own
    /// frame absent.
    ///
    /// DREAM keeps the running position in `cur_module`/`process.ip` separate
    /// from the saved-CP `call_stack`, so the raise-site frame would otherwise
    /// be pushed unconditionally. This flag suppresses it for the tail-undef
    /// case, matching C BEAM byte-for-byte. The synthesised callee MFA
    /// (`synthetic_top_frame`) still leads the trace; only the discarded
    /// tail-caller frame is dropped.
    ///
    /// `false` for every non-tail dispatch (the caller's CP IS live, so its
    /// frame must appear) and for every exception that is not a dispatch
    /// failure (inline opcodes such as `badmatch` / `badarith` raise from
    /// within the running function, which stays on the stack).
    pub omit_raise_site_frame: bool,
}

/// Presence schema for the ordered term roles in one owned exception.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnedExceptionTermLayout {
    top_frame_args: bool,
    synthetic_top_frame: bool,
    prebuilt_top_frame: bool,
    captured_stack: bool,
    top_frame_error_info: bool,
    provided_stacktrace: bool,
}

/// Why an exception role layout cannot represent one resident holder.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedExceptionTermLayoutRejection {
    /// Synthetic MFA fields and a prebuilt top frame are mutually exclusive.
    ConflictingTopFrame,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedExceptionTermLayout {
    /// Describe exactly which optional term roles follow the required value.
    ///
    /// # Errors
    ///
    /// Returns [`OwnedExceptionTermLayoutRejection::ConflictingTopFrame`] when
    /// both the synthetic MFA form and the prebuilt non-MFA form are present.
    pub fn new(
        top_frame_args: bool,
        synthetic_top_frame: bool,
        prebuilt_top_frame: bool,
        captured_stack: bool,
        top_frame_error_info: bool,
        provided_stacktrace: bool,
    ) -> Result<Self, OwnedExceptionTermLayoutRejection> {
        if synthetic_top_frame && prebuilt_top_frame {
            return Err(OwnedExceptionTermLayoutRejection::ConflictingTopFrame);
        }
        Ok(Self {
            top_frame_args,
            synthetic_top_frame,
            prebuilt_top_frame,
            captured_stack,
            top_frame_error_info,
            provided_stacktrace,
        })
    }

    /// Number of ordered term roles represented by this schema.
    #[must_use]
    pub fn term_count(self) -> usize {
        1 + usize::from(self.top_frame_args)
            + 3 * usize::from(self.synthetic_top_frame)
            + usize::from(self.prebuilt_top_frame)
            + usize::from(self.captured_stack)
            + usize::from(self.top_frame_error_info)
            + usize::from(self.provided_stacktrace)
    }

    fn role_at(self, ordinal: usize) -> Option<OwnedExceptionTermRole> {
        if ordinal == 0 {
            return Some(OwnedExceptionTermRole::Value);
        }
        let mut current = 1;
        if self.top_frame_args {
            if ordinal == current {
                return Some(OwnedExceptionTermRole::TopFrameArgs);
            }
            current += 1;
        }
        if self.synthetic_top_frame {
            if (current..current + 3).contains(&ordinal) {
                return Some(match ordinal - current {
                    0 => OwnedExceptionTermRole::SyntheticModule,
                    1 => OwnedExceptionTermRole::SyntheticFunction,
                    _ => OwnedExceptionTermRole::SyntheticArgsOrArity,
                });
            }
            current += 3;
        }
        for (present, role) in [
            (
                self.prebuilt_top_frame,
                OwnedExceptionTermRole::PrebuiltTopFrame,
            ),
            (self.captured_stack, OwnedExceptionTermRole::CapturedStack),
            (
                self.top_frame_error_info,
                OwnedExceptionTermRole::TopFrameErrorInfo,
            ),
            (
                self.provided_stacktrace,
                OwnedExceptionTermRole::ProvidedStacktrace,
            ),
        ] {
            if present {
                if ordinal == current {
                    return Some(role);
                }
                current += 1;
            }
        }
        None
    }
}

/// Why an owned exception did not match its term-role schema.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnedExceptionConstructionRejection {
    /// Number of values required by the schema.
    pub expected: usize,
    /// Number of values in the validated one-backing cohort.
    pub observed: usize,
}

/// Typed role of one consumed owned-exception term.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedExceptionTermRole {
    /// Escaping exception reason.
    Value,
    /// Optional top-frame argument list.
    TopFrameArgs,
    /// Synthetic top-frame module.
    SyntheticModule,
    /// Synthetic top-frame function.
    SyntheticFunction,
    /// Synthetic top-frame arguments or arity.
    SyntheticArgsOrArity,
    /// Optional preassembled non-MFA top frame.
    PrebuiltTopFrame,
    /// Optional already materialized caught stack.
    CapturedStack,
    /// Optional EEP-54 error-info map.
    TopFrameErrorInfo,
    /// Optional caller-provided stacktrace.
    ProvidedStacktrace,
}

/// Typed allocation-free role decoder for one complete exception cohort.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct OwnedExceptionTermRoleIter {
    layout: OwnedExceptionTermLayout,
    ordinal: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Iterator for OwnedExceptionTermRoleIter {
    type Item = OwnedExceptionTermRole;

    fn next(&mut self) -> Option<Self::Item> {
        let role = self.layout.role_at(self.ordinal)?;
        self.ordinal += 1;
        Some(role)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.layout.term_count().saturating_sub(self.ordinal);
        (remaining, Some(remaining))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ExactSizeIterator for OwnedExceptionTermRoleIter {}

/// Fixed resident storage for every possible exception term role.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub const RESIDENT_EXCEPTION_TERM_CAPACITY: usize = 8;

/// Scalar metadata retained while the one-backing cohort installs.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResidentExceptionInstallMetadata {
    class: Class,
    flags: ExceptionFlags,
    stack_trace: StackTrace,
    omit_raise_site_frame: bool,
    layout: OwnedExceptionTermLayout,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentExceptionInstallMetadata {
    /// Prepare one opcode-local binary-construction failure with EEP-54 data.
    ///
    /// The atomic transaction supplies the reason atom and complete
    /// `error_info` map. The live interpreted frame remains the exact raise
    /// site, while the metadata marks the map as top-frame extended info.
    #[must_use]
    pub fn binary_construction_failure(system_limit: bool) -> Self {
        let reason_code = if system_limit { 15 } else { 3 };
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error()
                .with_reason_code(reason_code)
                .with_bits(ExceptionFlags::FLAG_HAS_EXT_INFO),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, true, false)
                .expect("binary failure value and error-info roles cannot conflict"),
        }
    }

    /// Prepare one generic value-only OTP `error:Reason` terminal.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed value-only layout conflicts with itself,
    /// which is an internal constructor invariant.
    #[must_use]
    pub fn yielding_error() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::new()
                .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, false, false)
                .expect("a value-only generic error layout cannot conflict"),
        }
    }

    /// Prepare one structured streaming-hash private-NIF error.
    ///
    /// The atomic transaction supplies the raw reason followed by the exact
    /// private module, function, and original argument list. The synthetic
    /// frame has empty location information. The yielding intercept has
    /// already returned from the Erlang stub, so the remaining live frames are
    /// callers and must remain behind this synthetic private-NIF frame.
    #[must_use]
    pub fn crypto_hash_private_nif_error() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error(),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, true, false, false, false, false)
                .expect("a crypto private-NIF synthetic frame cannot conflict"),
        }
    }

    /// Prepare one value-only OTP `error:badarg` yielding terminal.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed value-only layout conflicts with itself,
    /// which is an internal constructor invariant.
    #[must_use]
    pub fn yielding_badarg() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(3),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, false, false)
                .expect("a value-only badarg layout cannot conflict"),
        }
    }

    /// Prepare one yielding BIF `badarg` with EEP-54 `badopt` cause data.
    #[must_use]
    pub fn yielding_badopt() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error()
                .with_reason_code(3)
                .with_bits(ExceptionFlags::FLAG_HAS_EXT_INFO),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, true, false)
                .expect("a badopt value and error-info layout cannot conflict"),
        }
    }

    /// Prepare one opcode-local OTP `error:{badfun, Value}` terminal.
    ///
    /// The atomic transaction supplies the complete reason tuple. The live
    /// interpreted frame is already the exact raise site, so this metadata
    /// adds no synthetic frame and never omits the caller for a tail opcode.
    #[must_use]
    pub fn call_fun_badfun() -> Self {
        Self::call_fun_error(10)
    }

    /// Prepare one opcode-local OTP `error:{badarity, {Fun, Args}}` terminal.
    ///
    /// The atomic transaction supplies the complete reason tuple. The live
    /// interpreted frame is already the exact raise site, so this metadata
    /// adds no synthetic frame and never omits the caller for a tail opcode.
    #[must_use]
    pub fn call_fun_badarity() -> Self {
        Self::call_fun_error(11)
    }

    /// Prepare one opcode-local OTP `error:{badmatch, Value}` terminal.
    ///
    /// The atomic transaction supplies the complete reason tuple. Reason code
    /// 5 is OTP's `EXC_BADMATCH`; the current interpreted frame remains the
    /// exact raise site and no synthetic BIF metadata is added.
    #[must_use]
    pub fn opcode_badmatch() -> Self {
        Self::map_error(5)
    }

    /// Prepare one opcode-local OTP `error:{badmap, Value}` terminal.
    ///
    /// The atomic transaction supplies the complete reason tuple. Reason code
    /// 18 is OTP's `EXC_BADMAP`; the current interpreted frame remains the
    /// exact raise site and no synthetic BIF metadata is added.
    #[must_use]
    pub fn map_badmap() -> Self {
        Self::map_error(18)
    }

    /// Prepare one opcode-local OTP `error:{badkey, Key}` terminal.
    ///
    /// The atomic transaction supplies the complete reason tuple. Reason code
    /// 19 is OTP's `EXC_BADKEY`; the current interpreted frame remains the
    /// exact raise site and no synthetic BIF metadata is added.
    #[must_use]
    pub fn map_badkey() -> Self {
        Self::map_error(19)
    }

    fn map_error(reason_code: u8) -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(reason_code),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, false, false)
                .expect("a value-only map error layout cannot conflict"),
        }
    }

    fn call_fun_error(reason_code: u8) -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(reason_code),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, false, false)
                .expect("a value-only call-fun error layout cannot conflict"),
        }
    }

    /// Prepare one OTP `error:badarg` with a synthetic BIF top frame.
    ///
    /// The atomic transaction supplies the reason, synthetic module,
    /// function, argument list, and EEP-54 error-info map in that exact role
    /// order. This is the shared resident form for BIF and runtime-intercept
    /// argument failures that raise outside a BEAM callee frame.
    ///
    /// # Panics
    ///
    /// Panics if the fixed synthetic-frame role schema is invalid.
    #[must_use]
    pub fn bif_badarg_with_synthetic_frame() -> Self {
        Self::bif_error_with_synthetic_frame(3)
    }

    /// Prepare OTP `error:function_clause` with the failing argument list on
    /// the live raise-site frame.
    ///
    /// The atomic transaction supplies the reason atom followed by one list of
    /// the exact X-register arguments. The interpreter's ordinary frame walk
    /// supplies the function identity and source location, so this schema does
    /// not add a second synthetic frame.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed value-plus-arguments role schema conflicts
    /// internally.
    #[must_use]
    pub fn function_clause_with_top_frame_args() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(6),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(true, false, false, false, false, false)
                .expect("a function-clause argument layout cannot conflict"),
        }
    }

    /// Prepare one selected stateless-BIF error with an exact synthetic frame.
    ///
    /// `reason_code` is the pinned OTP error-table index. Contained Rust
    /// panics use the ordinary catchable error-class shape here; OTP's panic
    /// flag is reserved for uncatchable process termination.
    ///
    /// # Panics
    ///
    /// Panics if the fixed synthetic-frame role schema is invalid or the
    /// reason index is outside OTP's representable non-reserved range.
    #[must_use]
    pub fn bif_error_with_synthetic_frame(reason_code: u8) -> Self {
        let flags = ExceptionFlags::generic_error().with_reason_code(reason_code);
        Self {
            class: Class::Error,
            flags,
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, true, false, false, true, false)
                .expect("a synthetic MFA frame cannot conflict with a prebuilt frame"),
        }
    }

    /// Prepare one selected BIF `badarg` with an exact synthetic frame and
    /// EEP-54 `badopt` extended information.
    #[must_use]
    pub fn bif_badopt_with_synthetic_frame() -> Self {
        let flags = ExceptionFlags::generic_error()
            .with_reason_code(3)
            .with_bits(ExceptionFlags::FLAG_HAS_EXT_INFO);
        Self {
            class: Class::Error,
            flags,
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, true, false, false, true, false)
                .expect("a synthetic badopt frame cannot conflict with extended information"),
        }
    }

    /// Prepare one `exit` terminal with an exact synthetic BIF frame.
    ///
    /// The atomic transaction supplies the reason, synthetic module,
    /// function, and original argument list. This is the resident form used
    /// when a process-aware BIF rejects a call before entering any callee
    /// frame, such as the `calling_self` system-request boundary.
    #[must_use]
    pub fn bif_exit_with_synthetic_frame() -> Self {
        Self {
            class: Class::Exit,
            flags: ExceptionFlags::new().with_bits(ExceptionFlags::FLAG_SAVETRACE),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, true, false, false, false, false)
                .expect("an exit synthetic MFA frame cannot conflict"),
        }
    }

    /// Prepare OTP `error:undef` with one synthetic missing-MFA frame.
    ///
    /// The atomic transaction supplies the reason, module, function, and
    /// argument-list roles. Unlike a BIF argument failure, undef carries no
    /// EEP-54 `error_info` map.
    #[must_use]
    pub fn undef_with_synthetic_frame() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(9),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, true, false, false, false, false)
                .expect("an undef synthetic MFA frame cannot conflict"),
        }
    }

    /// Prepare OTP `error:undef` for a tail call to one missing synthetic MFA.
    ///
    /// The supplied term roles are identical to
    /// [`Self::undef_with_synthetic_frame`]. The only difference is that the
    /// live raise-site frame is omitted because the tail caller has already
    /// discarded its continuation.
    #[must_use]
    pub fn undef_with_synthetic_frame_omitting_raise_site() -> Self {
        let mut metadata = Self::undef_with_synthetic_frame();
        metadata.omit_raise_site_frame = true;
        metadata
    }

    /// Prepare OTP `error:undef` with one prebuilt undefined-lambda frame.
    ///
    /// The atomic transaction supplies the reason and complete
    /// `{Fun, Args, []}` frame. Unlike a missing MFA, an unavailable local fun
    /// is reported through `error_handler:undefined_lambda/3`, whose terminal
    /// frame names the fun value rather than a module and function pair.
    #[must_use]
    pub fn undef_with_prebuilt_lambda_frame() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(9),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, true, false, false, false)
                .expect("an undef lambda frame cannot conflict"),
        }
    }

    /// Prepare a tail-call variant of one undefined-lambda terminal.
    ///
    /// The prebuilt `{Fun, Args, []}` frame remains the top frame. Only the
    /// discarded live tail caller is omitted from the remaining stacktrace.
    #[must_use]
    pub fn undef_with_prebuilt_lambda_frame_omitting_raise_site() -> Self {
        let mut metadata = Self::undef_with_prebuilt_lambda_frame();
        metadata.omit_raise_site_frame = true;
        metadata
    }

    /// Prepare metadata for one freshly built generic exception reason.
    ///
    /// This is the destination-resident equivalent of [`Exception::error`],
    /// [`Exception::exit`], and [`Exception::throw`]. It carries no reason
    /// value: the exact process transaction supplies that sole live role.
    ///
    /// # Panics
    ///
    /// Panics if the internal value-only role schema is invalid.
    #[must_use]
    pub fn fresh_reason(class: Class) -> Self {
        let flags = match class {
            Class::Error => ExceptionFlags::generic_error(),
            Class::Exit => ExceptionFlags::new().with_bits(ExceptionFlags::FLAG_SAVETRACE),
            Class::Throw => ExceptionFlags::new()
                .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_THROWN),
        };
        Self {
            class,
            flags,
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, false, false)
                .expect("a value-only exception layout cannot conflict"),
        }
    }

    /// Prepare one compiler-internal re-raise with a provided stacktrace.
    ///
    /// The process already owns both the reason and the caught trace. The
    /// interpreter copies those two owner-qualified words into this exact
    /// value-plus-provided-trace schema without allocating or rebuilding the
    /// trace, matching OTP's `i_raise` preservation of `ftrace`.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed value-plus-provided-trace layout conflicts
    /// internally. That layout is constant and accepts no caller geometry.
    #[must_use]
    pub fn reraised_with_provided_stacktrace(class: Class) -> Self {
        let flags = match class {
            Class::Error => ExceptionFlags::generic_error(),
            Class::Exit => ExceptionFlags::new().with_bits(ExceptionFlags::FLAG_SAVETRACE),
            Class::Throw => ExceptionFlags::new()
                .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_THROWN),
        };
        Self {
            class,
            flags,
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, false, true)
                .expect("a value and provided trace cannot conflict"),
        }
    }

    /// Prepare the fixed OTP `error:system_limit` metadata used when a
    /// consumed native-resume transaction cannot publish its requested value.
    ///
    /// The scheduler must supply the exact destination-resolved
    /// `system_limit` atom word as the sole live output. This constructor
    /// carries no term, atom-table, heap, or publication authority.
    ///
    /// # Panics
    ///
    /// Panics if the internal value-only role schema is invalid.
    #[must_use]
    pub fn resume_system_limit() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::new()
                .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG)
                .with_reason_code(15),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, false, false)
                .expect("a value-only exception layout cannot conflict"),
        }
    }

    /// Prepare one allocation-free emergency `error:nil` terminal.
    ///
    /// This is the final defined terminal when the destination atom table
    /// cannot resolve `system_limit` after a native recipe has already been
    /// consumed. Its sole value is the exact owner-minted nil word, so it
    /// cannot allocate, fail atom admission, or retain a foreign owner.
    ///
    /// # Panics
    ///
    /// Panics if the internal value-only role schema is invalid.
    #[must_use]
    pub fn resume_emergency_nil() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::new()
                .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::new(false, false, false, false, false, false)
                .expect("a value-only exception layout cannot conflict"),
        }
    }

    /// Exact number of unpublished output slots required by this exception.
    #[must_use]
    pub fn term_count(&self) -> usize {
        self.layout.term_count()
    }

    /// Decode the complete semantic role order without exposing value slots.
    #[must_use]
    pub fn roles(&self) -> OwnedExceptionTermRoleIter {
        OwnedExceptionTermRoleIter {
            layout: self.layout,
            ordinal: 0,
        }
    }

    /// Join the atomic install outputs to their opaque resident owner.
    ///
    /// `installed` is a fixed inline array. Only the schema prefix is live;
    /// every remaining entry is an inert owner-minted placeholder supplied by
    /// the exact scheduler transaction.
    ///
    /// # Panics
    ///
    /// Panics if any inactive tail entry differs from the transaction's exact
    /// owner-minted nil word.
    #[must_use]
    pub fn finish_installed(
        self,
        installed: [ExecutionWord; RESIDENT_EXCEPTION_TERM_CAPACITY],
        owner_nil: ExecutionWord,
    ) -> ResidentException {
        self.finish_array(installed, owner_nil)
    }

    /// Join one exact owner-minted scalar value to a value-only exception.
    ///
    /// This is the infallible failure terminal used after a native resume
    /// recipe is consumed but no requested destination value committed. It is
    /// deliberately separate from [`Self::finish_installed`], whose sole
    /// production caller follows a complete OwnedTerm cohort commit.
    ///
    /// # Panics
    ///
    /// Panics if the metadata does not describe exactly the required value
    /// role.
    #[must_use]
    pub fn finish_owner_minted_value(
        self,
        value: ExecutionWord,
        owner_nil: ExecutionWord,
    ) -> ResidentException {
        assert_eq!(
            self.layout.term_count(),
            1,
            "an owner-minted scalar terminal must have exactly one live role"
        );
        assert_eq!(
            self.layout.role_at(0),
            Some(OwnedExceptionTermRole::Value),
            "an owner-minted scalar terminal may fill only the exception value"
        );
        let mut installed = [owner_nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
        installed[0] = value;
        self.finish_array(installed, owner_nil)
    }

    fn finish_array(
        self,
        installed: [ExecutionWord; RESIDENT_EXCEPTION_TERM_CAPACITY],
        owner_nil: ExecutionWord,
    ) -> ResidentException {
        assert!(
            installed[self.layout.term_count()..]
                .iter()
                .all(|slot| *slot == owner_nil),
            "resident exception inactive slots must remain owner-minted nil"
        );
        ResidentException {
            class: self.class,
            flags: self.flags,
            stack_trace: self.stack_trace,
            omit_raise_site_frame: self.omit_raise_site_frame,
            layout: self.layout,
            terms: installed,
        }
    }
}

/// Scalar metadata and typed terms prepared for one resident transaction.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct OwnedExceptionResidentInstallParts {
    class: Class,
    flags: ExceptionFlags,
    stack_trace: StackTrace,
    omit_raise_site_frame: bool,
    layout: OwnedExceptionTermLayout,
    terms: OwnedTermCohort,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedExceptionResidentInstallParts {
    /// Consume the complete resident installation state in one operation.
    ///
    /// Moving the intact one-backing cohort and scalar metadata together lets
    /// the scheduler pass the cohort directly to the atomic ProcessHeap
    /// coordinator. No caller can split compound exception fields across
    /// independent heap-copy transactions.
    pub fn into_parts(self) -> (ResidentExceptionInstallMetadata, OwnedTermCohort) {
        (
            ResidentExceptionInstallMetadata {
                class: self.class,
                flags: self.flags,
                stack_trace: self.stack_trace,
                omit_raise_site_frame: self.omit_raise_site_frame,
                layout: self.layout,
            },
            self.terms,
        )
    }
}

/// Opaque process-resident exception under the selected execution-word heap.
///
/// All term roles are owner-qualified execution words in one fixed inline
/// array. The holder is move-only, exposes no word or slice, and lends mutable
/// slots only to the guarded complete RootInventory visitor.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub struct ResidentException {
    class: Class,
    flags: ExceptionFlags,
    stack_trace: StackTrace,
    omit_raise_site_frame: bool,
    layout: OwnedExceptionTermLayout,
    terms: [ExecutionWord; RESIDENT_EXCEPTION_TERM_CAPACITY],
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResidentException {
    /// Exception class scalar used by catch and uncaught-terminal policy.
    #[must_use]
    pub fn class(&self) -> Class {
        self.class
    }

    /// Packed exception flags used by catch and uncaught-terminal policy.
    #[must_use]
    pub fn flags(&self) -> ExceptionFlags {
        self.flags
    }

    /// Whether catch frames must be bypassed.
    #[must_use]
    pub fn is_panic(&self) -> bool {
        self.flags.is_panic()
    }

    /// Exact number of resident term roots represented by the schema.
    #[must_use]
    pub fn term_root_count(&self) -> usize {
        self.layout.term_count()
    }

    /// Decode the complete semantic role order without exposing value slots.
    #[must_use]
    pub fn term_roles(&self) -> OwnedExceptionTermRoleIter {
        OwnedExceptionTermRoleIter {
            layout: self.layout,
            ordinal: 0,
        }
    }

    /// Lend every live role to the sole complete RootInventory consumer.
    ///
    /// # Panics
    ///
    /// Panics if the internal role schema does not name every live slot.
    pub fn visit_term_roots_mut<'roots>(
        &'roots mut self,
        mut visit: impl FnMut(OwnedExceptionTermRole, &'roots mut ExecutionWord),
    ) {
        let count = self.layout.term_count();
        for (ordinal, slot) in self.terms[..count].iter_mut().enumerate() {
            let role = self
                .layout
                .role_at(ordinal)
                .expect("a resident exception schema names every live slot");
            visit(role, slot);
        }
    }

    /// Borrow the scalar stack metadata without exposing resident value slots.
    #[must_use]
    pub fn stack_trace(&self) -> &StackTrace {
        &self.stack_trace
    }

    /// Whether the live raise-site frame is omitted while materializing trace.
    #[must_use]
    pub fn omit_raise_site_frame(&self) -> bool {
        self.omit_raise_site_frame
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl core::fmt::Debug for ResidentException {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentException")
            .field("class", &self.class)
            .field("flags", &self.flags)
            .field("stack_trace", &self.stack_trace)
            .field("omit_raise_site_frame", &self.omit_raise_site_frame)
            .field("layout", &self.layout)
            .finish_non_exhaustive()
    }
}

/// Process-independent exception retained by suspended or detached work.
///
/// Every BEAM field resides in one term-level validated cohort. Compound
/// fields therefore retain at most one immutable Fragment backing and preserve
/// aliases through the scheduler's eventual one-shot resident transaction.
/// Scalar exception metadata remains ordinary typed data.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[derive(Debug)]
pub struct OwnedException {
    class: Class,
    flags: ExceptionFlags,
    stack_trace: StackTrace,
    omit_raise_site_frame: bool,
    layout: OwnedExceptionTermLayout,
    terms: OwnedTermCohort,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedException {
    /// Join scalar metadata to one validated atomic term cohort.
    ///
    /// # Errors
    ///
    /// Returns [`OwnedExceptionConstructionRejection`] when the cohort length
    /// does not match the declared role schema.
    pub fn from_term_cohort(
        class: Class,
        flags: ExceptionFlags,
        stack_trace: StackTrace,
        omit_raise_site_frame: bool,
        layout: OwnedExceptionTermLayout,
        terms: OwnedTermCohort,
    ) -> Result<Self, OwnedExceptionConstructionRejection> {
        let expected = layout.term_count();
        let observed = terms.len();
        if expected != observed {
            return Err(OwnedExceptionConstructionRejection { expected, observed });
        }
        Ok(Self {
            class,
            flags,
            stack_trace,
            omit_raise_site_frame,
            layout,
            terms,
        })
    }

    /// Number of required and present owned term roles.
    #[must_use]
    pub fn term_count(&self) -> usize {
        self.terms.len()
    }

    /// Consume the exception into scalar metadata and its atomic term cohort.
    #[must_use]
    pub fn into_resident_install_parts(self) -> OwnedExceptionResidentInstallParts {
        OwnedExceptionResidentInstallParts {
            class: self.class,
            flags: self.flags,
            stack_trace: self.stack_trace,
            omit_raise_site_frame: self.omit_raise_site_frame,
            layout: self.layout,
            terms: self.terms,
        }
    }
}

/// An exception detached from process-local term storage for ownership transfer.
///
/// [`Exception`] deliberately remains process-local because each term it carries
/// may point into a process arena or use non-atomic reference counting. Dirty
/// schedulers use this representation while an exception crosses back to the
/// scheduler thread, then call [`Self::into_exception`] at the receiving
/// ownership boundary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[derive(Debug, Clone, PartialEq)]
pub struct OffHeapException {
    class: Class,
    flags: ExceptionFlags,
    value: OffHeapTerm,
    stack_trace: StackTrace,
    top_frame_args: Option<Box<OffHeapTerm>>,
    synthetic_top_frame: Option<Box<(OffHeapTerm, OffHeapTerm, OffHeapTerm)>>,
    prebuilt_top_frame: Option<Box<OffHeapTerm>>,
    captured_stack: Option<Box<OffHeapTerm>>,
    top_frame_error_info: Option<Box<OffHeapTerm>>,
    provided_stacktrace: Option<Box<OffHeapTerm>>,
    omit_raise_site_frame: bool,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl OffHeapException {
    /// Copy every term payload into independently owned storage.
    pub fn detach(exception: Exception) -> Self {
        let Exception {
            class,
            flags,
            value,
            stack_trace,
            top_frame_args,
            synthetic_top_frame,
            prebuilt_top_frame,
            captured_stack,
            top_frame_error_info,
            provided_stacktrace,
            omit_raise_site_frame,
        } = exception;
        Self {
            class,
            flags,
            value: OffHeapTerm::detach(&value),
            stack_trace,
            top_frame_args: top_frame_args.map(|term| Box::new(OffHeapTerm::detach(term.as_ref()))),
            synthetic_top_frame: synthetic_top_frame.map(|terms| {
                Box::new((
                    OffHeapTerm::detach(&terms.0),
                    OffHeapTerm::detach(&terms.1),
                    OffHeapTerm::detach(&terms.2),
                ))
            }),
            prebuilt_top_frame: prebuilt_top_frame
                .map(|term| Box::new(OffHeapTerm::detach(term.as_ref()))),
            captured_stack: captured_stack.map(|term| Box::new(OffHeapTerm::detach(term.as_ref()))),
            top_frame_error_info: top_frame_error_info
                .map(|term| Box::new(OffHeapTerm::detach(term.as_ref()))),
            provided_stacktrace: provided_stacktrace
                .map(|term| Box::new(OffHeapTerm::detach(term.as_ref()))),
            omit_raise_site_frame,
        }
    }

    /// Materialize the process-local exception on the receiving owner thread.
    pub fn into_exception(self) -> Exception {
        Exception {
            class: self.class,
            flags: self.flags,
            value: self.value.into_term(),
            stack_trace: self.stack_trace,
            top_frame_args: self.top_frame_args.map(|term| Box::new(term.into_term())),
            synthetic_top_frame: self.synthetic_top_frame.map(|terms| {
                let (module, function, args) = *terms;
                Box::new((module.into_term(), function.into_term(), args.into_term()))
            }),
            prebuilt_top_frame: self
                .prebuilt_top_frame
                .map(|term| Box::new(term.into_term())),
            captured_stack: self.captured_stack.map(|term| Box::new(term.into_term())),
            top_frame_error_info: self
                .top_frame_error_info
                .map(|term| Box::new(term.into_term())),
            provided_stacktrace: self
                .provided_stacktrace
                .map(|term| Box::new(term.into_term())),
            omit_raise_site_frame: self.omit_raise_site_frame,
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<OffHeapException>();
};

impl Exception {
    /// Detach every reason and stacktrace term from the process arena.
    ///
    /// An uncaught exception can outlive the process that raised it, but its
    /// list and tuple cells may still reside in that process's heap. Copy them
    /// into independently owned storage before dropping the process heap. This
    /// follows the same ownership rule as messages and ETS values that cross a
    /// process boundary. The operation is available only with `unsafe-arena`,
    /// where the extra copy is required.
    #[cfg(feature = "unsafe-arena")]
    pub fn detach_from_arena(&mut self) {
        let mut off = dreamvm_term::Arena::off_heap();
        self.value = self.value.copy_into(&mut off);
        if let Some(args) = self.top_frame_args.as_deref() {
            self.top_frame_args = Some(Box::new(args.copy_into(&mut off)));
        }
        if let Some(stack) = self.captured_stack.as_deref() {
            self.captured_stack = Some(Box::new(stack.copy_into(&mut off)));
        }
        if let Some(tf) = self.synthetic_top_frame.as_deref() {
            self.synthetic_top_frame = Some(Box::new((
                tf.0.copy_into(&mut off),
                tf.1.copy_into(&mut off),
                tf.2.copy_into(&mut off),
            )));
        }
        if let Some(frame) = self.prebuilt_top_frame.as_deref() {
            self.prebuilt_top_frame = Some(Box::new(frame.copy_into(&mut off)));
        }
        if let Some(info) = self.top_frame_error_info.as_deref() {
            self.top_frame_error_info = Some(Box::new(info.copy_into(&mut off)));
        }
        if let Some(trace) = self.provided_stacktrace.as_deref() {
            self.provided_stacktrace = Some(Box::new(trace.copy_into(&mut off)));
        }
    }

    /// Mutable references to every collectable term slot this exception holds.
    ///
    /// A copying collector uses these roots to trace and rewrite terms in place
    /// when the exception is held live on a process across a
    /// collection (the in-flight `interp.exception` slot drained at slot entry,
    /// OTP's `fvalue`/`ftrace` rootset entry, `erl_gc.c` `setup_rootset`).
    ///
    /// `stack_trace` is excluded: its frames carry only `AtomIndex` immediates
    /// and `&'static str`, never a collectable cons spine.
    pub fn term_roots_mut(&mut self) -> impl Iterator<Item = &mut Term> {
        std::iter::once(&mut self.value)
            .chain(self.top_frame_args.as_deref_mut())
            .chain(self.prebuilt_top_frame.as_deref_mut())
            .chain(self.captured_stack.as_deref_mut())
            .chain(self.top_frame_error_info.as_deref_mut())
            .chain(self.provided_stacktrace.as_deref_mut())
            .chain(
                self.synthetic_top_frame
                    .as_deref_mut()
                    .into_iter()
                    .flat_map(|tf| [&mut tf.0, &mut tf.1, &mut tf.2]),
            )
    }

    /// Exact number of mutable slots returned by [`Self::term_roots_mut`].
    ///
    /// This immutable declaration lets the scheduler reserve its root vector
    /// without invoking a mutable visitor. Collection verifies the declaration
    /// against the subsequent single enumeration before it can run the mover.
    pub fn term_root_count(&self) -> usize {
        1 + usize::from(self.top_frame_args.is_some())
            + usize::from(self.prebuilt_top_frame.is_some())
            + usize::from(self.captured_stack.is_some())
            + usize::from(self.top_frame_error_info.is_some())
            + usize::from(self.provided_stacktrace.is_some())
            + 3 * usize::from(self.synthetic_top_frame.is_some())
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    /// Constructs a plain `error`-class exception with the given value and
    /// pre-built code index.
    ///
    /// Sets `EXF_SAVETRACE | EXF_LOG` matching OTP's `EXC_ERROR` constant
    /// (`erts/emulator/beam/error.h` line 112:
    /// `#define EXC_ERROR (EXC_PRIMARY | EXTAG_ERROR | EXF_LOG)`
    /// where `EXC_PRIMARY = 0 | EXF_SAVETRACE`).
    fn error_with_code(value: Term, code_index: u8) -> Self {
        let flags = ExceptionFlags::new()
            .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG)
            .with_reason_code(code_index);
        Self {
            class: Class::Error,
            flags,
            value,
            stack_trace: StackTrace::empty(),
            top_frame_args: None,
            synthetic_top_frame: None,
            prebuilt_top_frame: None,
            captured_stack: None,
            top_frame_error_info: None,
            provided_stacktrace: None,
            omit_raise_site_frame: false,
        }
    }

    /// `error:{nocatch, V}` -- a `throw` escaped all catch frames.
    ///
    /// BEAM's dispatch loop promotes an uncaught throw in `beam_common.c:512-515`:
    /// ```c
    /// Value = TUPLE2(hp, am_nocatch, Value);
    /// c_p->freason = EXC_ERROR;
    /// ```
    /// This constructor produces the post-promotion shape. The promotion
    /// itself is a dispatch-loop mechanic in `dreamvm-interp`.
    ///
    /// # Panics
    ///
    /// Never panics: `"nocatch"` is fixed ASCII well under the atom table's
    /// 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn nocatch(v: Term) -> Self {
        use std::sync::OnceLock;
        static NOCATCH_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = NOCATCH_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"nocatch").expect("valid ASCII atom"))
            .clone();
        let tag = Term::atom(atom);
        let value = Term::tuple2(tag, v);
        // No pre-built code index; nocatch is a runtime promotion, not a
        // static BEAM exception code.
        let flags = ExceptionFlags::new()
            .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG);
        Self {
            class: Class::Error,
            flags,
            value,
            stack_trace: StackTrace::empty(),
            top_frame_args: None,
            synthetic_top_frame: None,
            prebuilt_top_frame: None,
            captured_stack: None,
            top_frame_error_info: None,
            provided_stacktrace: None,
            omit_raise_site_frame: false,
        }
    }

    // -----------------------------------------------------------------------
    // Prebuilt constructors
    // -----------------------------------------------------------------------

    /// `error:{badrecord, V}` -- value is not the expected record.
    ///
    /// OTP: `EXC_BADRECORD` (index 20); `error.h` line 170.
    /// Emitted when the compiler's record check fails at a `badrecord`
    /// instruction site.
    ///
    /// # Panics
    ///
    /// Never panics: `"badrecord"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn badrecord(v: Term) -> Self {
        use std::sync::OnceLock;
        static BADRECORD_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADRECORD_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badrecord").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple2(tag, v);
        Self::error_with_code(value, 20)
    }

    /// `error:{badfield, FValue}` -- a native-record (OTP 29 typed records)
    /// create/update/access named a field the record does not have. `fvalue`
    /// is the OTP `{{Module, Name}, Field}` shape.
    ///
    /// OTP: `EXC_BADFIELD` (index 21); `error.h` line 172.
    ///
    /// # Panics
    ///
    /// Never panics: `"badfield"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn badfield(fvalue: Term) -> Self {
        use std::sync::OnceLock;
        static BADFIELD_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADFIELD_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badfield").expect("valid ASCII atom"))
            .clone();
        let value = Term::tuple2(dreamvm_term::Term::atom(atom), fvalue);
        Self::error_with_code(value, 21)
    }

    /// `error:{novalue, FValue}` -- a native-record creation left a mandatory
    /// field (one with no default) unset. `fvalue` is the OTP
    /// `{{Module, Name}, Field}` shape.
    ///
    /// OTP: `EXC_NOVALUE` (index 22); `error.h` line 174.
    ///
    /// # Panics
    ///
    /// Never panics: `"novalue"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn novalue(fvalue: Term) -> Self {
        use std::sync::OnceLock;
        static NOVALUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = NOVALUE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"novalue").expect("valid ASCII atom"))
            .clone();
        let value = Term::tuple2(dreamvm_term::Term::atom(atom), fvalue);
        Self::error_with_code(value, 22)
    }

    /// `error:function_clause` -- no function clause matched the arguments.
    ///
    /// OTP: `EXC_FUNCTION_CLAUSE` (index 6), `error_atom[6] = am_function_clause`.
    /// `erts/emulator/beam/error.h` and `beam_emu.c::func_info`.
    ///
    /// # Panics
    ///
    /// Never panics: `"function_clause"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn function_clause() -> Self {
        use std::sync::OnceLock;
        static FUNCTION_CLAUSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = FUNCTION_CLAUSE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"function_clause")
                    .expect("function_clause is a valid ASCII atom")
            })
            .clone();
        let value = dreamvm_term::Term::atom(atom);
        Self::error_with_code(value, 6)
    }

    /// `error:badarith` -- arithmetic operation on a non-numeric value.
    ///
    /// OTP: `EXC_BADARITH` (index 4), `error_atom[4] = am_badarith`.
    /// `erts/emulator/beam/error.h` line 137.
    ///
    /// # Panics
    ///
    /// Never panics: `"badarith"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn badarith() -> Self {
        use std::sync::OnceLock;
        static BADARITH_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADARITH_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"badarith").expect("badarith is a valid ASCII atom")
            })
            .clone();
        let value = dreamvm_term::Term::atom(atom);
        Self::error_with_code(value, 4)
    }

    /// `error:undef` -- undefined function.
    ///
    /// Raised when bytecode calls a function that is not exported by the
    /// loaded module.
    ///
    /// OTP: `EXC_UNDEF` (index 9), `error_atom[9] = am_undef`.
    /// `erts/emulator/beam/error.h` line 147; `beam_common.c:392`.
    ///
    /// # Panics
    ///
    /// Never panics: `"undef"` is fixed ASCII well under the atom table's
    /// 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn undef() -> Self {
        use std::sync::OnceLock;
        static UNDEF_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = UNDEF_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"undef").expect("undef is a valid ASCII atom")
            })
            .clone();
        let value = dreamvm_term::Term::atom(atom);
        Self::error_with_code(value, 9)
    }

    /// `error:undef` with a synthesised top stack frame naming the missing
    /// `M:F/Args` (or `M:F/Arity`).
    ///
    /// OTP's `call_error_handler` routes a missing dispatch through
    /// `error_handler:undefined_function/3`, whose stacktrace starts with
    /// `{Module, Function, Args, []}` for the MFA the runtime failed to
    /// resolve. Several OTP call sites (`logger_server:call_h`,
    /// `gen_server` terminate paths) match `[{Mod, Fun, Args, _} | _]`
    /// against undef stacks to distinguish "callback isn't exported" from
    /// "callback genuinely crashed". DREAM raises undef directly from the
    /// interpreter without going through `error_handler`, so the missing
    /// MFA must be synthesised into the stacktrace explicitly.
    ///
    /// `m`/`f`/`args_or_arity` go into the top frame as
    /// `{m, f, args_or_arity, []}`. Pass the args LIST when known (apply
    /// path); pass the arity integer otherwise (direct dispatch path).
    pub fn undef_with_mfa(
        m: dreamvm_term::Term,
        f: dreamvm_term::Term,
        args_or_arity: dreamvm_term::Term,
    ) -> Self {
        Self::undef().with_synthetic_top_frame(m, f, args_or_arity)
    }

    /// `error:undef` with OTP's `undefined_lambda` top frame, `{Fun, Args, []}`.
    ///
    /// Calling a local fun whose module has no current generation does not go
    /// through `undefined_function/3` and so does not produce an MFA frame.
    /// The runtime dispatches to `error_handler:undefined_lambda(Module, Fun,
    /// Args)`, which autoloads and, failing that, calls `crash(Fun, Args)` ->
    /// `crash({Fun, Args, []})` -> `erlang:raise(error, undef, [Tuple | Stk])`
    /// (`lib/kernel/src/error_handler.erl`, OTP 29.0.5). The frame therefore
    /// names the fun VALUE and is three elements wide, its last being the
    /// empty location list every synthesised frame carries. Verified on pinned
    /// OTP 29.0.5: a retained fun called after its module was deleted and
    /// purged reports `{#Fun<m.0.61096904>, [], []}` above the caller's own
    /// frame.
    ///
    /// DREAM raises undef directly from fun dispatch rather than routing
    /// through `error_handler`, so the frame is built here.
    pub fn undef_with_lambda_frame(fun: dreamvm_term::Term, args: dreamvm_term::Term) -> Self {
        let frame = Term::tuple(vec![fun, args, Term::nil()]);
        Self::undef().with_prebuilt_top_frame(frame)
    }

    /// Attach an EEP-54 `error_info` map for the top stacktrace frame.
    ///
    /// When set, `build_stacktrace` renders the top frame's Extra proplist as
    /// `[{error_info, Map}]` instead of `[]`. Used by the interpreter's central
    /// native-BIF fault path to stamp `#{module => erl_erts_errors}` onto a
    /// faulting `erlang`-module BIF, mirroring OTP `save_stacktrace`
    /// (`beam_common.c:993-1003`), so `erl_error:format_exception/3` can print
    /// the `*** argument N: ...` hint. `erlang:error/3` populates
    /// [`Self::top_frame_error_info`] directly via [`Self::error_3`]; this
    /// builder is for the runtime-stamped case.
    pub fn with_top_frame_error_info(mut self, error_info_map: Term) -> Self {
        self.top_frame_error_info = Some(Box::new(error_info_map));
        self
    }

    /// Attach a caller-supplied innermost stack frame.
    ///
    /// `m`/`f`/`args_or_arity` become `{m, f, args_or_arity, []}` before the
    /// raise-site frame when the stacktrace is materialised. Runtime
    /// dispatch paths use this when they raise before an interpreted callee
    /// frame exists.
    pub fn with_synthetic_top_frame(
        mut self,
        m: dreamvm_term::Term,
        f: dreamvm_term::Term,
        args_or_arity: dreamvm_term::Term,
    ) -> Self {
        self.synthetic_top_frame = Some(Box::new((m, f, args_or_arity)));
        self
    }

    /// Attach an already-assembled innermost stack frame, emitted verbatim.
    ///
    /// Use this only for a frame OTP does not shape as an MFA; every MFA frame
    /// belongs in [`Self::with_synthetic_top_frame`], which builds the standard
    /// `{M, F, ArgsOrArity, Loc}` tuple and keeps the location slot under the
    /// stacktrace builder's control.
    pub fn with_prebuilt_top_frame(mut self, frame: dreamvm_term::Term) -> Self {
        self.prebuilt_top_frame = Some(Box::new(frame));
        self
    }

    /// Mark this exception as raised at a TAIL-call dispatch site, so the live
    /// raise-site (running-`ip`) frame is omitted from the materialised
    /// stacktrace.
    ///
    /// See [`Self::omit_raise_site_frame`]: a tail call discards the calling
    /// function's continuation, so OTP's stacktrace does not list the
    /// tail-caller. Chain this onto an `undef`-with-MFA exception raised from
    /// `call_ext_only` / `call_fun_last` / the `apply`-last forms. A no-op for
    /// non-tail dispatch (do not call it there).
    #[must_use]
    pub fn with_omitted_raise_site_frame(mut self) -> Self {
        self.omit_raise_site_frame = true;
        self
    }

    /// Attach the argument list for the *raise-site* (innermost) frame.
    ///
    /// When set, `build_stacktrace` substitutes `args` for the arity slot of
    /// the top frame recovered from the live instruction pointer, producing
    /// `{M, F, Args, Loc}` -- a single frame carrying both the actual
    /// arguments AND the source location. This is the shape OTP emits for
    /// `function_clause` (and `error/2`): the `func_info` opcode names the
    /// failing function via `c_p->current = ip - 3` while the saved arglist
    /// fills the args slot, all in one `erts_build_mfa_item` call.
    ///
    /// Use this -- not `with_synthetic_top_frame` -- when the raise-site
    /// `process.ip` already resolves to the function OTP would name (i.e. the
    /// args belong to the innermost interpreted frame, not to an
    /// outside-the-callee dispatch failure such as `undef`).
    pub fn with_top_frame_args(mut self, args: dreamvm_term::Term) -> Self {
        self.top_frame_args = Some(Box::new(args));
        self
    }

    /// `error:timeout_value` -- a `receive ... after T` had an invalid `T`.
    ///
    /// Raised by `wait_timeout` when the timeout operand is neither the atom
    /// `infinity` nor a non-negative integer in
    /// the `0..=ERTS_MAX` range (a negative or non-integer timeout value).
    ///
    /// OTP: `EXC_TIMEOUT_VALUE` (index 12), `error_atom[12] = am_timeout_value`.
    /// `erts/emulator/beam/error.h` line 154; `beam_common.c:395`. The raise
    /// path is `wait.src` in `emu/msg_instrs.tab`
    /// (`c_p->freason = EXC_TIMEOUT_VALUE; goto find_func_info;`).
    ///
    /// # Panics
    ///
    /// Never panics: `"timeout_value"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn timeout_value() -> Self {
        use std::sync::OnceLock;
        static TIMEOUT_VALUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = TIMEOUT_VALUE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"timeout_value")
                    .expect("timeout_value is a valid ASCII atom")
            })
            .clone();
        let value = dreamvm_term::Term::atom(atom);
        Self::error_with_code(value, 12)
    }

    /// `error:noproc` -- a requested process or port does not exist.
    ///
    /// OTP: `EXC_NOPROC` (index 13), `error_atom[13] = am_noproc`.
    ///
    /// # Panics
    ///
    /// Never panics: `"noproc"` is fixed ASCII well under the atom table's
    /// 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn noproc() -> Self {
        use std::sync::OnceLock;
        static NOPROC_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = NOPROC_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"noproc").expect("valid ASCII atom"))
            .clone();
        Self::error_with_code(Term::atom(atom), 13)
    }

    /// `error:notalive` -- the local node is not alive for distribution.
    ///
    /// OTP: `EXC_NOTALIVE` (index 14), `error_atom[14] = am_notalive`.
    ///
    /// # Panics
    ///
    /// Never panics: `"notalive"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn notalive() -> Self {
        use std::sync::OnceLock;
        static NOTALIVE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = NOTALIVE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"notalive").expect("valid ASCII atom"))
            .clone();
        Self::error_with_code(Term::atom(atom), 14)
    }

    /// `error:badarg` -- argument failed a type or shape check.
    ///
    /// OTP: `EXC_BADARG` (index 3), `error_atom[3] = am_badarg`.
    /// `erts/emulator/beam/error.h` line 135.
    ///
    /// # Panics
    ///
    /// Never panics: `"badarg"` is fixed ASCII well under the atom table's
    /// 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn badarg() -> Self {
        use std::sync::OnceLock;
        static BADARG_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADARG_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"badarg").expect("badarg is a valid ASCII atom")
            })
            .clone();
        let value = dreamvm_term::Term::atom(atom);
        Self::error_with_code(value, 3)
    }

    /// `error:system_limit` -- a runtime resource limit was exceeded (e.g. a
    /// binary larger than the maximum a binary can hold).
    ///
    /// OTP: `EXC_SYSTEM_LIMIT` (index 15), `error_atom[15] = am_system_limit`.
    /// `erts/emulator/beam/error.h:160`, `beam_common.c:398`.
    ///
    /// # Panics
    ///
    /// Never panics: `"system_limit"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn system_limit() -> Self {
        use std::sync::OnceLock;
        static SYSTEM_LIMIT_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = SYSTEM_LIMIT_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"system_limit")
                    .expect("system_limit is a valid ASCII atom")
            })
            .clone();
        let value = dreamvm_term::Term::atom(atom);
        Self::error_with_code(value, 15)
    }

    /// `error:notsup` -- the requested operation is not supported.
    ///
    /// OTP: `EXC_NOTSUP` (index 17), `error_atom[17] = am_notsup`.
    ///
    /// # Panics
    ///
    /// Never panics: `"notsup"` is fixed ASCII well under the atom table's
    /// 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn notsup() -> Self {
        use std::sync::OnceLock;
        static NOTSUP_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = NOTSUP_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"notsup").expect("valid ASCII atom"))
            .clone();
        Self::error_with_code(Term::atom(atom), 17)
    }

    /// `error:{badmatch, V}` -- pattern match failed on `V`.
    ///
    /// OTP: `EXC_BADMATCH` (index 5); `expand_error_value` wraps in
    /// `TUPLE2(am_badmatch, Value)`.
    /// `erts/emulator/beam/beam_common.c:754`.
    ///
    /// # Panics
    ///
    /// Never panics: `"badmatch"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn badmatch(v: Term) -> Self {
        use std::sync::OnceLock;
        static BADMATCH_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADMATCH_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badmatch").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple2(tag, v);
        Self::error_with_code(value, 5)
    }

    /// `error:{case_clause, V}` -- no `case` clause matched `V`.
    ///
    /// OTP: `EXC_CASE_CLAUSE` (index 7); `expand_error_value` wraps in
    /// `TUPLE2(am_case_clause, Value)`.
    /// `erts/emulator/beam/beam_common.c:755`.
    ///
    /// # Panics
    ///
    /// Never panics: `"case_clause"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn case_clause(v: Term) -> Self {
        use std::sync::OnceLock;
        static CASE_CLAUSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = CASE_CLAUSE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"case_clause").expect("valid ASCII atom")
            })
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple2(tag, v);
        Self::error_with_code(value, 7)
    }

    /// `error:{try_clause, V}` -- no try-of clause matched value `V`.
    ///
    /// Raised by `try_case_end/1` when none of the `of` branches in a `try`
    /// expression match the caught value.
    ///
    /// OTP: `EXC_TRY_CLAUSE` (index 16); `error.h:162`. `expand_error_value`
    /// wraps the saved value in `TUPLE2(am_try_clause, Value)`
    /// (`beam_common.c:759-768`); slot 16 of `error_atom` is `am_try_clause`
    /// (`beam_common.c:382`).
    ///
    /// # Panics
    ///
    /// Never panics: `"try_clause"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn try_clause(v: Term) -> Self {
        use std::sync::OnceLock;
        static TRY_CLAUSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = TRY_CLAUSE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"try_clause").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple2(tag, v);
        Self::error_with_code(value, 16)
    }

    /// `error:if_clause` -- no `if` clause matched.
    ///
    /// Raised by `if_end/0` when none of the guards in an `if` expression
    /// are true.
    ///
    /// OTP source: `erts/emulator/beam/beam_common.c`, opcode 73 handler.
    ///
    /// # Panics
    ///
    /// Never panics: `"if_clause"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn if_clause() -> Self {
        use std::sync::OnceLock;
        static IF_CLAUSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = IF_CLAUSE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"if_clause").expect("valid ASCII atom"))
            .clone();
        let value = dreamvm_term::Term::atom(atom);
        // Use EXC_IF_CLAUSE (index 8 in OTP error table).
        Self::error_with_code(value, 8)
    }

    /// `error:{badfun, V}` -- attempted to call a non-fun value `V`.
    ///
    /// OTP: `EXC_BADFUN` (index 10); `beam_common.c:1617-1621`.
    ///
    /// # Panics
    ///
    /// Never panics: `"badfun"` is fixed ASCII well under the atom table's
    /// 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn badfun(v: Term) -> Self {
        use std::sync::OnceLock;
        static BADFUN_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADFUN_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badfun").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple2(tag, v);
        Self::error_with_code(value, 10)
    }

    /// `error:{badarity, {Fun, Args}}` -- fun called with wrong arity.
    ///
    /// OTP: `EXC_BADARITY` (index 11); `beam_common.c:1669-1674`.
    ///
    /// # Panics
    ///
    /// Never panics: `"badarity"` is fixed ASCII well under the atom
    /// table's 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn badarity(fun: Term, args: Term) -> Self {
        use std::sync::OnceLock;
        static BADARITY_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADARITY_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badarity").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let inner = Term::tuple2(fun, args);
        let value = Term::tuple2(tag, inner);
        Self::error_with_code(value, 11)
    }

    /// `error:{badkey, V}` -- map key absent in `put_map_exact` or map match.
    ///
    /// OTP: `EXC_BADKEY` (index 19); `error.h:168`. Maps with a missing key in
    /// a `:=` update raise `{badkey, Key}` via `erts_maps_update` returning
    /// `BADKEY`; `expand_error_value` wraps the saved key in
    /// `TUPLE2(am_badkey, Value)` (`beam_common.c:759-768`), and slot 19 of
    /// `error_atom` is `am_badkey` (`beam_common.c:382`).
    ///
    /// # Panics
    ///
    /// Never panics: `"badkey"` is fixed ASCII well under the atom table's
    /// 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn badkey(key: Term) -> Self {
        use std::sync::OnceLock;
        static BADKEY_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADKEY_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badkey").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple2(tag, key);
        Self::error_with_code(value, 19)
    }

    /// `error:{badmap, V}` -- a map operation received a non-map argument.
    ///
    /// OTP: `EXC_BADMAP` (index 18); `beam_common.c:759-767` expands the
    /// saved `fvalue` into `TUPLE2(am_badmap, Value)`. Raised by map BIFs and
    /// the map instructions when their map operand is not a map.
    /// `erts/emulator/beam/erl_map.c:152,241,1189` set `BIF_P->fvalue` then
    /// `BIF_ERROR(BIF_P, BADMAP)`; `error.h:166` defines `EXC_BADMAP` index 18.
    ///
    /// # Panics
    ///
    /// Never panics: `"badmap"` is fixed ASCII well under the atom table's
    /// 255-codepoint cap, so `Atom::from_utf8` always succeeds.
    pub fn badmap(val: Term) -> Self {
        use std::sync::OnceLock;
        static BADMAP_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADMAP_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badmap").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple2(tag, val);
        Self::error_with_code(value, 18)
    }

    // Historical names retained until workspace callers finish migrating to
    // the canonical constructors above. They are hidden from generated docs.
    #[doc(hidden)]
    pub fn badrecord_no_interner(v: Term) -> Self {
        Self::badrecord(v)
    }

    #[doc(hidden)]
    pub fn badfield_no_interner(value: Term) -> Self {
        Self::badfield(value)
    }

    #[doc(hidden)]
    pub fn novalue_no_interner(value: Term) -> Self {
        Self::novalue(value)
    }

    #[doc(hidden)]
    pub fn function_clause_no_interner() -> Self {
        Self::function_clause()
    }

    #[doc(hidden)]
    pub fn badarith_no_interner() -> Self {
        Self::badarith()
    }

    #[doc(hidden)]
    pub fn undef_no_interner() -> Self {
        Self::undef()
    }

    #[doc(hidden)]
    pub fn undef_with_mfa_no_interner(m: Term, f: Term, args_or_arity: Term) -> Self {
        Self::undef_with_mfa(m, f, args_or_arity)
    }

    #[doc(hidden)]
    pub fn timeout_value_no_interner() -> Self {
        Self::timeout_value()
    }

    #[doc(hidden)]
    pub fn badarg_no_interner() -> Self {
        Self::badarg()
    }

    #[doc(hidden)]
    pub fn system_limit_no_interner() -> Self {
        Self::system_limit()
    }

    #[doc(hidden)]
    pub fn badmatch_no_interner(v: Term) -> Self {
        Self::badmatch(v)
    }

    #[doc(hidden)]
    pub fn case_clause_no_interner(v: Term) -> Self {
        Self::case_clause(v)
    }

    #[doc(hidden)]
    pub fn try_clause_no_interner(v: Term) -> Self {
        Self::try_clause(v)
    }

    #[doc(hidden)]
    pub fn if_clause_no_interner() -> Self {
        Self::if_clause()
    }

    #[doc(hidden)]
    pub fn badfun_no_interner(v: Term) -> Self {
        Self::badfun(v)
    }

    #[doc(hidden)]
    pub fn badarity_no_interner(fun: Term, args: Term) -> Self {
        Self::badarity(fun, args)
    }

    #[doc(hidden)]
    pub fn badkey_no_interner(key: Term) -> Self {
        Self::badkey(key)
    }

    #[doc(hidden)]
    pub fn badmap_no_interner(value: Term) -> Self {
        Self::badmap(value)
    }

    // -----------------------------------------------------------------------
    // Generic constructors
    // -----------------------------------------------------------------------

    /// `error:Reason` -- generic error class with an arbitrary reason term.
    ///
    /// Sets `EXF_SAVETRACE | EXF_LOG` matching OTP's `EXC_ERROR`.
    pub fn error(reason: Term) -> Self {
        let flags = ExceptionFlags::new()
            .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG);
        Self {
            class: Class::Error,
            flags,
            value: reason,
            stack_trace: StackTrace::empty(),
            top_frame_args: None,
            synthetic_top_frame: None,
            prebuilt_top_frame: None,
            captured_stack: None,
            top_frame_error_info: None,
            provided_stacktrace: None,
            omit_raise_site_frame: false,
        }
    }

    /// `error:Reason` with the `Args` list for the top stacktrace frame.
    ///
    /// Like [`Self::error`], but records the second argument of
    /// `erlang:error/2` as [`Self::top_frame_args`] and sets `EXF_ARGLIST`.
    /// The reason visible to `try`/`catch` is `reason` alone -- identical to
    /// `error/1`; `args` only shapes the innermost stacktrace frame, replacing
    /// the function arity with the materialised argument list.
    ///
    /// OTP source: `bif.c:1438` (`error_2`) sets `fvalue = {Reason, Args}` and
    /// raises `EXC_ERROR_2` (`EXC_ERROR | EXF_ARGLIST`, `error.h:122`).
    /// `save_stacktrace` (`beam_common.c:477-494`) splits the tuple and
    /// `build_stacktrace` (`beam_common.c:1247-1252`) substitutes `Args` for the
    /// arity in the top frame.
    pub fn error_2(reason: Term, args: Term) -> Self {
        let flags = ExceptionFlags::new().with_bits(
            ExceptionFlags::FLAG_SAVETRACE
                | ExceptionFlags::FLAG_LOG
                | ExceptionFlags::FLAG_ARGLIST,
        );
        Self {
            class: Class::Error,
            flags,
            value: reason,
            stack_trace: StackTrace::empty(),
            top_frame_args: Some(Box::new(args)),
            synthetic_top_frame: None,
            prebuilt_top_frame: None,
            captured_stack: None,
            top_frame_error_info: None,
            provided_stacktrace: None,
            omit_raise_site_frame: false,
        }
    }

    /// `error:Reason` with an EEP-54 `error_info` map for the top stacktrace frame.
    ///
    /// Like [`Self::error_2`], but additionally records the `error_info` map
    /// extracted from the `Options` list of `erlang:error/3`. The map is
    /// prepended to the Extra proplist of the top frame as `{error_info, Map}`
    /// when the stacktrace is materialised by `build_stacktrace`.
    ///
    /// OTP source: `bif.c:1452-1492` (`error_3`) stores `{Reason, Args, Map}`
    /// in `fvalue` and raises `EXC_ERROR_3 = EXC_ERROR | EXF_ARGLIST |
    /// EXF_HAS_EXT_INFO` (`error.h:126`). `save_stacktrace`
    /// (`beam_common.c:1030-1051`) repackages this as
    /// `c_p->ftrace = {StackBig, Args, [{error_info, Map}]}`.
    /// `build_stacktrace` (`beam_common.c:1253,1285`) feeds the resulting
    /// proplist to `erts_build_mfa_item` as the `loc` argument for the top
    /// frame only; deeper frames always receive `NIL`.
    ///
    /// If the options list does not contain a valid `{error_info, #{...}}`
    /// entry, the caller falls back to `error_2` and this constructor is
    /// never called.
    pub fn error_3(reason: Term, args: Term, error_info_map: Term) -> Self {
        let flags = ExceptionFlags::new().with_bits(
            ExceptionFlags::FLAG_SAVETRACE
                | ExceptionFlags::FLAG_LOG
                | ExceptionFlags::FLAG_ARGLIST
                | ExceptionFlags::FLAG_HAS_EXT_INFO,
        );
        Self {
            class: Class::Error,
            flags,
            value: reason,
            stack_trace: StackTrace::empty(),
            top_frame_args: Some(Box::new(args)),
            synthetic_top_frame: None,
            prebuilt_top_frame: None,
            captured_stack: None,
            top_frame_error_info: Some(Box::new(error_info_map)),
            provided_stacktrace: None,
            omit_raise_site_frame: false,
        }
    }

    /// `exit:Reason` -- explicit process termination.
    ///
    /// Sets `EXF_SAVETRACE` matching OTP's `EXC_EXIT` (no `EXF_LOG`).
    /// OTP source: `error.h` line 115: `#define EXC_EXIT (EXC_PRIMARY | EXTAG_EXIT)`.
    pub fn exit(reason: Term) -> Self {
        let flags = ExceptionFlags::new().with_bits(ExceptionFlags::FLAG_SAVETRACE);
        Self {
            class: Class::Exit,
            flags,
            value: reason,
            stack_trace: StackTrace::empty(),
            top_frame_args: None,
            synthetic_top_frame: None,
            prebuilt_top_frame: None,
            captured_stack: None,
            top_frame_error_info: None,
            provided_stacktrace: None,
            omit_raise_site_frame: false,
        }
    }

    /// `throw:Value` -- non-local control flow.
    ///
    /// Sets `EXF_SAVETRACE | EXF_THROWN` matching OTP's `EXC_THROWN`.
    /// OTP source: `error.h` line 118:
    /// `#define EXC_THROWN (EXC_PRIMARY | EXTAG_THROWN | EXF_THROWN)`.
    pub fn throw(value: Term) -> Self {
        let flags = ExceptionFlags::new()
            .with_bits(ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_THROWN);
        Self {
            class: Class::Throw,
            flags,
            value,
            stack_trace: StackTrace::empty(),
            top_frame_args: None,
            synthetic_top_frame: None,
            prebuilt_top_frame: None,
            captured_stack: None,
            top_frame_error_info: None,
            provided_stacktrace: None,
            omit_raise_site_frame: false,
        }
    }

    /// Marks this exception uncatchable by setting `EXF_PANIC`.
    ///
    /// A panic-flagged exception bypasses every enclosing catch / try frame:
    /// the dispatch loop propagates it straight to process termination. This is
    /// the DREAM analogue of OTP's `EXF_PANIC` (`error.h`), set on a process
    /// that an exit *signal* terminates -- a `kill` that bypassed `trap_exit`,
    /// or any abnormal exit signal that kills a non-trapping process. OTP routes
    /// those through `erts_set_self_exiting` directly, never consulting
    /// `c_p->catches` (`erl_proc_sig_queue.c:4768-4782`), so a `try` around a
    /// `receive` can never swallow the death.
    #[must_use]
    pub fn with_panic(mut self) -> Self {
        self.flags = self.flags.with_bits(ExceptionFlags::FLAG_PANIC);
        self
    }

    /// Returns `true` if this exception is marked uncatchable (`EXF_PANIC`).
    pub fn is_panic(&self) -> bool {
        self.flags.is_panic()
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_term::ReprView;

    #[cfg(feature = "term-heap-kernel-migration")]
    use dreamvm_term::{OwnedTerm, OwnedTermCohort};

    use super::*;

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn owned_exception_uses_owned_terms_for_every_escaping_value() {
        fn assert_send<T: Send>() {}
        assert_send::<OwnedException>();

        let value = OwnedTerm::portable_small(17).unwrap();
        assert_eq!(
            OwnedExceptionTermLayout::new(true, true, true, true, true, true),
            Err(OwnedExceptionTermLayoutRejection::ConflictingTopFrame)
        );
        let terms = OwnedTermCohort::new((0..8).map(|_| value.clone()).collect()).unwrap();
        let layout = OwnedExceptionTermLayout::new(true, true, false, true, true, true).unwrap();
        let exception = OwnedException::from_term_cohort(
            Class::Error,
            ExceptionFlags::new(),
            StackTrace::empty(),
            false,
            layout,
            terms,
        )
        .unwrap();
        assert_eq!(exception.term_count(), 8);
        let parts = exception.into_resident_install_parts();
        let (metadata, terms) = parts.into_parts();
        assert_eq!(metadata.term_count(), 8);
        assert_eq!(terms.len(), 8);
        let roles = metadata.roles().collect::<Vec<_>>();
        assert_eq!(
            roles,
            vec![
                OwnedExceptionTermRole::Value,
                OwnedExceptionTermRole::TopFrameArgs,
                OwnedExceptionTermRole::SyntheticModule,
                OwnedExceptionTermRole::SyntheticFunction,
                OwnedExceptionTermRole::SyntheticArgsOrArity,
                OwnedExceptionTermRole::CapturedStack,
                OwnedExceptionTermRole::TopFrameErrorInfo,
                OwnedExceptionTermRole::ProvidedStacktrace,
            ]
        );
        drop(terms);

        let nil = dreamvm_term::execution_word_proof().nil();
        let mut resident = metadata.finish_installed([nil; RESIDENT_EXCEPTION_TERM_CAPACITY], nil);
        assert_eq!(resident.class(), Class::Error);
        assert_eq!(resident.flags(), ExceptionFlags::new());
        assert_eq!(resident.stack_trace(), &StackTrace::empty());
        assert!(!resident.omit_raise_site_frame());
        let mut visited = Vec::new();
        resident.visit_term_roots_mut(|role, _slot| visited.push(role));
        assert_eq!(visited, roles);

        let one_value = OwnedTerm::portable_small(23).unwrap();
        let one_layout =
            OwnedExceptionTermLayout::new(false, false, false, false, false, false).unwrap();
        let one = OwnedException::from_term_cohort(
            Class::Throw,
            ExceptionFlags::new(),
            StackTrace::empty(),
            false,
            one_layout,
            OwnedTermCohort::new(vec![one_value.clone()]).unwrap(),
        )
        .unwrap();
        let (one_metadata, one_terms) = one.into_resident_install_parts().into_parts();
        drop(one_terms);
        let mut one_installed = [nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
        one_installed[0] = dreamvm_term::execution_word_proof().small(23).unwrap();
        let one_resident = one_metadata.finish_installed(one_installed, nil);
        assert_eq!(one_resident.term_root_count(), 1);

        let invalid = OwnedException::from_term_cohort(
            Class::Throw,
            ExceptionFlags::new(),
            StackTrace::empty(),
            false,
            one_layout,
            OwnedTermCohort::new(vec![one_value]).unwrap(),
        )
        .unwrap();
        let (invalid_metadata, invalid_terms) = invalid.into_resident_install_parts().into_parts();
        drop(invalid_terms);
        let mut invalid_installed = [nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
        invalid_installed[0] = dreamvm_term::execution_word_proof().small(23).unwrap();
        invalid_installed[1] = dreamvm_term::execution_word_proof().small(99).unwrap();
        assert!(
            std::panic::catch_unwind(move || {
                let _ = invalid_metadata.finish_installed(invalid_installed, nil);
            })
            .is_err(),
            "inactive resident exception slots must remain owner nil"
        );
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn native_resume_failure_metadata_has_one_infallible_resident_value() {
        let nil = dreamvm_term::execution_word_proof().nil();
        let system_limit = dreamvm_term::execution_word_proof().atom(17).unwrap();
        let resident = ResidentExceptionInstallMetadata::resume_system_limit()
            .finish_owner_minted_value(system_limit, nil);
        assert_eq!(resident.class(), Class::Error);
        assert_eq!(resident.flags().reason_code_index(), 15);
        assert_eq!(resident.term_root_count(), 1);

        let emergency = ResidentExceptionInstallMetadata::resume_emergency_nil()
            .finish_owner_minted_value(nil, nil);
        assert_eq!(emergency.class(), Class::Error);
        assert_eq!(emergency.flags().reason_code_index(), 0);
        assert_eq!(emergency.term_root_count(), 1);

        for (class, expected_bits) in [
            (
                Class::Error,
                ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_LOG,
            ),
            (Class::Exit, ExceptionFlags::FLAG_SAVETRACE),
            (
                Class::Throw,
                ExceptionFlags::FLAG_SAVETRACE | ExceptionFlags::FLAG_THROWN,
            ),
        ] {
            let resident = ResidentExceptionInstallMetadata::fresh_reason(class)
                .finish_owner_minted_value(nil, nil);
            assert_eq!(resident.class(), class);
            assert_eq!(resident.flags().bits(), expected_bits);
            assert_eq!(resident.stack_trace(), &StackTrace::empty());
            assert_eq!(resident.term_root_count(), 1);
        }
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_map_failure_metadata_preserves_otp_reason_codes() {
        let nil = dreamvm_term::execution_word_proof().nil();
        for (metadata, reason_code) in [
            (ResidentExceptionInstallMetadata::map_badmap(), 18),
            (ResidentExceptionInstallMetadata::map_badkey(), 19),
        ] {
            assert_eq!(metadata.term_count(), 1);
            let resident = metadata.finish_installed([nil; RESIDENT_EXCEPTION_TERM_CAPACITY], nil);
            assert_eq!(resident.class(), Class::Error);
            assert_eq!(resident.flags().reason_code_index(), reason_code);
            assert_eq!(resident.term_root_count(), 1);
        }
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_opcode_badmatch_metadata_preserves_otp_reason_code() {
        let nil = dreamvm_term::execution_word_proof().nil();
        let metadata = ResidentExceptionInstallMetadata::opcode_badmatch();
        assert_eq!(metadata.term_count(), 1);
        let resident = metadata.finish_installed([nil; RESIDENT_EXCEPTION_TERM_CAPACITY], nil);
        assert_eq!(resident.class(), Class::Error);
        assert_eq!(resident.flags().reason_code_index(), 5);
        assert_eq!(resident.term_root_count(), 1);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_bif_badarg_schema_names_every_atomic_role() {
        let metadata = ResidentExceptionInstallMetadata::bif_badarg_with_synthetic_frame();
        assert_eq!(metadata.term_count(), 5);
        assert_eq!(
            metadata.roles().collect::<Vec<_>>(),
            [
                OwnedExceptionTermRole::Value,
                OwnedExceptionTermRole::SyntheticModule,
                OwnedExceptionTermRole::SyntheticFunction,
                OwnedExceptionTermRole::SyntheticArgsOrArity,
                OwnedExceptionTermRole::TopFrameErrorInfo,
            ]
        );

        let nil = dreamvm_term::execution_word_proof().nil();
        let mut installed = [nil; RESIDENT_EXCEPTION_TERM_CAPACITY];
        for (ordinal, value) in installed[..metadata.term_count()].iter_mut().enumerate() {
            *value = dreamvm_term::execution_word_proof()
                .small(i64::try_from(ordinal + 1).unwrap())
                .unwrap();
        }
        let resident = metadata.finish_installed(installed, nil);
        assert_eq!(resident.class(), Class::Error);
        assert_eq!(resident.flags().reason_code_index(), 3);
        assert_eq!(
            resident.term_roles().collect::<Vec<_>>(),
            [
                OwnedExceptionTermRole::Value,
                OwnedExceptionTermRole::SyntheticModule,
                OwnedExceptionTermRole::SyntheticFunction,
                OwnedExceptionTermRole::SyntheticArgsOrArity,
                OwnedExceptionTermRole::TopFrameErrorInfo,
            ]
        );
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_crypto_private_nif_schema_keeps_exact_original_args_frame() {
        let metadata = ResidentExceptionInstallMetadata::crypto_hash_private_nif_error();
        assert_eq!(metadata.term_count(), 4);
        assert!(!metadata.omit_raise_site_frame);
        assert_eq!(
            metadata.roles().collect::<Vec<_>>(),
            [
                OwnedExceptionTermRole::Value,
                OwnedExceptionTermRole::SyntheticModule,
                OwnedExceptionTermRole::SyntheticFunction,
                OwnedExceptionTermRole::SyntheticArgsOrArity,
            ]
        );

        let nil = dreamvm_term::execution_word_proof().nil();
        let resident = metadata.finish_installed([nil; RESIDENT_EXCEPTION_TERM_CAPACITY], nil);
        assert_eq!(resident.class(), Class::Error);
        assert_eq!(resident.flags().reason_code_index(), 0);
        assert_eq!(resident.term_root_count(), 4);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_undef_schema_keeps_the_missing_mfa_without_error_info() {
        let metadata = ResidentExceptionInstallMetadata::undef_with_synthetic_frame();
        assert_eq!(metadata.term_count(), 4);
        assert!(!metadata.omit_raise_site_frame);
        assert_eq!(
            metadata.roles().collect::<Vec<_>>(),
            [
                OwnedExceptionTermRole::Value,
                OwnedExceptionTermRole::SyntheticModule,
                OwnedExceptionTermRole::SyntheticFunction,
                OwnedExceptionTermRole::SyntheticArgsOrArity,
            ]
        );
        let nil = dreamvm_term::execution_word_proof().nil();
        let resident = metadata.finish_installed([nil; RESIDENT_EXCEPTION_TERM_CAPACITY], nil);
        assert_eq!(resident.flags().reason_code_index(), 9);
        assert_eq!(resident.term_root_count(), 4);

        let tail =
            ResidentExceptionInstallMetadata::undef_with_synthetic_frame_omitting_raise_site();
        assert_eq!(tail.term_count(), 4);
        assert!(tail.omit_raise_site_frame);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_lambda_undef_schema_keeps_one_prebuilt_frame() {
        let metadata = ResidentExceptionInstallMetadata::undef_with_prebuilt_lambda_frame();
        assert_eq!(metadata.term_count(), 2);
        assert!(!metadata.omit_raise_site_frame);
        assert_eq!(
            metadata.roles().collect::<Vec<_>>(),
            [
                OwnedExceptionTermRole::Value,
                OwnedExceptionTermRole::PrebuiltTopFrame,
            ]
        );
        let nil = dreamvm_term::execution_word_proof().nil();
        let resident = metadata.finish_installed([nil; RESIDENT_EXCEPTION_TERM_CAPACITY], nil);
        assert_eq!(resident.class(), Class::Error);
        assert_eq!(resident.flags().reason_code_index(), 9);
        assert_eq!(resident.term_root_count(), 2);

        let tail =
            ResidentExceptionInstallMetadata::undef_with_prebuilt_lambda_frame_omitting_raise_site(
            );
        assert_eq!(tail.term_count(), 2);
        assert!(tail.omit_raise_site_frame);
        assert_eq!(
            tail.roles().collect::<Vec<_>>(),
            [
                OwnedExceptionTermRole::Value,
                OwnedExceptionTermRole::PrebuiltTopFrame,
            ]
        );
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_function_clause_schema_keeps_args_on_the_live_frame() {
        let metadata = ResidentExceptionInstallMetadata::function_clause_with_top_frame_args();
        assert_eq!(metadata.term_count(), 2);
        assert_eq!(
            metadata.roles().collect::<Vec<_>>(),
            [
                OwnedExceptionTermRole::Value,
                OwnedExceptionTermRole::TopFrameArgs,
            ]
        );

        let nil = dreamvm_term::execution_word_proof().nil();
        let resident = metadata.finish_installed([nil; RESIDENT_EXCEPTION_TERM_CAPACITY], nil);
        assert_eq!(resident.class(), Class::Error);
        assert_eq!(resident.flags().reason_code_index(), 6);
        assert_eq!(resident.term_root_count(), 2);
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_selected_bif_errors_preserve_named_reason_codes() {
        let nil = dreamvm_term::execution_word_proof().nil();
        for reason_code in [0, 3, 4, 6, 7, 15, 17] {
            let metadata =
                ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(reason_code);
            let resident = metadata.finish_installed([nil; RESIDENT_EXCEPTION_TERM_CAPACITY], nil);
            assert_eq!(resident.class(), Class::Error);
            assert_eq!(resident.flags().reason_code_index(), reason_code);
            assert!(!resident.flags().is_panic());
            assert_eq!(resident.term_root_count(), 5);
        }
    }

    #[test]
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_reraise_schema_preserves_value_and_provided_trace() {
        for class in [Class::Error, Class::Exit, Class::Throw] {
            let metadata =
                ResidentExceptionInstallMetadata::reraised_with_provided_stacktrace(class);
            assert_eq!(metadata.term_count(), 2);
            assert_eq!(
                metadata.roles().collect::<Vec<_>>(),
                [
                    OwnedExceptionTermRole::Value,
                    OwnedExceptionTermRole::ProvidedStacktrace,
                ]
            );
        }
    }

    /// `badmap` produces OTP's `error:{badmap, Val}` with reason code index 18.
    #[test]
    fn badmap_shape_matches_otp() {
        let arg = Term::int(42);
        let exc = Exception::badmap(arg.clone());

        assert_eq!(exc.class, Class::Error);
        assert_eq!(exc.flags.reason_code_index(), 18);

        match exc.value.view() {
            ReprView::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                match elems[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "badmap"),
                    other => panic!("expected badmap tag atom, got {other:?}"),
                }
                assert_eq!(elems[1], arg);
            }
            other => panic!("expected 2-tuple, got {other:?}"),
        }
    }

    /// `error_2` keeps the reason as the caught value, captures the Args list
    /// in `top_frame_args`, and sets the `EXF_ARGLIST` flag.
    ///
    /// OTP: `error_2` (`bif.c:1438`) stores `{Reason, Args}` and raises
    /// `EXC_ERROR_2 = EXC_ERROR | EXF_ARGLIST`. The try/catch-visible reason is
    /// `Reason` alone (split by `save_stacktrace`), so `value` must NOT be the
    /// `{Reason, Args}` tuple.
    #[test]
    fn error_2_keeps_reason_and_captures_arglist() {
        let reason = Term::int(99);
        let args = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));

        let exc = Exception::error_2(reason.clone(), args.clone());

        assert_eq!(exc.class, Class::Error);
        assert_eq!(
            exc.value, reason,
            "the caught reason must be Reason alone, not {{Reason, Args}}"
        );
        assert_eq!(
            exc.top_frame_args,
            Some(Box::new(args)),
            "Args must be captured as top_frame_args for the stacktrace builder"
        );
        assert!(
            exc.flags.is_arglist(),
            "EXF_ARGLIST must be set so the stacktrace builder substitutes Args"
        );
        assert!(exc.flags.is_savetrace(), "EXC_ERROR sets EXF_SAVETRACE");
        assert!(exc.flags.is_log(), "EXC_ERROR sets EXF_LOG");
    }

    /// `error/1` carries no arglist: the top frame keeps its arity.
    #[test]
    fn error_1_has_no_arglist() {
        let exc = Exception::error(Term::int(7));
        assert_eq!(exc.top_frame_args, None);
        assert!(!exc.flags.is_arglist());
    }

    /// `error_3` carries both the Args list and the EEP-54 error_info map.
    ///
    /// OTP: `error_3` (`bif.c:1452-1492`) raises `EXC_ERROR_3 =
    /// EXC_ERROR | EXF_ARGLIST | EXF_HAS_EXT_INFO` (`error.h:126`). DREAM's
    /// `Exception::error_3` must set both flags and capture the map separately
    /// from the reason and args.
    #[test]
    fn error_3_captures_error_info_and_sets_ext_info_flag() {
        use erly_symbols::Atom;
        let reason = Term::atom(Atom::from_utf8(b"badarg").unwrap());
        let args = Term::cons(Term::int(1), Term::nil());
        // A minimal map term: an empty map `#{}`. `dreamvm-error` has no map
        // builder, but `Repr::Map(SortedMap)` with an empty sorted vec is a
        // valid, is_map()-true term. `SortedMap` has no `Default` impl so we
        // use a Tuple as a stand-in that is structurally distinguishable.
        // Actually Repr::Tuple with a tag is fine for round-trip identity.
        let map = Term::tuple(vec![Term::int(99), Term::int(42)]);

        let exc = Exception::error_3(reason.clone(), args.clone(), map.clone());

        assert_eq!(exc.class, Class::Error);
        assert_eq!(
            exc.value, reason,
            "caught reason must be Reason, not the triple"
        );
        assert_eq!(
            exc.top_frame_args,
            Some(Box::new(args)),
            "Args must be captured in top_frame_args"
        );
        assert_eq!(
            exc.top_frame_error_info,
            Some(Box::new(map)),
            "error_info map must be captured in top_frame_error_info"
        );
        assert!(exc.flags.is_arglist(), "EXF_ARGLIST must be set");
        assert!(
            exc.flags.bits() & ExceptionFlags::FLAG_HAS_EXT_INFO != 0,
            "EXF_HAS_EXT_INFO must be set"
        );
        assert!(exc.flags.is_savetrace());
        assert!(exc.flags.is_log());
        // error_1/2 never set top_frame_error_info.
        let exc2 = Exception::error_2(Term::int(0), Term::nil());
        assert_eq!(exc2.top_frame_error_info, None);
    }

    fn exception_with_every_term_slot() -> Exception {
        let mut exception = Exception::error_3(Term::int(1), Term::int(2), Term::int(3))
            .with_synthetic_top_frame(Term::int(4), Term::int(5), Term::int(6));
        exception.captured_stack = Some(Box::new(Term::int(7)));
        exception.provided_stacktrace = Some(Box::new(Term::int(8)));
        exception.omit_raise_site_frame = true;
        exception
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn off_heap_round_trip_preserves_every_exception_field() {
        let exception = exception_with_every_term_slot();

        assert_eq!(
            OffHeapException::detach(exception.clone()).into_exception(),
            exception
        );
    }

    #[test]
    fn term_root_traversal_reaches_every_collectable_slot() {
        let mut exception = exception_with_every_term_slot();
        assert_eq!(exception.term_root_count(), 8);
        let replacement = Term::int(99);
        let mut count = 0;
        for root in exception.term_roots_mut() {
            *root = replacement.clone();
            count += 1;
        }

        assert_eq!(count, 8);
        assert_eq!(exception.value, replacement);
        assert_eq!(exception.top_frame_args.as_deref(), Some(&replacement));
        assert_eq!(exception.captured_stack.as_deref(), Some(&replacement));
        assert_eq!(
            exception.top_frame_error_info.as_deref(),
            Some(&replacement)
        );
        assert_eq!(exception.provided_stacktrace.as_deref(), Some(&replacement));
        let synthetic = exception
            .synthetic_top_frame
            .as_deref()
            .expect("synthetic frame remains present");
        assert_eq!(
            synthetic,
            &(replacement.clone(), replacement.clone(), replacement)
        );
    }
}

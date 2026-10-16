//! Selected process-resident and detached BEAM exception owners.
//! The ordered role schema carries every term through one root inventory or
//! one immutable detached cohort.

use dreamvm_term::{ExecutionWord, OwnedTermCohort};

use crate::class::Class;
use crate::flags::ExceptionFlags;
use crate::stack_trace::StackTrace;

/// Presence schema for the ordered term roles in one owned exception.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnedExceptionTermLayout {
    /// Original call arguments follow the value.
    pub top_frame_args: bool,
    /// Synthetic module, function, and arguments follow (three roles).
    pub synthetic_top_frame: bool,
    /// A prebuilt non-MFA top frame follows.
    pub prebuilt_top_frame: bool,
    /// A captured stack follows.
    pub captured_stack: bool,
    /// Top-frame error info follows.
    pub top_frame_error_info: bool,
    /// A caller-provided stacktrace follows.
    pub provided_stacktrace: bool,
}

/// Why an exception role layout cannot represent one resident holder.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedExceptionTermLayoutRejection {
    /// Synthetic MFA fields and a prebuilt top frame are mutually exclusive.
    ConflictingTopFrame,
}

impl OwnedExceptionTermLayout {
    /// Check that the described roles can coexist.
    ///
    /// The default layout is the required value alone.
    ///
    /// # Errors
    ///
    /// Returns [`OwnedExceptionTermLayoutRejection::ConflictingTopFrame`] when
    /// both the synthetic MFA form and the prebuilt non-MFA form are present.
    pub fn validated(self) -> Result<Self, OwnedExceptionTermLayoutRejection> {
        if self.synthetic_top_frame && self.prebuilt_top_frame {
            return Err(OwnedExceptionTermLayoutRejection::ConflictingTopFrame);
        }
        Ok(self)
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
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnedExceptionConstructionRejection {
    /// Number of values required by the schema.
    pub expected: usize,
    /// Number of values in the validated one-backing cohort.
    pub observed: usize,
}

/// Typed role of one consumed owned-exception term.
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
#[doc(hidden)]
pub struct OwnedExceptionTermRoleIter {
    layout: OwnedExceptionTermLayout,
    ordinal: usize,
}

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

impl ExactSizeIterator for OwnedExceptionTermRoleIter {}

/// Fixed resident storage for every possible exception term role.
#[doc(hidden)]
pub const RESIDENT_EXCEPTION_TERM_CAPACITY: usize = 8;

/// Scalar metadata retained while the one-backing cohort installs.
#[doc(hidden)]
pub struct ResidentExceptionInstallMetadata {
    class: Class,
    flags: ExceptionFlags,
    stack_trace: StackTrace,
    omit_raise_site_frame: bool,
    layout: OwnedExceptionTermLayout,
}

impl ResidentExceptionInstallMetadata {
    /// Prepare one opcode-local binary-construction failure with EEP-54 data.
    ///
    /// The atomic transaction supplies the reason atom and complete
    /// `error_info` map. The live interpreted frame remains the exact raise
    /// site, while the metadata marks the map as top-frame extended info.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed exception role layout violates its construction invariant.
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
            layout: OwnedExceptionTermLayout {
                top_frame_error_info: true,
                ..Default::default()
            }
            .validated()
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
            layout: OwnedExceptionTermLayout::default(),
        }
    }

    /// Prepare one structured crypto private-NIF error.
    ///
    /// The atomic transaction supplies the raw reason followed by the exact
    /// private module, function, and original argument list. The synthetic
    /// frame has empty location information. A local NIF-start intercept still
    /// points at the private stub and omits that duplicate raise-site frame;
    /// an external call retains its Erlang caller behind the synthetic frame.
    #[must_use]
    pub fn crypto_private_nif_error(omit_raise_site_frame: bool) -> Self {
        Self::private_nif_error(0, omit_raise_site_frame)
    }

    /// Prepare a native callback error with its exact MFA and original arguments.
    ///
    /// The four roles are reason, module, function, and argument list. Native
    /// callback errors carry no synthetic error-info map. A local NIF-start
    /// call omits the already represented private stub frame.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed exception role layout violates its construction invariant.
    #[must_use]
    pub fn private_nif_error(reason_code: u8, omit_raise_site_frame: bool) -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(reason_code),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame,
            layout: OwnedExceptionTermLayout {
                synthetic_top_frame: true,
                ..Default::default()
            }
            .validated()
            .expect("a private-NIF synthetic frame cannot conflict"),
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
            layout: OwnedExceptionTermLayout::default(),
        }
    }

    /// Prepare one yielding BIF `badarg` with EEP-54 `badopt` cause data.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed exception role layout violates its construction invariant.
    #[must_use]
    pub fn yielding_badopt() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error()
                .with_reason_code(3)
                .with_bits(ExceptionFlags::FLAG_HAS_EXT_INFO),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout {
                top_frame_error_info: true,
                ..Default::default()
            }
            .validated()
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
            layout: OwnedExceptionTermLayout::default(),
        }
    }

    fn call_fun_error(reason_code: u8) -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(reason_code),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout::default(),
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
            layout: OwnedExceptionTermLayout {
                top_frame_args: true,
                ..Default::default()
            }
            .validated()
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
            layout: OwnedExceptionTermLayout {
                synthetic_top_frame: true,
                top_frame_error_info: true,
                ..Default::default()
            }
            .validated()
            .expect("a synthetic MFA frame cannot conflict with a prebuilt frame"),
        }
    }

    /// Prepare the genuine `erlang:nif_error/1,2` BIF frame with its original
    /// reason. The two-argument form carries OTP's `EXF_ARGLIST` flag, while
    /// both forms display the complete BIF argument cohort in that frame.
    #[must_use]
    pub fn nif_error_with_synthetic_frame(has_arglist: bool) -> Self {
        let mut metadata = Self::bif_error_with_synthetic_frame(0);
        if has_arglist {
            metadata.flags = metadata.flags.with_bits(ExceptionFlags::FLAG_ARGLIST);
        }
        metadata
    }

    /// Prepare an Erlang `function_clause` with an explicit callee frame.
    ///
    /// The transaction supplies the reason and complete callee frame,
    /// including its original arguments and executable source location.
    /// The frame has no BIF error-info. The live caller remains behind it.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed exception role layout violates its construction invariant.
    #[must_use]
    pub fn function_clause_with_prebuilt_frame() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(6),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout {
                prebuilt_top_frame: true,
                ..Default::default()
            }
            .validated()
            .expect("a prebuilt Erlang function-clause frame has a valid role layout"),
        }
    }

    /// Prepare a qualified `function_clause` with its complete captured stack.
    ///
    /// The destination supplies reason and stacktrace as the two term roles.
    /// The captured graph includes the failing argument frame and bounded
    /// caller frames, so ordinary unwind must not append the live caller again.
    /// This schema grants no frame construction or resident-root authority.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed value-plus-captured-stack layout conflicts.
    #[doc(hidden)]
    #[must_use]
    pub fn function_clause_with_captured_stacktrace() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(6),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout {
                captured_stack: true,
                ..Default::default()
            }
            .validated()
            .expect("a function-clause value and captured trace cannot conflict"),
        }
    }

    /// Prepare `auth:set_cookie/1,2`'s ordinary Erlang error frame.
    ///
    /// The transaction supplies `distribution_not_started` and the complete
    /// `{auth,set_cookie,Arity,Location}` frame. No BIF error-info is present.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed exception role layout violates its construction invariant.
    #[must_use]
    pub fn cookie_distribution_not_started() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error(),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout {
                prebuilt_top_frame: true,
                ..Default::default()
            }
            .validated()
            .expect("a prebuilt cookie error frame has a valid role layout"),
        }
    }

    /// Prepare one selected BIF `badarg` with an exact synthetic frame and
    /// EEP-54 `badopt` extended information.
    #[must_use]
    pub fn bif_badopt_with_synthetic_frame() -> Self {
        Self::bif_badarg_with_error_info()
    }

    /// Prepare a BIF `badarg` with its original arguments and EEP-54 cause.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed exception role layout violates its construction invariant.
    #[must_use]
    pub fn bif_badarg_with_error_info() -> Self {
        let flags = ExceptionFlags::generic_error()
            .with_reason_code(3)
            .with_bits(ExceptionFlags::FLAG_HAS_EXT_INFO);
        Self {
            class: Class::Error,
            flags,
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout {
                synthetic_top_frame: true,
                top_frame_error_info: true,
                ..Default::default()
            }
            .validated()
            .expect("a synthetic BIF frame cannot conflict with extended information"),
        }
    }

    /// Prepare one `exit` terminal with an exact synthetic BIF frame.
    ///
    /// The atomic transaction supplies the reason, synthetic module,
    /// function, and original argument list. This is the resident form used
    /// when a process-aware BIF rejects a call before entering any callee
    /// frame, such as the `calling_self` system-request boundary.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed exception role layout violates its construction invariant.
    #[must_use]
    pub fn bif_exit_with_synthetic_frame() -> Self {
        Self {
            class: Class::Exit,
            flags: ExceptionFlags::new().with_bits(ExceptionFlags::FLAG_SAVETRACE),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout {
                synthetic_top_frame: true,
                ..Default::default()
            }
            .validated()
            .expect("an exit synthetic MFA frame cannot conflict"),
        }
    }

    /// Prepare OTP `error:undef` with one synthetic missing-MFA frame.
    ///
    /// The atomic transaction supplies the reason, module, function, and
    /// argument-list roles. Unlike a BIF argument failure, undef carries no
    /// EEP-54 `error_info` map.
    ///
    /// # Panics
    ///
    /// Panics only if the fixed exception role layout violates its construction invariant.
    #[must_use]
    pub fn undef_with_synthetic_frame() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(9),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout {
                synthetic_top_frame: true,
                ..Default::default()
            }
            .validated()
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
    ///
    /// # Panics
    ///
    /// Panics only if the fixed exception role layout violates its construction invariant.
    #[must_use]
    pub fn undef_with_prebuilt_lambda_frame() -> Self {
        Self {
            class: Class::Error,
            flags: ExceptionFlags::generic_error().with_reason_code(9),
            stack_trace: StackTrace::empty(),
            omit_raise_site_frame: false,
            layout: OwnedExceptionTermLayout {
                prebuilt_top_frame: true,
                ..Default::default()
            }
            .validated()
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
    /// This destination-resident schema carries no reason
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
            layout: OwnedExceptionTermLayout::default(),
        }
    }

    /// Prepare an OTP `erlang:error/1,2,3`, `throw/1`, or `exit/1` terminal.
    ///
    /// The first role is the original reason. An Args role is present only
    /// when its value is a cons or nil, since OTP displays the caller's arity
    /// for every other value. `has_arglist` still records the original
    /// `EXF_ARGLIST` flag for both `error/2` and `error/3`. A valid `error/3`
    /// option adds the map as a separate top-frame extended-info role.
    ///
    /// A validated dynamic tail-call entry omits its discarded caller frame.
    /// Direct raise BIF calls retain that frame. The caller supplies this
    /// distinction from the original instruction, before role publication.
    ///
    /// # Panics
    ///
    /// Panics if argument or error-info roles are requested without an argument list,
    /// or if a non-error class requests an argument list or error info.
    #[must_use]
    pub fn user_raise(
        class: Class,
        has_arglist: bool,
        top_frame_args: bool,
        error_info: bool,
        omit_raise_site_frame: bool,
    ) -> Self {
        assert!(has_arglist || !top_frame_args && !error_info);
        assert!(class == Class::Error || !has_arglist && !error_info);
        let mut metadata = Self::fresh_reason(class);
        if has_arglist {
            metadata.flags = metadata.flags.with_bits(ExceptionFlags::FLAG_ARGLIST);
        }
        if error_info {
            metadata.flags = metadata.flags.with_bits(ExceptionFlags::FLAG_HAS_EXT_INFO);
        }
        metadata.layout = OwnedExceptionTermLayout {
            top_frame_args,
            top_frame_error_info: error_info,
            ..Default::default()
        }
        .validated()
        .expect("a caller-frame exception layout cannot conflict");
        metadata.omit_raise_site_frame = omit_raise_site_frame;
        metadata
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
            layout: OwnedExceptionTermLayout {
                provided_stacktrace: true,
                ..Default::default()
            }
            .validated()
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
            layout: OwnedExceptionTermLayout::default(),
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
            layout: OwnedExceptionTermLayout::default(),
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

    /// Join the declared exception roles to their detached owned cohort.
    ///
    /// This preserves the original class, flags and stack schema when a
    /// same-process call returns a caught exception to a native continuation.
    ///
    /// # Errors
    ///
    /// Returns a construction rejection if the cohort does not match the
    /// selected schema's exact role count.
    pub fn finish_owned(
        self,
        terms: OwnedTermCohort,
    ) -> Result<OwnedException, OwnedExceptionConstructionRejection> {
        OwnedException::from_term_cohort(
            self.class,
            self.flags,
            self.stack_trace,
            self.omit_raise_site_frame,
            self.layout,
            terms,
        )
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
#[doc(hidden)]
pub struct OwnedExceptionResidentInstallParts {
    class: Class,
    flags: ExceptionFlags,
    stack_trace: StackTrace,
    omit_raise_site_frame: bool,
    layout: OwnedExceptionTermLayout,
    terms: OwnedTermCohort,
}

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
#[doc(hidden)]
pub struct ResidentException {
    class: Class,
    flags: ExceptionFlags,
    stack_trace: StackTrace,
    omit_raise_site_frame: bool,
    layout: OwnedExceptionTermLayout,
    terms: [ExecutionWord; RESIDENT_EXCEPTION_TERM_CAPACITY],
}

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

#[cfg(test)]
mod tests {
    use dreamvm_term::{OwnedTerm, OwnedTermCohort};

    use super::*;

    #[test]
    fn owned_exception_uses_owned_terms_for_every_escaping_value() {
        fn assert_send<T: Send>() {}
        assert_send::<OwnedException>();

        let value = OwnedTerm::portable_small(17).unwrap();
        assert_eq!(
            OwnedExceptionTermLayout {
                top_frame_args: true,
                synthetic_top_frame: true,
                prebuilt_top_frame: true,
                captured_stack: true,
                top_frame_error_info: true,
                provided_stacktrace: true,
            }
            .validated(),
            Err(OwnedExceptionTermLayoutRejection::ConflictingTopFrame)
        );
        let terms = OwnedTermCohort::new((0..8).map(|_| value.clone()).collect()).unwrap();
        let layout = OwnedExceptionTermLayout {
            top_frame_args: true,
            synthetic_top_frame: true,
            captured_stack: true,
            top_frame_error_info: true,
            provided_stacktrace: true,
            ..Default::default()
        }
        .validated()
        .unwrap();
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
        let one_layout = OwnedExceptionTermLayout::default();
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
    fn resident_crypto_private_nif_schema_keeps_exact_original_args_frame() {
        let metadata = ResidentExceptionInstallMetadata::crypto_private_nif_error(false);
        assert_eq!(metadata.term_count(), 4);
        assert!(!metadata.omit_raise_site_frame);
        assert!(
            ResidentExceptionInstallMetadata::crypto_private_nif_error(true).omit_raise_site_frame
        );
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
}

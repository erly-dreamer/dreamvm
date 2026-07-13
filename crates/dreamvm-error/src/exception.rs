//! [`Exception`] -- the runtime exception value.
//!
//! ## Pre-built constructor shapes
//!
//! Each constructor matches the OTP-canonical expanded exception value as
//! produced by `expand_error_value` in
//! `erts/emulator/beam/beam_common.c:742-778`. The shapes are:
//!
//! | Constructor       | Class | Expanded value               | OTP index |
//! |-------------------|-------|------------------------------|-----------|
//! | `badarg`          | Error | atom `badarg`                | 3         |
//! | `badarith`        | Error | atom `badarith`              | 4         |
//! | `badmatch(V)`     | Error | `{badmatch, V}`              | 5         |
//! | `function_clause` | Error | atom `function_clause`       | 6         |
//! | `case_clause(V)`  | Error | `{case_clause, V}`           | 7         |
//! | `if_clause`       | Error | atom `if_clause`             | 8         |
//! | `undef`           | Error | atom `undef`                 | 9         |
//! | `badfun(V)`       | Error | `{badfun, V}`                | 10        |
//! | `badarity(F, A)`  | Error | `{badarity, {F, A}}`         | 11        |
//! | `badmap(V)`       | Error | `{badmap, V}`                | 18        |
//! | `nocatch(V)`      | Error | `{nocatch, V}` (see below)   | --         |
//! | `error(R)`        | Error | `R` (generic)                | --         |
//! | `exit(R)`         | Exit  | `R`                          | --         |
//! | `throw(V)`        | Throw | `V`                          | --         |
//!
//! ## `undef` shape
//!
//! OTP's raw `freason = EXC_UNDEF` expands to the atom `undef` via
//! `error_atom[9]` in `beam_common.c:392`. The formatted error report
//! from `error_handler` may wrap this in `{undef, [{M,F,A,[]}]}` for
//! display purposes, but the raw `fvalue` seen by a `try/catch` is just
//! the atom `undef`. `Exception::undef()` matches this.
//!
//! ## `nocatch` shape
//!
//! When a `throw` escapes all catch frames, the interpreter in
//! `beam_common.c:512-515` promotes it:
//! ```c
//! Value = TUPLE2(hp, am_nocatch, Value);  // {nocatch, OldValue}
//! c_p->freason = EXC_ERROR;               // class becomes Error
//! ```
//! `Exception::nocatch(V)` constructs the post-promotion shape directly.
//! The promotion itself is a dispatch-loop concern in `dreamvm-interp`.

use dreamvm_term::{OffHeapTerm, Term};

use crate::class::Class;
use crate::flags::ExceptionFlags;
use crate::interner::AtomInterner;
use crate::stack_trace::StackTrace;

/// The runtime exception value.
///
/// Process-local: set on raise, cleared on catch. Carries the exception
/// class, packed `freason` flags, the reason term, and the raw stack trace.
///
/// ## Construction
///
/// Use the pre-built constructors (`Exception::badarg`, `Exception::exit`,
/// etc.) or the generic `Exception::error` / `Exception::exit` /
/// `Exception::throw` constructors. All constructors that need to produce
/// atom-valued reason terms take an `&impl AtomInterner` argument.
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
    /// The tuple is `(Module, Function, ArgsOrArity)`; the location slot is
    /// always `[]` (DREAM has no source location at v0.4-v0.5, matching
    /// OTP's `Loc = []` for the synthesised frame).
    ///
    /// Boxed so the common-case `None` keeps `Exception` pointer-sized,
    /// matching the same trade-off as `top_frame_args`.
    pub synthetic_top_frame: Option<Box<(Term, Term, Term)>>,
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

/// An exception detached from process-local term storage for ownership transfer.
///
/// [`Exception`] deliberately remains process-local because each term it carries
/// may point into a process arena or use non-atomic reference counting. Dirty
/// schedulers use this representation while an exception crosses back to the
/// scheduler thread, then call [`Self::into_exception`] at the receiving
/// ownership boundary.
#[derive(Debug, Clone, PartialEq)]
pub struct OffHeapException {
    class: Class,
    flags: ExceptionFlags,
    value: OffHeapTerm,
    stack_trace: StackTrace,
    top_frame_args: Option<Box<OffHeapTerm>>,
    synthetic_top_frame: Option<Box<(OffHeapTerm, OffHeapTerm, OffHeapTerm)>>,
    captured_stack: Option<Box<OffHeapTerm>>,
    top_frame_error_info: Option<Box<OffHeapTerm>>,
    provided_stacktrace: Option<Box<OffHeapTerm>>,
    omit_raise_site_frame: bool,
}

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

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<OffHeapException>();
};

impl Exception {
    /// C4 copying-collector flip: detach every reason/stacktrace `Term` this
    /// exception carries from the (dying) process's young/old `Region` by copying
    /// it into the heap-independent off-heap `Box`-RAII form. An uncaught
    /// exception ESCAPES the process boundary (returned to the scheduler caller,
    /// propagated to linked processes), but its cons cells are arena-resident; the
    /// process's `ProcessHeap` is dropped on exit, bulk-reclaiming those cells, so
    /// the escaped term would dangle unless detached first (the same cross-boundary
    /// escape message-send / ETS handle, design section 3). Call this BEFORE the
    /// process heap is dropped. Gated to `unsafe-arena` (only meaningful under the
    /// flip; off-heap-copying a RAII spine is a behaviour-identical no-op-shaped
    /// deep copy otherwise, so it is feature-gated to avoid the needless copy).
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
        if let Some(info) = self.top_frame_error_info.as_deref() {
            self.top_frame_error_info = Some(Box::new(info.copy_into(&mut off)));
        }
        if let Some(trace) = self.provided_stacktrace.as_deref() {
            self.provided_stacktrace = Some(Box::new(trace.copy_into(&mut off)));
        }
    }

    /// C4 copying-collector flip: mutable references to every collectable
    /// `Term` slot this exception carries, so a copying GC can trace + rewrite
    /// them in place when the exception is held live on a process across a
    /// collection (the in-flight `interp.exception` slot drained at slot entry,
    /// OTP's `fvalue`/`ftrace` rootset entry, `erl_gc.c` `setup_rootset`).
    ///
    /// `stack_trace` is excluded: its frames carry only `AtomIndex` immediates
    /// and `&'static str`, never a collectable cons spine.
    pub fn term_roots_mut(&mut self) -> impl Iterator<Item = &mut Term> {
        std::iter::once(&mut self.value)
            .chain(self.top_frame_args.as_deref_mut())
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
            captured_stack: None,
            top_frame_error_info: None,
            provided_stacktrace: None,
            omit_raise_site_frame: false,
        }
    }

    // -----------------------------------------------------------------------
    // Pre-built constructors (atom-valued reasons)
    // -----------------------------------------------------------------------

    /// `error:badarg` -- argument failed a type or shape check.
    ///
    /// OTP: `EXC_BADARG` (index 3), `error_atom[3] = am_badarg`.
    /// `erts/emulator/beam/error.h` line 135.
    pub fn badarg<I: AtomInterner>(interner: &I) -> Self {
        let value = Term::atom_indexed(interner.intern("badarg"));
        Self::error_with_code(value, 3)
    }

    /// `error:badarith` -- arithmetic operation on a non-numeric value.
    ///
    /// OTP: `EXC_BADARITH` (index 4), `error_atom[4] = am_badarith`.
    /// `erts/emulator/beam/error.h` line 137.
    pub fn badarith<I: AtomInterner>(interner: &I) -> Self {
        let value = Term::atom_indexed(interner.intern("badarith"));
        Self::error_with_code(value, 4)
    }

    /// `error:function_clause` -- no function clause matched the arguments.
    ///
    /// OTP: `EXC_FUNCTION_CLAUSE` (index 6), `error_atom[6] = am_function_clause`.
    /// `erts/emulator/beam/error.h` line 141.
    pub fn function_clause<I: AtomInterner>(interner: &I) -> Self {
        let value = Term::atom_indexed(interner.intern("function_clause"));
        Self::error_with_code(value, 6)
    }

    /// `error:if_clause` -- no `if` guard matched.
    ///
    /// OTP: `EXC_IF_CLAUSE` (index 8), `error_atom[8] = am_if_clause`.
    /// `erts/emulator/beam/error.h` line 145.
    pub fn if_clause<I: AtomInterner>(interner: &I) -> Self {
        let value = Term::atom_indexed(interner.intern("if_clause"));
        Self::error_with_code(value, 8)
    }

    /// `error:undef` -- undefined function.
    ///
    /// OTP: `EXC_UNDEF` (index 9), `error_atom[9] = am_undef`.
    /// `erts/emulator/beam/error.h` line 147; `beam_common.c:392`.
    ///
    /// The raw `fvalue` visible to `try/catch` is the atom `undef`.
    /// Formatted crash reports may display `{undef,[{M,F,A,[]}]}`; that
    /// shape comes from `error_handler`, not from the raw exception value.
    pub fn undef<I: AtomInterner>(interner: &I) -> Self {
        let value = Term::atom_indexed(interner.intern("undef"));
        Self::error_with_code(value, 9)
    }

    // -----------------------------------------------------------------------
    // Pre-built constructors (tuple-valued reasons)
    // -----------------------------------------------------------------------

    /// `error:{badmatch, V}` -- pattern match failed on value `V`.
    ///
    /// OTP: `EXC_BADMATCH` (index 5); `expand_error_value` wraps the stored
    /// value in `TUPLE2(am_badmatch, Value)`.
    /// `erts/emulator/beam/beam_common.c:754,766-768`.
    pub fn badmatch<I: AtomInterner>(interner: &I, v: Term) -> Self {
        let tag = Term::atom_indexed(interner.intern("badmatch"));
        let value = Term::tuple(vec![tag, v]);
        Self::error_with_code(value, 5)
    }

    /// `error:{case_clause, V}` -- no `case` clause matched value `V`.
    ///
    /// OTP: `EXC_CASE_CLAUSE` (index 7); `expand_error_value` wraps in
    /// `TUPLE2(am_case_clause, Value)`.
    /// `erts/emulator/beam/beam_common.c:755,766-768`.
    pub fn case_clause<I: AtomInterner>(interner: &I, v: Term) -> Self {
        let tag = Term::atom_indexed(interner.intern("case_clause"));
        let value = Term::tuple(vec![tag, v]);
        Self::error_with_code(value, 7)
    }

    /// `error:{badfun, V}` -- attempted to call a non-fun value `V`.
    ///
    /// OTP: `EXC_BADFUN` (index 10); `expand_error_value` wraps in
    /// `TUPLE2(am_badfun, Value)`.
    /// `erts/emulator/beam/beam_common.c:757,766-768`.
    pub fn badfun<I: AtomInterner>(interner: &I, v: Term) -> Self {
        let tag = Term::atom_indexed(interner.intern("badfun"));
        let value = Term::tuple(vec![tag, v]);
        Self::error_with_code(value, 10)
    }

    /// `error:{badarity, {Fun, Args}}` -- fun called with wrong arity.
    ///
    /// OTP: `EXC_BADARITY` (index 11); `expand_error_value` wraps in
    /// `TUPLE2(am_badarity, Value)`.
    /// `erts/emulator/beam/beam_common.c:758,766-768`.
    pub fn badarity<I: AtomInterner>(interner: &I, fun: Term, args: Term) -> Self {
        let tag = Term::atom_indexed(interner.intern("badarity"));
        let inner = Term::tuple(vec![fun, args]);
        let value = Term::tuple(vec![tag, inner]);
        Self::error_with_code(value, 11)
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
    pub fn nocatch<I: AtomInterner>(interner: &I, v: Term) -> Self {
        let tag = Term::atom_indexed(interner.intern("nocatch"));
        let value = Term::tuple(vec![tag, v]);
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
            captured_stack: None,
            top_frame_error_info: None,
            provided_stacktrace: None,
            omit_raise_site_frame: false,
        }
    }

    // -----------------------------------------------------------------------
    // Interner-free constructors (for macro-generated BIF wrappers)
    // -----------------------------------------------------------------------

    /// `error:{badrecord, V}` -- value was a tuple but not the expected record.
    ///
    /// OTP: `EXC_BADRECORD` (index 20); `error.h` line 170.
    /// Emitted by the compiler when `is_tagged_tuple` fails due to a wrong tag
    /// at the `badrecord` instruction site.
    pub fn badrecord_no_interner(v: Term) -> Self {
        use std::sync::OnceLock;
        static BADRECORD_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADRECORD_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badrecord").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple(vec![tag, v]);
        Self::error_with_code(value, 20)
    }

    /// `error:{badfield, FValue}` -- a native-record (OTP 29 typed records)
    /// create/update/access named a field the record does not have. `fvalue`
    /// is the OTP `{{Module, Name}, Field}` shape.
    ///
    /// OTP: `EXC_BADFIELD` (index 21); `error.h` line 172.
    pub fn badfield_no_interner(fvalue: Term) -> Self {
        use std::sync::OnceLock;
        static BADFIELD_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADFIELD_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badfield").expect("valid ASCII atom"))
            .clone();
        let value = Term::tuple(vec![dreamvm_term::Term::atom(atom), fvalue]);
        Self::error_with_code(value, 21)
    }

    /// `error:{novalue, FValue}` -- a native-record creation left a mandatory
    /// field (one with no default) unset. `fvalue` is the OTP
    /// `{{Module, Name}, Field}` shape.
    ///
    /// OTP: `EXC_NOVALUE` (index 22); `error.h` line 174.
    pub fn novalue_no_interner(fvalue: Term) -> Self {
        use std::sync::OnceLock;
        static NOVALUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = NOVALUE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"novalue").expect("valid ASCII atom"))
            .clone();
        let value = Term::tuple(vec![dreamvm_term::Term::atom(atom), fvalue]);
        Self::error_with_code(value, 22)
    }

    /// `error:function_clause` -- no function clause matched the arguments.
    ///
    /// Interner-free variant used by the `func_info` dispatch arm in
    /// `dreamvm-interp`. `func_info` is reached when `select_val`'s default
    /// label falls through to the function entry marker with no matching clause.
    ///
    /// OTP: `EXC_FUNCTION_CLAUSE` (index 6), `error_atom[6] = am_function_clause`.
    /// `erts/emulator/beam/error.h` line 141.
    /// OTP source: `erts/emulator/beam/beam_emu.c` `OpCase(func_info)`.
    pub fn function_clause_no_interner() -> Self {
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
    /// Interner-free variant for `#[bif]`-generated wrappers that do not have
    /// access to an `AtomInterner`. Uses a `OnceLock`-cached atom so the
    /// allocation happens at most once per process lifetime.
    ///
    /// OTP: `EXC_BADARITH` (index 4), `error_atom[4] = am_badarith`.
    /// `erts/emulator/beam/error.h` line 137.
    pub fn badarith_no_interner() -> Self {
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
    /// Interner-free variant. Raised when bytecode calls a function that
    /// is not exported by the loaded module (or, at v0.4, when a cross-
    /// module call is attempted -- inter-module dispatch lands when the
    /// module registry is wired).
    ///
    /// OTP: `EXC_UNDEF` (index 9), `error_atom[9] = am_undef`.
    /// `erts/emulator/beam/error.h` line 147; `beam_common.c:392`.
    pub fn undef_no_interner() -> Self {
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
    pub fn undef_with_mfa_no_interner(
        m: dreamvm_term::Term,
        f: dreamvm_term::Term,
        args_or_arity: dreamvm_term::Term,
    ) -> Self {
        Self::undef_no_interner().with_synthetic_top_frame(m, f, args_or_arity)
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
    /// Interner-free variant. Raised by `wait_timeout` when the timeout
    /// operand is neither the atom `infinity` nor a non-negative integer in
    /// the `0..=ERTS_MAX` range (a negative or non-integer timeout value).
    ///
    /// OTP: `EXC_TIMEOUT_VALUE` (index 12), `error_atom[12] = am_timeout_value`.
    /// `erts/emulator/beam/error.h` line 154; `beam_common.c:395`. The raise
    /// path is `wait.src` in `emu/msg_instrs.tab`
    /// (`c_p->freason = EXC_TIMEOUT_VALUE; goto find_func_info;`).
    pub fn timeout_value_no_interner() -> Self {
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

    /// `error:badarg` -- argument failed a type or shape check.
    ///
    /// Interner-free variant for `#[bif]`-generated wrappers that do not have
    /// access to an `AtomInterner`. Uses a `OnceLock`-cached atom so the
    /// allocation happens at most once per process lifetime.
    ///
    /// OTP: `EXC_BADARG` (index 3), `error_atom[3] = am_badarg`.
    /// `erts/emulator/beam/error.h` line 135.
    pub fn badarg_no_interner() -> Self {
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
    /// Interner-free variant for callers without an `AtomInterner`.
    ///
    /// OTP: `EXC_SYSTEM_LIMIT` (index 15), `error_atom[15] = am_system_limit`.
    /// `erts/emulator/beam/error.h:160`, `beam_common.c:398`.
    pub fn system_limit_no_interner() -> Self {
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

    /// `error:{badmatch, V}` -- interner-free variant.
    ///
    /// OTP: `EXC_BADMATCH` (index 5); `expand_error_value` wraps in
    /// `TUPLE2(am_badmatch, Value)`.
    /// `erts/emulator/beam/beam_common.c:754`.
    pub fn badmatch_no_interner(v: Term) -> Self {
        use std::sync::OnceLock;
        static BADMATCH_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADMATCH_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badmatch").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple(vec![tag, v]);
        Self::error_with_code(value, 5)
    }

    /// `error:{case_clause, V}` -- interner-free variant.
    ///
    /// OTP: `EXC_CASE_CLAUSE` (index 7); `expand_error_value` wraps in
    /// `TUPLE2(am_case_clause, Value)`.
    /// `erts/emulator/beam/beam_common.c:755`.
    pub fn case_clause_no_interner(v: Term) -> Self {
        use std::sync::OnceLock;
        static CASE_CLAUSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = CASE_CLAUSE_ATOM
            .get_or_init(|| {
                erly_symbols::Atom::from_utf8(b"case_clause").expect("valid ASCII atom")
            })
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple(vec![tag, v]);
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
    pub fn try_clause_no_interner(v: Term) -> Self {
        use std::sync::OnceLock;
        static TRY_CLAUSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = TRY_CLAUSE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"try_clause").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple(vec![tag, v]);
        Self::error_with_code(value, 16)
    }

    /// `error:if_clause` -- no `if` clause matched.
    ///
    /// Raised by `if_end/0` when none of the guards in an `if` expression
    /// are true.
    ///
    /// OTP source: `erts/emulator/beam/beam_common.c`, opcode 73 handler.
    pub fn if_clause_no_interner() -> Self {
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
    /// Interner-free variant for dispatch arms that do not have access to an
    /// `AtomInterner`. Uses a `OnceLock`-cached atom.
    ///
    /// OTP: `EXC_BADFUN` (index 10); `beam_common.c:1617-1621`.
    pub fn badfun_no_interner(v: Term) -> Self {
        use std::sync::OnceLock;
        static BADFUN_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADFUN_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badfun").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple(vec![tag, v]);
        Self::error_with_code(value, 10)
    }

    /// `error:{badarity, {Fun, Args}}` -- fun called with wrong arity.
    ///
    /// Interner-free variant for dispatch arms that do not have access to an
    /// `AtomInterner`. Uses a `OnceLock`-cached atom.
    ///
    /// OTP: `EXC_BADARITY` (index 11); `beam_common.c:1669-1674`.
    pub fn badarity_no_interner(fun: Term, args: Term) -> Self {
        use std::sync::OnceLock;
        static BADARITY_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADARITY_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badarity").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let inner = Term::tuple(vec![fun, args]);
        let value = Term::tuple(vec![tag, inner]);
        Self::error_with_code(value, 11)
    }

    /// `error:{badkey, V}` -- map key absent in `put_map_exact` or map match.
    ///
    /// OTP: `EXC_BADKEY` (index 19); `error.h:168`. Maps with a missing key in
    /// a `:=` update raise `{badkey, Key}` via `erts_maps_update` returning
    /// `BADKEY`; `expand_error_value` wraps the saved key in
    /// `TUPLE2(am_badkey, Value)` (`beam_common.c:759-768`), and slot 19 of
    /// `error_atom` is `am_badkey` (`beam_common.c:382`).
    pub fn badkey_no_interner(key: Term) -> Self {
        use std::sync::OnceLock;
        static BADKEY_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADKEY_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badkey").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple(vec![tag, key]);
        Self::error_with_code(value, 19)
    }

    /// `error:{badmap, V}` -- a map operation received a non-map argument.
    ///
    /// OTP: `EXC_BADMAP` (index 18); `beam_common.c:759-767` expands the
    /// saved `fvalue` into `TUPLE2(am_badmap, Value)`. Raised by map BIFs and
    /// the map instructions when their map operand is not a map.
    /// `erts/emulator/beam/erl_map.c:152,241,1189` set `BIF_P->fvalue` then
    /// `BIF_ERROR(BIF_P, BADMAP)`; `error.h:166` defines `EXC_BADMAP` index 18.
    pub fn badmap_no_interner(val: Term) -> Self {
        use std::sync::OnceLock;
        static BADMAP_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let atom = BADMAP_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"badmap").expect("valid ASCII atom"))
            .clone();
        let tag = dreamvm_term::Term::atom(atom);
        let value = Term::tuple(vec![tag, val]);
        Self::error_with_code(value, 18)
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

    // -----------------------------------------------------------------------
    // Conversion helpers
    // -----------------------------------------------------------------------

    /// Produces the `{Class, Reason, Stacktrace}` triple that OTP exposes
    /// from `try`/`catch` pattern matching.
    ///
    /// The class atom (`error`, `exit`, or `throw`) and the reason term are
    /// taken from `self`. **v0.1 always returns `Nil` (`[]`) for the stacktrace
    /// element.** Live trace materialisation -- converting the captured
    /// `StackTrace` to the `[{M,F,A,Info}]` term list OTP produces -- arrives
    /// with `dreamvm-interp`'s try/catch landing in B5.
    ///
    /// OTP source: the `{Class, Reason, Stacktrace}` shape is documented in
    /// `https://www.erlang.org/doc/system/errors.html` and produced by the
    /// `try`/`catch` instruction handler in `beam_emu.c`.
    pub fn to_beam_tuple<I: AtomInterner>(&self, interner: &I) -> Term {
        let class_atom = Term::atom_indexed(interner.intern(self.class.as_str()));
        let reason = self.value.clone();
        // v0.1: stacktrace is always []. Full materialisation lands with
        // dreamvm-interp's try/catch implementation.
        let stacktrace = Term::nil();
        Term::tuple(vec![class_atom, reason, stacktrace])
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_term::ReprView;

    use super::*;

    /// `badmap_no_interner` produces OTP's `error:{badmap, Val}` with reason
    /// code index 18 (`EXC_BADMAP`).
    #[test]
    fn badmap_shape_matches_otp() {
        let arg = Term::int(42);
        let exc = Exception::badmap_no_interner(arg.clone());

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
}

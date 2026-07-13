# dreamvm-error

Status: ready
Milestone: v0.2 (badarg_no_interner / badarith_no_interner added at B3b); v0.4 (BigInt exception, undef_no_interner, flag-mask fix, stacktrace plumbing); post-v0.5 (BifFn type alias hoisted here from 12 BIF crates; BifReturn enum added for trap-state-on-process refactor); v0.6 (dedicated exception oracle wired DREAM-side; badkey/try_clause reason-code indices corrected; scope-doc API sync); v0.7 NIF-1 (BifReturn -> NativeOutcome: Except folds the outer Result, AwaitMailbox reserved, ApplyFunCall doc-hidden, Trap non-Clone by construction; BifFn returns bare NativeOutcome, ADR 0025)
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's exception machinery. Owns the three-class taxonomy (error /
exit / throw), the runtime `Exception` value that carries class,
reason, and stack trace, the `freason`-compatible field layout that
mirrors BEAM's process-local exception state, and the stack-trace
generation machinery. Provides the data shapes that `dreamvm-interp`
uses for try/catch unwinding; the dispatch-loop mechanics that
consume those shapes live in `dreamvm-interp`. Ships try/catch in
v0.1 because the factorial test path requires it for
`error:badarith` propagation (decision-deck #14).

Sits at layer 5, above `dreamvm-term` (which it depends on for
`Term` and identity types) and below `dreamvm-ir` and
`dreamvm-interp` (which consume it).

## Scope

- **`pub struct AppEnvLookupError`** -- an opaque, source-preserving boundary
  error for typed application-config reads. It lets the codec and BIF
  environment distinguish an absent key from a runtime lookup failure without
  depending on interpreter or ETS types.
- **`pub struct Exception`** -- the runtime exception value,
  process-local, set on raise, cleared on catch:
  - `class: Class` -- one of `Error`, `Exit`, `Throw`.
  - `flags: ExceptionFlags` -- packed bitfield mirroring BEAM's
    `freason` flag bits (log, savetrace, arglist, has_ext_info,
    native). Represented as a newtype wrapping `u16`; zero is the
    common-case "plain error" value.
  - `value: Term` -- the exception reason (the term inside
    `error(Reason)` / `exit(Reason)` / `throw(Value)`).
  - `stack_trace: StackTrace` -- captured at raise time; use
    `StackTrace::empty()` as the zero-allocation no-trace sentinel.
    `StackTrace::is_empty()` is the idiomatic test for "no trace".
  - `top_frame_args: Option<Box<Term>>` -- the `erlang:error/2`/`error/3`
    argument list, set by `Exception::error_2`/`error_3` under
    `EXF_ARGLIST`. When `Some`, the interpreter's stacktrace builder
    substitutes it for the function arity in the innermost frame, so
    `process_info(P, current_stacktrace)` and a caught `__STACKTRACE__`
    show `{M, F, Args, Loc}` rather than `{M, F, Arity, Loc}` (OTP
    `save_stacktrace`/`build_stacktrace`, `beam_common.c:477-494,1247-1252`).
    `None` for every other exception. Boxed so the common-case `None`
    keeps `Exception` pointer-sized on the BIF hot path. DREAM keeps
    `Reason` and `Args` split apart rather than packing `{Reason, Args}`
    into `value` the way OTP's `fvalue` does, because every `value`
    reader expects the caught reason directly; the split is reassembled
    only at the stacktrace boundary.
  - `synthetic_top_frame: Option<Box<(Term, Term, Term)>>` -- a
    `(Module, Function, ArgsOrArity)` frame prepended before the
    raise-site frame for `error:undef` raised from a missing-dispatch
    path, matching the `{M, F, Args, []}` top frame OTP's
    `error_handler:undefined_function/3` produces. `None` except on the
    undef-from-dispatch path.
  - `captured_stack: Option<Box<Term>>` -- the materialised
    `[{M, F, Args_or_Arity, Loc}, ...]` stacktrace captured at an
    uncaught `error`-class raise, so the original (innermost) stack
    survives re-throws on the way to the scheduler, which builds the
    exit reason as `{Value, Stack}` (OTP `handle_error` /
    `terminate_proc`). `None` for the common in-flight case.
  - `top_frame_error_info: Option<Box<Term>>` -- the EEP-54
    `error_info` map carried by `erlang:error/3`, prepended to the top
    frame's Extra proplist as `{error_info, Map}` at stacktrace-build
    time under `EXF_HAS_EXT_INFO`. `None` for every other exception.
  - `provided_stacktrace: Option<Box<Term>>` -- a caller-supplied
    stacktrace term to re-raise VERBATIM, set only by `erlang:raise/3`
    (the `raw_raise` opcode + the `bif_raise_3` BIF). OTP `raise_3`
    (`bif.c:1634`) stores the supplied trace as `c_p->ftrace` unchanged
    when it fits `erts_backtrace_depth`; a later `try ... catch C:R:S`
    returns it exactly. When `Some`, the interpreter's stacktrace
    boundary returns this term (capped at `backtrace_depth`, OTP floor of
    1) INSTEAD of rebuilding from the live call stack, so wrappers that
    catch + re-raise with a doctored trace are preserved. `None` for
    every runtime-generated exception. Boxed for the pointer-sized
    common case, like the sibling materialised-term slots.

- **`pub enum Class`** -- the three-class taxonomy:
  - `Class::Error` -- programming error; stack trace generated by
    default; logged on process termination.
  - `Class::Exit` -- explicit process termination; not necessarily
    a bug; no stack trace by default.
  - `Class::Throw` -- non-local return; if uncaught becomes a
    `nocatch` error.

- **`freason` field layout** -- mirrors BEAM's `freason` encoding
  on the Process struct (`erts/emulator/beam/error.h:49-52`):
  - Bits 0-1: exception class tag (maps to `Class` discriminant).
  - Bits 2-9: exception flags (log, native, savetrace, arglist,
    restore_nfunc, has_ext_info, panic, thrown).
  - Bits 10-14: index into the 23-entry pre-built exception code
    table, using OTP's real indices (badarg=3, badarith=4,
    badmatch=5, ..., try_clause=16, badmap=18, badkey=19; slots 0-2
    are internal_error / normal / internal_error). The indices are
    not renumbered: they match `error_atom[]` in `beam_common.c:382`
    one-for-one.
  `ExceptionFlags` exposes these as named boolean accessors;
  the raw layout is an implementation detail.

- **`pub struct StackTrace`** -- the raw stack trace:
  - `frames: Vec<StackFrame>` -- capped at `DEFAULT_BACKTRACE_SIZE`
    (8, matching OTP) on capture. `StackTrace::empty()` is the
    zero-allocation no-trace sentinel; `StackTrace::is_empty()` tests
    for it. A `materialized` flag was considered but deferred: no v0.1
    consumer reads it; JIT-debug-info materialisation lands at v0.4
    with `dreamvm-jit-cranelift`.

- **`pub enum StackFrame`** -- cross-language frame shape:
  - `Erlang { module: AtomIndex, function: AtomIndex, arity: u32,
    location: Option<Location> }` -- an Erlang / Elixir / Gleam
    BEAM frame; location holds file name and line number. NOTE: the
    interpreter does not construct `StackFrame::Erlang` values -- it
    builds the OTP `[{M,F,A,Loc}]` stacktrace TERM directly from the live
    call stack (`build_stacktrace_term`), reading the `{file, line}` for
    each frame from the module's `DreamModule::line_map` (loader `Line`
    chunk -> IR lowering). This struct's `Location` slot is the typed
    mirror of that term shape; it is populated only if a future
    `StackFrame`-ring capture path is added. The `error/2` argument
    list is NOT carried here: `StackFrame` has no constructors yet (the
    interpreter builds its stacktrace term from the live call stack, not
    from a captured `StackFrame` ring), so the arglist lives on
    `Exception::top_frame_args` -- the term that actually crosses the
    BIF -> interpreter boundary -- and is substituted into the top
    frame's arity slot at term-build time. A `StackFrame` arglist field
    would be a costume on a never-constructed variant.
  - `Rust { name: &'static str }` -- a Rust BIF / runtime-hook frame.
    The v0.1 shape carries only the static symbol name (e.g.
    `"dreamvm_bif_erlang::arith::add"`); richer DWARF-resolved
    file/line shapes land with the `#[bif]` macro at v0.2+. Formatted
    separately from Erlang frames in error reports.

- **`pub struct Location`** -- `{ file: AtomIndex, line: u32 }`.
  `file` is stored as `AtomIndex` rather than `String`: file paths
  recur heavily across frames in a trace (every frame from the same
  module shares the same path), so interning avoids per-frame heap
  allocation and enables O(1) equality comparison.

- **Pre-built exception constructors** -- match BEAM's pre-built
  exception table (the reason-code index in `ExceptionFlags` matches
  OTP's `error_atom[]` slot, `beam_common.c:382`). Two families:

  - *Interner-based* (take `&impl AtomInterner` to materialise the tag
    atom): `badarg`, `badarith`, `badmatch(V)`, `case_clause(V)`,
    `function_clause`, `if_clause`, `undef`, `badfun(V)`,
    `badarity(Fun, Args)`, `nocatch(V)`.
  - *Interner-free* (`*_no_interner`, for `#[bif]`-generated shims and
    dispatch arms that have no `AtomInterner`; the tag atom is cached
    in a `OnceLock`): `badarg`, `badarith`, `badrecord(V)`,
    `function_clause`, `undef`, `undef_with_mfa(M, F, ArgsOrArity)`
    (synthesises the missing-MFA top frame), `timeout_value`,
    `system_limit`, `badmatch(V)`, `case_clause(V)`, `try_clause(V)`,
    `if_clause`, `badfun(V)`, `badarity(Fun, Args)`, `badkey(Key)`,
    `badmap(V)`.

  `nocatch(V)` -- `error({nocatch, V})` -- is emitted when a `throw`
  escapes all catch frames; it carries no reason-code index (a runtime
  promotion, not a static BEAM code).

- **Generic constructors**:
  - `Exception::error(reason: Term)` -- generic error class.
  - `Exception::error_2(reason: Term, args: Term)` -- `erlang:error/2`;
    keeps `reason` as the caught value and captures `args` in
    `top_frame_args` under `EXF_ARGLIST` (OTP `EXC_ERROR_2`,
    `error.h:122`).
  - `Exception::error_3(reason: Term, args: Term, error_info: Term)` --
    `erlang:error/3`; additionally captures the EEP-54 `error_info`
    map in `top_frame_error_info` under `EXF_HAS_EXT_INFO` (OTP
    `EXC_ERROR_3`, `error.h:126`).
  - `Exception::exit(reason: Term)` -- generic exit class.
  - `Exception::throw(value: Term)` -- generic throw class.

- **`pub type BifFn`** -- the canonical BIF function-pointer alias, hoisted here
  from the 12 BIF crates that previously each redefined it verbatim. Current
  signature: `fn(args: &[Term]) -> NativeOutcome` (no interner parameter; atom
  materialisation in BIF bodies uses the `OnceLock`-cached interner-free
  constructors). Every BIF crate re-exports it via `pub use dreamvm_error::BifFn`.
  NIF-1 (ADR 0025) folded the outer `Result`: the FULL-entry shim now returns
  `NativeOutcome` directly (the raise path is the `Except` variant). Inner
  `#[bif]` function bodies still return `Result<Term, Exception>` (or
  `Result<NativeOutcome, Exception>` for trapping/HO bodies); the macro shim
  performs the fold at the boundary (`Ok(t)` -> `Return(t)`, `Err(e)` ->
  `Except(e)`).

- **`pub enum NativeOutcome`** (was `BifReturn`) -- the single "native outcome
  protocol" every native BIF dispatch resolves to (NIF-1, ADR 0025). The
  author-facing protocol is four outcomes:
  - `Return(Term)` -- the BIF returned a value; execution continues normally.
  - `Except(Exception)` -- the BIF raised. Folds what used to be the outer
    `Result::Err`, so a dispatch site matches ONE exhaustive enum.
  - `Trap(Pin<Box<dyn Future<Output = Result<Term, Exception>> + Send + 'static>>)`
    -- the BIF cannot complete synchronously. The future resolves to a
    `Result` so an async error can inject an exception at resume. The
    dispatcher installs it on `Process.pending_trap` (routed via
    `InterpError::Trapped`); BIF bodies emit it via `trap_io`.
  - `AwaitMailbox(MailboxAwait)` -- park the calling process on an internal,
    reference-shaped selective receive. A raw await returns its match, timeout,
    or interruption result. An internal specialist can attach a single-use
    continuation that decodes the owned outcome and returns a final term or
    exception before bytecode continues. `MailboxAwait` also carries any
    monitor or alias cleanup owned by the protocol.
  Plus one INTERNAL, `#[doc(hidden)]` variant not part of the author surface:
  - `ApplyFunCall { cont: ApplyFunContinuation }` -- the interpreter's
    higher-order-BIF resume mechanism (`maps:update_with`, `ets:foldl`/`foldr`,
    lists HO BIFs); `cont` carries the HO BIF's resume state. No NIF author
    constructs it; the `#[bif]` macro is structurally unable to emit it (the
    HO resume path is interp-internal, not the macro shim).
  Impls: `Debug` (manual; the boxed future is not `Debug`), `PartialEq`
  (`Trap`/`AwaitMailbox` never equal), `From<Term>` (wraps `Return`), and a
  convenience `into_sync_result(self) -> Result<Term, Exception>` (`Return` ->
  `Ok`, `Except` -> `Err`; panics on `Trap`/`ApplyFunCall`). Deliberately NOT
  `Clone`: a `Trap` future is a live single-owner computation, and the old
  `BifReturn::Clone` panicked on `Trap` -- that landmine is removed by
  construction.

- **`pub enum ApplyFunContinuation`** -- typed resume state for a
  higher-order BIF that parked inside `apply_fun`. Variants:
  `MapsUpdateWith3`/`MapsUpdateWith4` (splice the closure result back into
  the map at the matched index) and `EtsFold` (loop over a pre-snapshotted
  object Vec with the running accumulator). Lives here so `dreamvm-process`
  (layer 6) can carry it on `PendingApplyFun` without depending on the ETS
  crate. `pub enum EtsFoldKind { Left, Right }` records the fold direction.

- **`pub struct BifRegistration`** -- one `#[bif]`-emitted dispatch-table
  entry, submitted via `inventory::submit!` and collected by
  `inventory::collect!`. Public fields: `module`, `function`, `arity`,
  `cost`, `func: BifFn`. `BifTable::new()` (in `dreamvm-bif-erlang`) walks
  the inventory iterator to build the merged table at startup. Lives here
  because every BIF crate already depends on `dreamvm-error` for `BifFn`.

- **`pub struct CatchFrame`** -- the data shape a try/catch entry
  pushes: `label` (resume target), `stack_depth` (call-stack watermark),
  `y_stack_depth` (`y_top` watermark restored on unwind), and `heap_top`
  (heap watermark for recovering in-body binary allocations). The
  interpreter allocates these on its virtual stack; this crate defines
  the shape; `dreamvm-interp` manages the stack.

- **Stack-trace primitives** -- `StackTrace::empty()`, `::new()`,
  `::push(frame)`, `::frames()`, `::depth()`, `::is_empty()`. v0.1 ships
  the data shape and the push-based construction path used by the
  interpreter; runtime capture from raw code pointers
  (`StackTrace::capture(depth)`) and lazy materialization through a
  `ModuleMeta` trait are v0.6-IN BEAM-compat gaps. `to_beam_tuple` emits
  `[]` for the stacktrace element, which is BEAM-compatible for code
  that does not inspect the trace.

- **Conversion helpers** -- `Exception::to_beam_tuple(&self, interner:
  &impl AtomInterner) -> Term` produces the `{Class, Reason,
  Stacktrace}` shape OTP expects from `try`/`catch` pattern matching.
  v0.1 always returns `Nil` (`[]`) for the stacktrace element; live
  trace materialisation arrives with `dreamvm-interp`'s try/catch in
  B5. `Class::as_str(&self) -> &'static str` yields `"error"` /
  `"exit"` / `"throw"`; the atom interning happens in `to_beam_tuple`,
  not in `Class` itself.

## Out of scope

### Out of domain

- **Dispatch-loop unwinding.** Walking the interpreter's virtual
  stack to find the nearest `CatchFrame` and jumping to the resume
  target is `dreamvm-interp`'s concern. `dreamvm-error` provides
  `CatchFrame` and `Exception`; the loop that consumes them lives
  one layer up.
- **Rust panic-to-exception conversion via `#[bif]` macro.** The
  `catch_unwind` wrapper that converts a Rust BIF panic into a
  catchable `Class::Error` exception is generated by
  `dreamvm-bif-macro`. That macro lands at v0.2; the conversion
  contract is defined in the error model but the macro glue is not
  here.
- **Cross-process exception propagation via links and monitors.**
  Exit signals, `trap_exit` flag, `send_exit_signal`, and the
  `{'EXIT', Pid, Reason}` message shape are `dreamvm-process`
  concerns at v0.2+. `dreamvm-error` owns the exception value;
  the signal machinery is elsewhere.
- **Crash dump generation.** Node-wide crash capture (all process
  stacks, ETS tables, scheduler state) is an ops-tier concern
  documented in the ops story. Not a foundation-tier
  responsibility.
- **Structured error reporting and telemetry sinks.** `ProcessExit`
  streaming to OpenTelemetry / Sentry / Rollbar is a v0.5+
  ops-story feature. This crate provides the data; the sinks live
  elsewhere.

### Deferred (with engineering reason)

- **Full BEAM stack trace with JIT-emitted debug info.** The JIT
  emits PC-to-source mappings that the stack trace materializer
  needs to resolve JIT'd frames. The materializer extension point
  is present but the JIT path is a no-op. v0.6-IN (BEAM parity;
  trigger: JIT landing).
- **Improved diagnostic messages with type context.** Type-enriched
  error messages ("argument 1: expected list(), got binary()") per
  the beam-improvements design require the type lattice from
  v0.4+'s type-system leverage work. *Engineering reason:* the
  type inference pass has no v0.1 form; messaging lands as a plain
  BEAM-compatible string until then.
- **`StackTrace::capture(depth)` runtime collection.** v0.1 ships the
  push-based construction path (`StackTrace::new()` +
  `::push(frame)`) used by the interpreter when assembling a trace
  during unwinding. Raw code-pointer collection is deferred to v0.2.
  *Engineering reason:* runtime capture from interpreter PCs requires
  the per-frame `(module, function, arity, location)` lookup that
  `dreamvm-interp` populates only at v0.2 when `FuncInfo` writes into
  the call frame for stack-trace generation (see `dreamvm-interp`
  Open questions). Capturing before that population exists would
  yield empty or fabricated frames.

## Definition of done (v0.1)

- `Exception`, `Class`, `ExceptionFlags`, `StackTrace`,
  `StackFrame`, `Location`, `CatchFrame` types defined and public.
- All three `Class` variants present; `Class::as_str` returns the
  correct atom name (`"error"` / `"exit"` / `"throw"`).
- Pre-built exception constructors (`badarg`, `badarith`,
  `badmatch`, `case_clause`, `function_clause`, `undef`, `nocatch`,
  `error`, `exit`, `throw`) compile and produce the correct
  `Exception` shape.
- `StackTrace::empty()`, `::new()`, `::push(frame)`, accessors, and
  the bounded-ring cap (`DEFAULT_BACKTRACE_SIZE = 8`) are present;
  `StackTrace::capture(depth)` deferred to v0.2 (see Deferred section).
- `Exception::to_beam_tuple` produces the `{Class, Reason,
  Stacktrace}` triple OTP expects; the stacktrace slot is `[]` at v0.1
  per the StackTrace deferral above.
- Real-fixture: `exceptions.erl` ships under `dreamvm-test-fixtures`
  with clauses for each class (`raise_error/1`, `raise_throw/1`,
  `raise_exit/1`, `divide/2`). The `raise_error/1` path is wired into
  the `dreamvm-interp` oracle (committed under
  `crates/dreamvm-interp/tests/oracles/interp_oracle.toml`), proving
  end-to-end exception construction + propagation against OTP 29.0.1.
  Throw / exit / `error(badarith)` oracle entries are deferred to v0.2
  (see Deferred section).
- Differential oracle: a dedicated committed oracle ships at
  `crates/dreamvm-error/tests/oracles/exception_oracle.toml` (OTP
  29.0.1-captured class + reason-term shapes). The DREAM side consumes
  it via `tests/oracle.rs` (`exception_shape_differential_oracle`),
  asserting each constructor reproduces the committed class and reason
  shape. `cargo xtask gen-exception-oracle` runs the OTP-side
  spot-check against the same scenarios. The `dreamvm-interp` oracle
  continues to cover end-to-end construction + propagation.
- `error/1` propagation works end-to-end through the exceptions
  fixture: `exceptions:raise_error(1)` raises, the interpreter
  unwinds to the top frame, and the exception class matches OTP via
  the committed oracle entry.
- Scope doc bumped to `Status: ready` after the release-readiness
  walk per ADR 0005.

## Performance budget

- **Exception construction** (pre-built variants): one interner call
  per construction (~100ns for an Arc-cloned existing atom on the hot
  path). The 50ns target applies to the *cached* case (atom already
  in the table); first-construction costs more due to write-lock
  acquisition. v0.2 may introduce static `am_badarg` etc. constants
  in `dreamvm-atom-table` to skip the interner call on the hot path.
- **Stack-trace capture** at the 8-frame default
  (`DEFAULT_BACKTRACE_SIZE`): under 500ns. Raw code-pointer collection
  only; no symbol resolution.
- **Stack-trace materialization** (lazy; cold path): "don't be
  embarrassing" -- not gate-kept at v0.1. Materialization is
  ~microseconds at typical depths; only fires when a trace is
  printed or inspected.
- **try/catch entry and exit** (no exception raised): zero
  allocation; the catch-counter increment/decrement is the only
  cost. Under 5ns.
- **Success path** (no exception in flight): zero allocation;
  the `Option<StackTrace>` is `None`; no overhead to code paths
  that never raise.

The numeric bounds above are projections from the data shapes
(`Arc<str>` clone for interned atom names; bounded `StackTrace` ring;
zero-allocation `Exception` value layout) rather than measured
budgets. Not measured at v0.1; a criterion harness lands with v0.2
alongside the `StackTrace::capture` work and the static
`am_badarg`-style atom constants in `dreamvm-atom-table`.

- **Real fixture (`exceptions.erl`)**: clauses for each class
  (`raise_error/1`, `raise_throw/1`, `raise_exit/1`, `divide/2`)
  ship under `dreamvm-test-fixtures`. The `raise_error/1` clause is
  driven through the `dreamvm-interp` oracle at v0.1, proving the
  full construction + propagation path against OTP 29.0.1.
- **Differential oracle**: the dedicated
  `crates/dreamvm-error/tests/oracles/exception_oracle.toml` is
  consumed DREAM-side by `tests/oracle.rs`
  (`exception_shape_differential_oracle`), which asserts each
  constructor's class + reason-term shape against the OTP-captured
  values; `cargo xtask gen-exception-oracle` runs the OTP-side
  spot-check. The `dreamvm-interp` oracle additionally covers
  end-to-end construction + propagation.
- **Constructed-input tests**: per-constructor Rust tests in
  `crates/dreamvm-error/tests/exception_constructors.rs` build each
  pre-built `Exception` and assert `class`, `value`, reason-code
  index, and `to_beam_tuple` shape; `tests/class.rs` covers `Class`
  (`as_str`, `freason_tag`); `tests/flags.rs` covers the `freason`
  bit layout; `tests/stack_trace.rs` covers the bounded ring. The
  inline `#[cfg(test)]` module in `src/exception.rs` covers
  `error_2`/`error_3` arglist + `error_info` capture and `badmap`.
- **StackTrace push tests**: verify the bounded ring caps at
  `DEFAULT_BACKTRACE_SIZE = 8` frames; `is_empty` / `depth`
  accessors covered.

## Runtime stance

Sans-io. Pure data and algorithms. No `tokio`, `async-std`,
`socket2`, `mio` dependencies; no async functions. Per ADR 0002,
foundation tier.

## Dependencies

- `dreamvm-term` (workspace dep). `Term`, `AtomIndex`, and identity
  types.
- `erly-symbols` (workspace dep). Canonical atom identity for frame
  module / function atoms.

## Open questions

- **`ModuleMeta` trait shape for lazy materialization.** The
  materializer needs a `PC -> (module, function, arity, location)`
  lookup. The trait shape needs agreement with `dreamvm-loader`'s
  module registry interface before the first materialization test
  can be written. Trigger: `StackTrace::capture` work at v0.2.
- **Stack frame format for Rust BIF frames at v0.1.** Without the
  `#[bif]` macro (v0.2), Rust frames in v0.1 traces are raw symbol
  names from `backtrace`. v0.1 omits Rust frames from the trace
  entirely (the `Rust` variant is shape-only with no producer);
  decide the formatter when stack-trace materialization lands.
- **`nocatch` promotion.** When a `throw` escapes all catch frames,
  BEAM promotes it to `error({nocatch, Value})`. v0.1 has no
  try/catch unwinding (deferred to v0.2 with the `Try`/`TryCaseEnd`
  opcodes in `dreamvm-interp`); the promotion lands when those
  opcodes do. Confirm at that point whether the conversion happens
  in `dreamvm-error` (exception-shape rule) or `dreamvm-interp`
  (loop mechanic).

### Post-mortem follow-ups (v0.5 pickup)

Items deferred from v0.3/v0.4 that need v0.5 attention.

- **Stacktrace machinery** (post-mortem I). PARTIALLY resolved at
  v0.4 G2-main: stacktrace plumbing landed; `dreamvm-ir` has
  `function_at_ip` for frame resolution; `ExceptionFlags` flag-mask
  fix shipped. `erlang:get_stacktrace/0` still returns `[]` at
  runtime -- the materialisation integration with OTP error_logger /
  SASL is a v0.6-IN BEAM-compat gap.
- **Exception class shape audit** (post-mortem J). RESOLVED at v0.6:
  the dedicated exception oracle (`tests/oracle.rs` against
  `exception_oracle.toml`) now pins the class atom and reason-term
  shape DREAM-side for the committed scenarios, and the `flags.rs`
  tests pin every `freason` flag bit and the reason-code index against
  OTP's `error.h`. The badkey/try_clause reason-code indices that had
  silently dropped to the generic `EXC_ERROR` layout were corrected to
  OTP's slots 19 and 16. Remaining gap: the oracle covers the
  pre-built constructor set, not every interner-based path; expand
  entries as new exception sites land.
- **`REASON_CODE_MASK` retro-audit** (E.1, post-v0.4 residual; LOW,
  likely-moot). The mask was corrected `0xFC00 -> 0x7C00` (5-bit, excludes
  reserved bit 15) at v0.4 G2-main. Any pre-v0.4 test asserting on raw
  flag values under the broken mask would have flipped at that fix, so
  the risk is largely already realised; this is a confirm-only sweep that
  no v0.2/v0.3 test silently depends on the old mask.

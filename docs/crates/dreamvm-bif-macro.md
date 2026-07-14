# dreamvm-bif-macro

Status: ready
Milestone: v0.2
Layer: exempt -- proc-macro crate (per ADR 0001)

## What this crate is

`dreamvm-bif-macro` is the proc-macro crate that provides the `#[bif]`
attribute for declaring DREAM native functions (BIFs). From v0.2 onward,
every BIF DREAM ships is written via `#[bif]` (ADR 0003). The macro
generates the per-pool monomorphized wrapper, the reduction-cost function,
and metadata constants from a simple attributed Rust function, eliminating
the repetitive boilerplate that v0.1's hand-written BIFs required.

The crate is compile-time only. Generated code references types in the consumer
crate's context. When an application depends only on `dreamvm-native`, the
macro detects that facade (including a renamed Cargo dependency) and routes
its generated implementation paths through `dreamvm_native::__private`.
First-party BIF crates with direct component dependencies keep their direct
paths.

## Scope

- **`#[bif(module, name, arity, cost)]` attribute macro** -- the primary
  public export. Annotates a Rust function to declare it as a BEAM BIF.
  The optional `wants_process = true` attribute (v0.3 E1) selects the
  process-aware wrapper variant (see below).

- **Generated inner function** -- the user's body, renamed to
  `<fn_name>_inner`. Preserves all user-supplied attributes and doc
  comments, and additionally carries `#[doc(hidden)]` so the renamed
  inner does not leak into the consumer's `cargo doc` output.

- **Typed synchronous signatures** -- a normal or environment-aware BIF may
  accept any owned `Decode` value or an immutable `DecodeRef` borrow such as
  `&str` and `&[u8]`. A raw `&Term` borrows the incoming value without cloning.
  It may return an owned `Encode` value, either directly or
  as `Result<T, Exception>`. Decode failures become `error:badarg` before the
  body runs. A parameter or return type ending in `Term` bypasses the codec and
  preserves the raw-term authoring form. Dirty BIFs retain their distinct
  owned-argument and raw-term return contract.

- **Generated cost function** -- `fn <fn_name>_cost(&Term, ...) -> u32`.
  Evaluates the cost DSL against the raw arguments before typed decoding.
  Parameters are `_`-prefixed to suppress unused-variable warnings for the
  common `cost = N` case.

- **Generated per-pool wrapper** -- `pub fn <fn_name>_bif<P: SchedulingPolicy>`.
  Extracts arguments from `&[Term]`, applies reduction cost scaled by
  `P::COST_MULTIPLIER_NUMERATOR / COST_MULTIPLIER_DENOMINATOR`, decodes typed
  arguments, calls the inner function, encodes typed returns, and isolates Rust
  panics as `error:rust_panic`. A conversion failure records `badarg` and
  returns `Term::NON_VALUE`. The FULL-entry shim returns `NativeOutcome` (ADR
  0025), folding a successful value to `Return` and an exception to `Except`.
  Trapping and higher-order bodies still return
  `Result<NativeOutcome, Exception>`. The two-entry selection is static: a
  pure BIF gets both the FULL shim and the FAST `bif_X_bif` pool wrapper (bare
  `Term`, byte-identical to the pre-NIF-1 codegen); a trapping/HO BIF
  (`is_native_outcome`) gets the FULL shim ONLY -- no fast entry, which is what
  removed the old pool-wrapper panic-on-`Trap`/`ApplyFunCall` arms.

- **Generated registry shim** -- `pub fn <fn_name>_shim`. A thin
  registry-adapter wrapper distinct from the per-pool wrapper above:
  it asserts arity (`debug_assert_eq!`), decodes the declared arguments, and
  calls the inner function. It does NOT charge
  reductions or catch panics (those live on the per-pool wrapper). Its
  signature depends on the BIF kind -- `fn(&[Term]) -> NativeOutcome` for a
  normal BIF, and a `(caller, args, table)` triple for
  a `wants_process = true` BIF. The shim is what `BIF_REGISTRY` /
  `PROCESS_BIF_REGISTRY` store as their `func` field. Carries
  `#[doc(hidden)]`.

- **Generated metadata constants** -- `<FN_NAME>_MODULE: &str`,
  `<FN_NAME>_NAME: &str`, `<FN_NAME>_ARITY: u32`. All three are
  `#[doc(hidden)]` (they do not surface in `cargo doc`); they remain
  `pub` for programmatic use by the runtime.

- **Generated `inventory::submit!` registration** -- for a normal
  (`wants_process = false`) BIF, an `::inventory::submit!` block
  registering a `::dreamvm_error::BifRegistration` (module, function,
  arity, cost, and the shim `func`). The runtime collects these at
  startup to build its dispatch table. Suppressed for
  `wants_process = true` BIFs, which are hand-wired into
  `PROCESS_BIF_REGISTRY` instead (their shim signature differs). Because
  the expansion emits `::inventory::submit!`, a consumer crate that
  defines normal `#[bif]`s must depend directly on `inventory` (see
  Dependencies).

- **Cost expression DSL** (v0.2 Phase 1 scope):
  - Literal integer: `cost = 1`.
  - `len(argN)` call returning the list/binary length of the Nth arg
    (1-indexed); falls back to 1 for non-list/non-binary terms.
  - Binary arithmetic: `+`, `-`, `*`, `/` combining the above.
  - Parentheses for grouping.
  - Division by zero guard: `div` in the DSL returns 0 on zero divisor ("free BIF", aligns with the wrapper's outer `checked_div -> unwrap_or(0)` policy scaling).
  - `+`, `-`, `*` saturate at `u32::MAX` via `saturating_add` /
    `saturating_sub` / `saturating_mul`. Division uses plain integer
    division behind the zero-guard above (the quotient is always `<=` the
    dividend, so it cannot overflow). `len(argN)` itself saturates the
    cons-cell count and clamps a binary's byte length to `u32::MAX`.

- **`wants_process = true` extension** (v0.3 E1) -- generates a
  process-aware wrapper. The user function must have `arity + 2` parameters:
  `caller: &Pid` first, the normal `arity` Erlang args in the middle, and
  `table: &mut ConcreteTableType` last. The generated wrapper signature:
  ```rust
  pub fn bif_foo_bif<P, Proc>(
      process: &mut Proc,
      caller: &::dreamvm_term::Pid,
      table: &mut ConcreteTableType,   // concrete from user's fn param
      args: &[::dreamvm_term::Term],
  ) -> ::dreamvm_term::Term
  where
      P: ::dreamvm_bif_traits::SchedulingPolicy,
      Proc: ::dreamvm_bif_traits::BifProcess,
  ```
  The table type is taken directly from the user's last parameter type
  (concrete, not generic), so no layer violation in `dreamvm-bif-traits`.
  The cost function sees only the middle `arity` Erlang params.

- **Arity validation** -- compile error if `arity = N` does not match the
  Rust function's actual parameter count (or `arity + 2` when
  `wants_process = true`).

- **Unknown key rejection** -- compile error on any unrecognised `#[bif]`
  attribute key (e.g. `trapping = true` before trapping support lands).

- **`arg0` rejection** -- cost DSL arguments are 1-indexed; `arg0` is a
  compile error with a clear message.

- **Self-receiver rejection** -- `fn bif_foo(&mut self, ...)` is rejected
  at macro time.

## Out of scope

### Out of domain

- **BIF semantics.** The macro owns wiring, not behaviour. Correctness of
  what a BIF computes is the BIF author's responsibility.
- **Scheduler policy implementation.** `SchedulingPolicy`, `Process`,
  `LatencyPolicy` etc. live in `dreamvm-interp` (introduced at A1).
- **BIF dispatch table (BifTable).** The runtime dispatch table and MFA
  lookup live in `dreamvm-bif-erlang` (v0.1) and will be rewritten at B3.
- **Runtime types (Term, Exception, AtomInterner).** These live in
  `dreamvm-term` and `dreamvm-error`. The macro generates code that
  references them by absolute path in the consumer's context; it does not
  own them.

### Deferred (with engineering reason)

- **`#[bif(trapping)]` and `TrappingBif<T>`** (v0.3). Trapping BIFs yield
  mid-call and need dispatcher trap-and-resume support. Per
  `scheduler-policy/discussion.md`, that infrastructure lands with multi-pool
  work at v0.3+. Attempting to use `trapping = true` at v0.2 is a compile
  error (unknown key).

- **A second native-typed JIT entry.** Typed author signatures still decode
  through the ordinary term entry. Generating an additional ABI that a JIT can
  call without term conversion requires a separate calling convention and
  optimizer contract; no current JIT call site consumes one.

- **`spec` annotation** (v0.5+). Erlang-spec string attached to the BIF for
  module-load-time type checking and JIT call-site verification. Deferred with
  `dreamvm-types` at v0.5+.

- **`size(argN)` and `depth(argN)` cost functions** (v0.3+). In-domain DSL
  extensions; deferred because no v0.2 BIF requires them, and adding without a
  consumer is premature abstraction.

- **Richer panic reason shape** (`{rust_panic, Msg}`) (v0.3+). Currently
  panics become `error:rust_panic` (a fixed atom). A richer
  `{rust_panic, Msg, Backtrace}` tuple lands at v0.3 when the process has a
  heap allocator for the message string.

- **Charge-on-error-path placement** (reduction-cost sub-project). The
  generated wrapper currently calls `process.charge_reductions(__cost)`
  once, before the body, on every path (success, raised exception, panic).
  The narrow correctness point is that C BEAM's `BIF_ERROR` does not
  refund or re-charge on the error path -- but moving the whole charge into
  the `Ok(Ok(t))` success arm only is NOT a clean independent fix, because
  the single `__cost` conflates two OTP quantities that must be charged on
  different paths: the fixed base call cost (pre-charged on ALL paths per
  `bif_instrs.tab:246` `c_p->fcalls = FCALLS - 1` ahead of the body, and
  NOT refunded by `BIF_ERROR` in `bif.h:230`) and the variable
  `BUMP_REDS`-equivalent work cost (charged as the body does work, so a
  BIF that hits `BIF_ERROR` early naturally never bumps it). Charging the
  success-only `__cost` would wrongly drop the base call cost on the error
  path, contradicting the pre-charge semantics. The correct disposition is
  to split base from variable cost and charge each on the right path, which
  is exactly the deferred reduction-cost model. Recorded as part of that
  set; the OTP-faithful target design lives in
  `docs/crates/dreamvm-bif-traits.md` ("Reduction-cost model" deferred
  entry). OTP source: `erts/emulator/beam/emu/bif_instrs.tab:227-246`;
  `erts/emulator/beam/bif.h:230-233`.

## Definition of done (v0.2)

- `#[bif(module, name, arity, cost)]` macro attribute compiles and produces
  the six generated items: the inner function, cost function, per-pool
  wrapper, registry shim, metadata constants, and -- for normal
  (`wants_process = false`) BIFs -- the `inventory::submit!` registration.
- Arity mismatch detected at compile time.
- Unknown keys detected at compile time.
- Cost DSL Phase 1 parsed at macro time: literal integers and `len(argN)`
  combined with `+`, `-`, `*`, `/`, and parentheses.
- `arg0` rejected with a clear compile error.
- Wrapper generates `process.set_exception(exc)` for `Err(exc)` returns and
  for panics; `process.charge_reductions(cost)` for reduction accounting.
  The wrapper is generic over `BifProcess` / `SchedulingPolicy`, so it
  compiles and runs against stub impls (`tests/compile_pass/non_process.rs`)
  as well as the live `dreamvm-interp::ProcessImpl<P>`.
- DSL unit tests, compile-fail UI tests, compile-pass fixtures, and typed
  synchronous runtime tests green.
- `cargo xtask check-layers` green (crate in excluded set as proc-macro).
- `just preflight` green (fmt + build + clippy + test + check-layers).
- [x] Scope doc at `Status: ready`; ADR 0005 7-item release-readiness checklist (Z3 walk: clean).

## Definition of done (v0.3 E1 extension)

- `wants_process = true` parsed without error; unknown keys still rejected.
- `arity + 2` parameter count enforced at compile time.
- Process-aware wrapper generated with the `(process, caller, table, args)`
  signature; concrete table type taken from the user's last fn parameter.
- Inner function renamed to `_inner`; cost function sees only the middle
  `arity` Erlang params (correct for cost DSL `argN` references).
- 17 DSL unit tests + 8 compile-fail trybuild tests still green (no regression).
- 1 compile-pass trybuild test (`tests/compile_pass/wants_process.rs`) green,
  exercising arity=0, arity=1, and arity=3 with end-to-end wrapper invocation.

## Performance budget

- **Macro expansion** (compile time): O(arity) token generation; no heap
  pressure beyond normal `proc_macro2` token tree allocation. No budget
  constraint; macro expansion is not on the hot path.
- **Generated cost function** (runtime): inlined; for a literal cost the
  compiler folds to a constant. For `len(argN)`: one field access or a
  short iteration; no allocation.
- **Generated wrapper overhead** (runtime): argument extraction from `args`
  slice (N array reads), one `catch_unwind` frame (zero overhead on the
  happy path with modern Rust's exception tables), one cost multiplication
  (folded for LatencyPolicy), one match arm.
- No formal benchmarks at A3. The criterion benchmark harness (C4 chunk)
  will set baselines for BIF dispatch overhead at v0.2.

## Test strategy

- **DSL unit tests** (17 in `src/cost.rs`): cover the tokenizer and parser
  for all grammar constructs; boundary cases (`arg0`, trailing tokens, unknown
  identifiers, overflow, whitespace variants). These run under `cargo test`
  with no external deps.

- **Compile-fail trybuild tests** in `tests/compile_fail/` verify that
  invalid `#[bif]` invocations produce the expected compile errors. Error
  messages are captured in committed `.stderr` sidecar files and diffed on each
  run. Cover: missing `module`, `name`, `arity`, `cost`; arity mismatch;
  unknown key; `arg0` in cost DSL; out-of-range `argN`; mutable borrowed
  synchronous arguments; and borrowed typed returns.

- **Compile-pass trybuild tests** (2 in `tests/compile_pass/`): exercise
  the generated wrapper end-to-end with stub `BifProcess` /
  `SchedulingPolicy` impls.
  - `wants_process.rs`: the `wants_process = true` path (arity 0, 1, 3).
  - `non_process.rs`: the default path, including the `inventory::submit!`
    registration and the `cost = "len(argN)"` DSL lowering (the
    list/binary length walk that no shipping BIF exercises). The
    `inventory` dev-dependency is required precisely because the default
    expansion emits `::inventory::submit!`.

- **Typed synchronous runtime tests** (`tests/typed_sync.rs`) call both the
  registry shim and fast wrapper. They cover owned and borrowed decode, typed
  return encoding, `badarg`, reduction charging on conversion failure, and the
  raw `Term` escape hatch. The assembled native-extension example covers the
  same path through the one-dependency SDK facade with a real BEAM caller.

- The B3 rewrite of `dreamvm-bif-erlang` is the real integration test:
  every shipped BIF compiles and dispatches through the live
  `dreamvm-interp::ProcessImpl<P>`.

- No `.beam` fixtures or differential oracle: this crate does not execute
  BEAM bytecode; its output is Rust code, not BEAM-observable behaviour.

## Runtime stance

Compile-time only. The `proc-macro = true` lib produces no runtime code.
The generated code runs in the consumer crate; its runtime stance is
determined by the consumer (typically sans-io per ADR 0002 for BIF crates).

## Dependencies

- `syn = "2"` (with `full` + `extra-traits` features) -- Rust item parsing.
- `quote = "1"` -- token stream construction.
- `proc-macro2 = "1"` -- typed token stream manipulation.
- `proc-macro-crate = "3"` -- resolve a renamed `dreamvm-native` dependency for
  the one-dependency SDK expansion.

**Dev dependencies:**

- `trybuild = "1"` -- compile-fail + compile-pass test harness.
- `dreamvm-bif-traits`, `dreamvm-term`, `dreamvm-error`, `erly-symbols` --
  support the compile-pass tests, which exercise the generated wrapper
  end-to-end with stub trait impls.
- `inventory` -- required by the `non_process.rs` compile-pass test, which
  compiles the default expansion's `::inventory::submit!` registration; a
  real consumer crate needs it for the same reason.

No runtime deps. First-party expansions reference component crates directly.
An SDK-only expansion reaches the same types through the facade's hidden
implementation reexports, so an application does not repeat DREAM's internal
dependency graph in its own manifest.

## Open questions

Resolved at B3 (shipped): `set_exception`/`charge_reductions` method
signatures, `inventory` registration type path (`::dreamvm_error::BifRegistration`),
`Term::NON_VALUE` constant path (lives at `::dreamvm_term::Term::NON_VALUE`),
`Atom::from_static` (replaced by per-wrapper `OnceLock<Atom>`). The
`len(argN)` cost DSL lowers to a list/binary length walk over the public
`Term`/`Repr` surface (matching `&term.0` against `Repr::Cons` / `Repr::Binary`);
no `Term::as_list_len()` accessor is needed.

- **Per-wrapper OnceLock rust_panic atom copies** (v0.6 cleanup candidate).
  N `#[bif]`-annotated functions allocate N copies of the `rust_panic` atom
  string (one `OnceLock<Atom>` each). Negligible at current BIF counts; could
  be hoisted to a single `pub static RUST_PANIC_ATOM` in `dreamvm-error` if
  BIF count grows into the thousands.

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **Panic payload dropped** (v0.3 enrichment). The wrapper's `catch_unwind`
  recovery branch produces `error:rust_panic` and silently drops the panic
  payload. At v0.3, when the process has a heap allocator, the wrapper should
  capture the panic message in the exception reason (a `{rust_panic, Msg}`
  tuple) to aid debugging.

- **`debug_assert_eq!` arity check** (production-hardening). The generated
  wrapper uses `debug_assert_eq!` to verify `args.len() == arity`. The
  interpreter is trusted to pass the right arity, and this is sufficient for
  correct bytecode. A hard `assert_eq!` or checked rejection path would catch
  interpreter bugs faster; deferred as a hardening item (trigger: production
  hardening sweep or a real interpreter mis-dispatch surfaces).

- **`is_result_return` is a syntax heuristic.** The macro recognises a return
  whose final path segment is `Result`, including `std::result::Result`.
  Opaque type aliases cannot be resolved by a proc macro and are treated as
  bare return values. BIF authors should spell `Result<T, Exception>` at this
  boundary.

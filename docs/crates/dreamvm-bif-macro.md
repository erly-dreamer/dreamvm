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

The crate is compile-time only: `proc-macro = true`, no runtime deps. The
generated code references types in the consumer crate's context.

## Scope

- **`#[bif(module, name, arity, cost)]` attribute macro** -- the primary
  public export. Annotates a Rust function to declare it as a BEAM BIF.
  The optional `wants_process = true` attribute (v0.3 E1) selects the
  process-aware wrapper variant (see below).

- **Generated inner function** -- the user's body, renamed to
  `<fn_name>_inner`. Preserves all user-supplied attributes and doc
  comments.

- **Generated cost function** -- `fn <fn_name>_cost(...)  -> u32`.
  Evaluates the cost DSL expression at call time. Parameters are
  `_`-prefixed to suppress unused-variable warnings for the common
  `cost = N` (literal) case.

- **Generated per-pool wrapper** -- `pub fn <fn_name>_bif<P: SchedulingPolicy>`.
  Extracts arguments from `&[Term]`, applies reduction cost scaled by
  `P::COST_MULTIPLIER_NUMERATOR / COST_MULTIPLIER_DENOMINATOR`, calls the
  inner function, isolates Rust panics (converting them to `error:rust_panic`
  exceptions), and returns `Term::NON_VALUE` with the exception recorded on
  the process if the inner function raises or panics. The shim return type is
  `Result<BifReturn, Exception>` (post-#84); the inner `#[bif]` body still
  returns `Result<Term, Exception>` unchanged, and the shim wraps a successful
  `Ok(t)` as `Ok(BifReturn::Term(t))`. See `dreamvm-error` for the `BifReturn`
  enum.

- **Generated metadata constants** -- `<FN_NAME>_MODULE: &str`,
  `<FN_NAME>_NAME: &str`, `<FN_NAME>_ARITY: u32`. Useful for introspection
  and for B3's inventory registration extension.

- **Cost expression DSL** (v0.2 Phase 1 scope):
  - Literal integer: `cost = 1`.
  - `len(argN)` call returning the list/binary length of the Nth arg
    (1-indexed); falls back to 1 for non-list/non-binary terms.
  - Binary arithmetic: `+`, `-`, `*`, `/` combining the above.
  - Parentheses for grouping.
  - Division by zero guard: `div` in the DSL returns 0 on zero divisor ("free BIF", aligns with the wrapper's outer `checked_div -> unwrap_or(0)` policy scaling).
  - All operations saturate at `u32::MAX` to avoid wrapping.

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

- **`inventory::submit!` registration** (B3). The generated wrapper emits
  metadata constants but NOT an `inventory::submit!` call. Reasons: (1) the
  `BifRegistration` type lives in `dreamvm-bif-erlang`, which is rewritten at
  B3; (2) proc-macro crates cannot export runtime types, so `BifRegistration`
  cannot live here; (3) the B3 rewrite is where the registration type and
  `inventory::collect!` call will be introduced. B3 extends the macro to emit
  the `inventory::submit!` block once `BifRegistration` exists.

- **`#[bif(trapping)]` and `TrappingBif<T>`** (v0.3). Trapping BIFs yield
  mid-call and need dispatcher trap-and-resume support. Per
  `scheduler-policy/discussion.md`, that infrastructure lands with multi-pool
  work at v0.3+. Attempting to use `trapping = true` at v0.2 is a compile
  error (unknown key).

- **Type-specialized signatures** (v0.4). `fn bif_add_typed(a: i64, b: i64) -> ...`
  generates both a Term entry and a native-typed entry for JIT use. Deferred
  with the Cranelift JIT at v0.4.

- **`spec` annotation** (v0.5+). Erlang-spec string attached to the BIF for
  module-load-time type checking and JIT call-site verification. Deferred with
  `dreamvm-types` at v0.5+.

- **`size(argN)` and `depth(argN)` cost functions** (v0.3+). In-domain DSL
  extensions; deferred because no v0.2 BIF requires them, and adding without a
  consumer is premature abstraction.

- **Full wrapper compile-pass tests** (B3). The generated wrapper calls
  `process.set_exception(exc)` and `process.charge_reductions(cost)`. At A3,
  `dreamvm-interp`'s `ProcessImpl` does not yet have those methods (they land
  with B3's process-model integration). The compile-fail tests and DSL unit
  tests are A3-gated; the full wrapper integration tests are B3-gated.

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
  the inner function, cost function, wrapper, and metadata constants.
- Arity mismatch detected at compile time.
- Unknown keys detected at compile time.
- Cost DSL Phase 1 parsed at macro time: literal integers and `len(argN)`
  combined with `+`, `-`, `*`, `/`, and parentheses.
- `arg0` rejected with a clear compile error.
- Wrapper generates `process.set_exception(exc)` for `Err(exc)` returns and
  for panics; `process.charge_reductions(cost)` for reduction accounting.
  (Compiles in the consumer crate's context once B3 adds those methods.)
- 17 DSL unit tests + 8 compile-fail trybuild tests green.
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

- **Compile-fail trybuild tests** (8 in `tests/compile_fail/`): verify that
  invalid `#[bif]` invocations produce the expected compile errors. Error
  messages are captured in committed `.stderr` sidecar files and diffed on each
  run. Cover: missing `module`, `name`, `arity`, `cost`; arity mismatch;
  unknown key; `arg0` in cost DSL; out-of-range `argN` in cost DSL.

- **Full wrapper integration tests** (deferred to B3): verify that the
  generated wrapper compiles and behaves correctly with live `dreamvm-interp`
  types (`process.set_exception`, `process.charge_reductions`). The B3 rewrite
  of `dreamvm-bif-erlang` is the real integration test.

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

**Dev dependencies:**

- `trybuild = "1"` -- compile-fail + compile-pass test harness.
- `dreamvm-bif-traits`, `dreamvm-term`, `dreamvm-error`, `erly-symbols` --
  added at E1 to support the `wants_process` compile-pass test which
  exercises the generated wrapper end-to-end with stub trait impls.

No runtime deps. The generated code references `::dreamvm_interp`,
`::dreamvm_term`, `::dreamvm_error`, `::erly_symbols` by absolute path; those
are deps of the *consumer crate*, not this crate.

## Open questions

- **`set_exception` and `charge_reductions` method signatures** (B3
  integration point). The generated wrapper calls these methods on
  `::dreamvm_interp::ProcessImpl<P>`. B3 must add them with the signatures
  the generated code expects:
  - `fn set_exception(&mut self, exc: dreamvm_error::Exception)`
  - `fn charge_reductions(&mut self, cost: u32)` -- or equivalent direct
    `fcalls` manipulation.
  At A3, the compile-pass trybuild tests are deferred for this reason.

- **Inventory registration type path** (B3 integration point). At B3, the
  macro should be extended to emit `inventory::submit!` with a
  `BifRegistration` type. The type needs to live in a non-proc-macro crate
  (proc-macro crates cannot export runtime types). Current plan: type lives
  in `dreamvm-bif-erlang`, referenced as `::dreamvm_bif_erlang::BifRegistration`.
  B3 confirms or adjusts this path.

- **`Term::NON_VALUE` constant path** -- *resolved at B3a*. The
  constant lives at `::dreamvm_term::Term::NON_VALUE`, backed by the
  `Repr::NonValue` variant added to `dreamvm-term` at B3a. The
  sentinel value is DREAM's equivalent of BEAM's `THE_NON_VALUE`
  (`0xFFFFFFFFFFFFFFC0` on 64-bit BEAM); DREAM uses an enum variant
  rather than a raw bit pattern because `Term` is not pointer-sized.

- **`Atom::from_static` stability** -- *resolved at B3a*. Replaced by
  a per-wrapper `OnceLock<Atom>` initialized via
  `Atom::from_utf8(b"rust_panic")` on first use. `Atom::from_static`
  does not exist in `erly_symbols`; the OnceLock pattern avoids the
  dependency on a non-existent API. Note: N BIFs allocate N copies of
  the `rust_panic` atom (one per OnceLock); see the new note below.

- **Per-wrapper OnceLock rust_panic atom copies** (v0.5 candidate).
  Each `#[bif]`-annotated function gets its own `OnceLock<Atom>` for
  the `rust_panic` reason atom, meaning N BIFs allocate N copies of
  the string. At v0.2 BIF counts are small (tens, not hundreds), so
  the overhead is negligible. If BIF count meaningfully exceeds the
  hundreds, v0.5 trust-model review may want to hoist this to a single
  `pub static RUST_PANIC_ATOM: OnceLock<Atom>` in a shared location
  (e.g., `dreamvm-bif-erlang` or `dreamvm-error`) and reference it by
  path from the generated wrapper.

- **`Term::as_list_len()` method** (B3 integration point). The macro's
  `len(argN)` cost DSL expansion calls `as_list_len()` on `&Term` and falls
  back to 1 on `None`. Confirm at B3 that `dreamvm_term::Term::as_list_len`
  exists with signature `fn(&self) -> Option<usize>` and returns the proper
  length for `Repr::Cons` chains and `Repr::Binary`, consistent with the cost
  model in `bif-integration/discussion.md`.

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **Generated `bif_X_inner` / shim functions are NOT
  `#[doc(hidden)]`** (post-mortem N). They appear in `cargo doc`
  as public API. Reader noise; nobody outside the macro should
  reference them. Fix: extend `build_wrapper_fn` +
  `build_process_wrapper_fn` to emit `#[doc(hidden)]` on the
  inner / shim items. Trivial; do as v0.4 W0-style cleanup.

- **Panic payload dropped** (v0.3 enrichment). The wrapper's `catch_unwind`
  recovery branch produces `error:rust_panic` and silently drops the panic
  payload. At v0.3, when the process has a heap allocator, the wrapper should
  capture the panic message in the exception reason (a `{rust_panic, Msg}`
  tuple) to aid debugging.

- **`debug_assert_eq!` arity check** (v0.5+ hardening). The generated wrapper
  uses `debug_assert_eq!` to verify `args.len() == arity`. In the v0.2
  single-tenant trust model this is sufficient (the interpreter is trusted
  to pass the right arity). At v0.5+ with multi-tenant hardening, this should
  be upgraded to a hard `assert_eq!` or a proper checked rejection path so
  that malicious or buggy bytecode cannot underindex `args` and panic.

- **`is_result_return` is a name-only heuristic**. The macro recognises
  `Result<Term, _>` returns by matching the outermost path segment `Result`.
  Type aliases (`type MyResult<T> = Result<T, Exception>`) and qualified paths
  (`std::result::Result`) are treated as bare `Term` returns, not
  `Result`-returns. BIF authors must use the unqualified `Result` ident for
  the heuristic to fire correctly.

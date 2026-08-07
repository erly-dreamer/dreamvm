# Choose Rustler or DREAM-native Rust

If the Rust code only needs to run on DREAM, start with DREAM-native. Choose
Rustler only when the same Rust source must also run on standard Erlang/OTP.
The compatibility shim preserves that source portability, but exposes a
narrower set of DREAM runtime features.

This page assumes you have already decided to write Rust that BEAM code calls.
If you are still forming that picture, read
[Call Rust from BEAM code](calling-rust-from-beam.md) first.

Read next: [Why DREAM-native](#why-dream-native) explains what DREAM's direct
Rust APIs make possible, while
[Understand the guarantees and security boundary](#understand-the-guarantees-and-security-boundary)
explains which mistakes those APIs can prevent and which failures remain
outside their control. Neither path makes in-process Rust a sandbox; use a
separate OS process when native code must not be able to take down the VM.

Erlang, Elixir, or Gleam callers see ordinary module functions either way. The
important difference is on the Rust side: DREAM-native types can distinguish
temporary borrows from owned data, carry the identity of the VM they operate
on, account for scheduler work, cooperate with cancellation, and grow into
supervised processes. The shim preserves the supported Rustler 0.37.4
programming model so one crate can run on both runtimes.

Rustler calls Rust functions exposed to Erlang a NIF, or native implemented
function. DREAM calls a function implemented directly by its runtime a BIF, or
built-in function. You call both like any other module function.

## Decide in one minute

| Your situation | Start with | Why |
| --- | --- | --- |
| New DREAM-specific function or shared Rust state | DREAM-native `#[bif]` | It is the direct SDK path, with compiler-checked ownership and DREAM's scheduling and process APIs. |
| Existing Rustler 0.37.4 crate must keep running on standard Erlang/OTP | Rustler compatibility shim | Supported source can stay unchanged. Run the same calls on Erlang/OTP and DREAM and compare their observable results. |
| One Rust source tree must target Erlang/OTP and DREAM | Rustler compatibility shim | Source portability is the shim's specific advantage. Exercise the same public calls on both runtimes. |
| Existing Rustler code no longer needs standard Erlang/OTP source portability | DREAM-native port | Keep the public API, then adopt DREAM's stronger native ownership and runtime contracts. |
| Existing Rustler code needs an unsupported shim API | DREAM-native port | Preserve the public module and term shapes, then express the work with DREAM's owned values and checked VM operations. |
| Work owns state, waits repeatedly, receives messages, or needs supervision | DREAM-native process or typed service | A native function runs as part of its caller. A process adds its own mailbox, lifetime, backpressure, and supervision. |
| Raw C NIF or dynamic `.so` loading is required | Redesign or use a separate OS process | DREAM does not implement the general C NIF ABI or dynamically load NIF libraries. |

Before choosing portability, check the current
[supported Rustler boundary](../reference/rust-sdk/native-functions.md#know-the-current-rustler-limits).
The compatibility target is Rustler 0.37.4, not every Rustler release or API.

## See the same function both ways

Both examples below implement the checked `checksum/1` function from the
[ported-NIF example](../../examples/ported-nif/). BEAM code observes the same
function name, argument, and result.

### DREAM-native

```rust
use dreamvm_native::bif::{bif, bif_module};

bif_module!("Elixir.PortedNif.Native");

#[bif]
fn checksum(binary: &[u8]) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}
```

The borrowed byte slice is valid only for this synchronous call. `cost` is
optional: omitting it defaults to one reduction, so you do not need to invent a
formula to get started.

When input size is a useful measure of the work, the same function's macro line
can opt into proportional accounting:

```rust
#[bif(cost = "len(arg1) / 16 + 1")]
```

That expression charges in proportion to the input length; it remains
accounting, not preemption of the Rust body. A justified fixed charge can use a
constant such as `#[bif(cost = 4)]` instead.

### Rustler source

```rust
use rustler::Binary;

#[rustler::nif]
fn checksum(binary: Binary<'_>) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}

rustler::init!("Elixir.PortedNif.Native");
```

Standard Erlang/OTP builds this crate with Rustler. A DREAM assembly manifest
links the same crate with `rustler_shim = true`; DREAM patches its `rustler`
dependency to the compatibility shim instead of loading the resulting `.so`.

Both are called the same way:

```elixir
1410 = PortedNif.Native.checksum(<<0, 1, 2, 255>>)
```

One binary edge is worth learning early. Rustler's `TermType::Binary` is a
broad NIF classification that includes a bitstring with a partial final byte,
but `term.is_binary()` and the typed `Binary<'_>` decoder accept only
whole-byte binaries. Passing `<<1::1>>` to the Rustler `checksum/1` above
therefore raises `badarg` before its Rust body runs. DREAM-native `&[u8]` has
the same whole-byte input contract. Use a raw term plus bitstring-aware APIs
when the partial value itself is intentional.

For an owned result, use Rustler's portable allocation-and-write shape:

```rust
fn owned_copy(bytes: &[u8]) -> rustler::OwnedBinary {
    let mut output = rustler::OwnedBinary::new(bytes.len())
        .expect("failed to allocate the NIF binary");
    output.as_mut_slice().copy_from_slice(bytes);
    output
}
```

Define fixed atoms with `rustler::atoms!`. For names chosen during a call, use
`Atom::from_str(env, name)` or the byte-oriented variants; inspect an atom term
with `Term::atom_to_string()`. These spellings work with both stock Rustler and
the DREAM shim.

Run `just ported-nif` from the DREAM repository root to build the stock Rustler
library, the unchanged shimmed source, and the hand-written DREAM-native port
against one result corpus.

## Why DREAM-native

DREAM-native lets Rust code state which runtime powers it needs instead of
receiving one general compatibility context.

- **Temporary access and ownership are visible in the signature.** A Rust
  borrow is temporary access checked by the compiler. Borrowed `&str`, `&[u8]`,
  and `TermRef<'_>` are confined to one synchronous call. `String`, `Bytes`,
  and `OwnedTerm` make an ownership crossing explicit. Dirty functions accept
  only owned arguments. The codec derives preserve Rust types and report
  conversion failures with a path into the input.
- **Operations carry their VM or process identity.** DREAM calls such a checked
  authority a capability. A native function asks for `&mut dyn EnvOps` only
  when it needs short operations such as sending a message or starting a timer.
  `Node`, `ProcessHandle`, `ResourceOwner`, reply capabilities, and native
  process contexts retain the VM or process identity needed for their
  operations. A raw `Pid` is only a BEAM process identity; routing it from host
  Rust requires attaching a `Node` scope.
- **Scheduler work is explicit and inspectable.** BEAM schedulers measure work
  in reductions, a cooperative budget that gives other runnable processes a
  turn. `#[bif]` accepts constant and input-length cost expressions, and
  `EnvOps::charge` records additional body work. `dreamvm inspect native-costs`
  reports the declarations linked into the executable. Accounting still does
  not preempt Rust code, so normal bodies must remain bounded.
- **Longer one-call work owns its inputs and can cooperate with cancellation.**
  BEAM calls work moved off a normal scheduler thread *dirty* work. A native
  dirty body receives a `CancelToken`; killing the waiting process flips the
  token. The body must check it at bounded intervals because DREAM cannot
  forcibly stop arbitrary Rust code. The bounded handoff raises `system_limit`
  when saturated instead of creating unbounded worker threads.
- **Work can grow into a real BEAM process.** A BEAM process is a lightweight
  isolated task with its own mailbox. DREAM's async, thread, and fiber process
  homes supply a pid, mailbox, lifecycle, and explicit VM-scoped context. Typed
  services add request/reply contracts and backpressure; supervision supplies a
  restart boundary. These are different runtime shapes, not features a normal
  native call gains by waiting longer.
- **The dependency surface matches the runtime.** `dreamvm-native` is the
  supported application facade. New DREAM-only code does not need a Rustler API
  compatibility layer, its temporary call storage, or upstream compatibility
  types between the application and DREAM's runtime contracts.

These properties make invalid ownership and VM-origin combinations harder to
express. They do not make native Rust safe against arbitrary unsafe code or
turn a VM into a security sandbox.

## What Rustler uniquely preserves

Choose the Rustler shim when the same Rust source must still compile with stock
Rustler. That gives an existing crate two valuable things: source reuse and a
standard Erlang/OTP result to compare with DREAM. A differential test runs the
same public call on both runtimes and compares its observable result. Include
arguments, return values, term shapes, errors, and load behavior that the
application relies on.

The price is a deliberately narrower DREAM contract. The shim implements the
documented high-level Rustler 0.37.4 subset; it does not promise every upstream
symbol or make a Rustler NIF into a DREAM-native process. If standard
Erlang/OTP source portability is no longer required, keeping the compatibility
layer usually gives away native ownership and lifecycle choices without buying
anything in return.

## Understand the guarantees and security boundary

### What DREAM-native APIs can encode

The native SDK uses Rust types and runtime checks together:

- the borrow checker and `#[bif]` signature checks keep call-scoped values out
  of dirty and owned boundaries;
- VM-scoped handles reject use with an unrelated `Node` or VM, while raw
  identity values such as `Pid` require an explicit routing scope;
- `EnvOps` exposes a bounded set of non-suspending call effects rather than a
  raw VM or NIF handle;
- declared and body-charged reductions are attributed to the calling process
  and can be audited after assembly;
- dirty handoff is bounded, and native bodies receive a cooperative
  cancellation signal; and
- native processes and services represent mailboxes, waiting, backpressure,
  shutdown, and supervision as lifecycle APIs instead of call conventions.

An ordinary DREAM `Resource<T>` is shared Rust state, not a VM ownership
capability. Rust may create it outside a VM and may share the same handle with
more than one in-process VM. Its opaque BEAM resource term is local and cannot
be serialized through ETF or Erlang distribution. Bind cleanup to a
VM-and-process-scoped `ResourceOwner` when owner-down behavior is required.

### What unchanged Rustler code does not gain

The shim adapts supported Rustler calls onto DREAM's linked dispatch substrate,
but it cannot infer stronger contracts that the source never expressed:

- every shimmed function declares a fixed baseline cost of one reduction,
  matching stock Rustler behavior; DREAM does not guess a native cost from the
  body;
- normal `consume_timeslice(env, percent)` adds a live charge and returns
  whether the caller's budget is exhausted, but the Rustler body must act on
  that advisory result; dirty calls observe the stock-compatible no-op;
- an unchanged dirty Rustler body runs to completion and receives no native
  `CancelToken`;
- `Env<'call>`, terms, binaries, iterators, and borrows remain call-scoped
  compatibility values, not general handles for later work; and
- a NIF remains work owned by its caller. It does not gain a mailbox,
  backpressure policy, independent lifecycle, or supervision boundary.

The absence of `OwnedEnv`, arbitrary-thread send, worker-spawner patterns, raw
C handles, the general C NIF ABI, and arbitrary dynamic `.so` loading reduces
the compatibility and misuse surface. It does **not** sandbox the Rustler crate
or its dependencies.

### What neither path contains

Both doors run trusted Rust and its Cargo dependency graph inside the VM's OS
process. Supported unwind boundaries turn ordinary Rust panics into
BEAM-visible failure. They cannot contain `abort`, undefined behavior, an
unsafe or FFI fault, memory corruption, or a dependency that terminates the
process.

VM-scoped handles prevent accidental cross-VM operations; they are not tenant
or crash isolation. Put native code in a separately managed OS process when a
fault must not take down the VM or when hostile tenants require an isolation
boundary.

## Compare the remaining contracts

On DREAM, supported `#[rustler::nif]` functions are adapted onto the same
linked `#[bif]` registration and dispatch substrate used by DREAM-native
functions. The interfaces below support the portability decision; they do not
change it.

| Concern | Rustler compatibility | DREAM-native |
| --- | --- | --- |
| Declaration and assembly | Keep `#[rustler::nif]` and `rustler::init!`; add `rustler_shim = true` to the DREAM assembly entry. The wrapper's direct `load_nif/2` call activates code already linked into the executable. | Use `#[bif]` and optionally `bif_module!`; link an ordinary native assembly entry. No NIF-loading wrapper is needed for a new module. |
| Values | Uses supported Rustler `Encoder`, `Decoder`, derives, normal-call Serde, and call-scoped term and binary views. | Uses `Encode`, `Decode`, and `DecodeRef`, derived application types, path-aware errors, borrowed synchronous views, and explicit owned forms. Raw `Term` is an escape hatch. |
| Resources | Normal and dirty calls support registered `ResourceArc<T>`, stable identity, safe resource-owned binaries, scheduler-owned custom destructors, independent process monitors, `down` callbacks, and ordinary Rust `Drop`. Values are bound to their VM and module generation. Resource callbacks receive a narrow no-process environment. | `#[resource]` and `Resource<T>` expose a host allocation through a local opaque BEAM term. The Rust handle itself is not VM-bound; owner-down tracking uses `ResourceOwner`, and the native lifecycle makes explicit close and owner cleanup available without a Rustler callback facade. |
| Call effects | `Env<'call>` exposes the explicitly documented compatibility subset for normal calls and load callbacks. It is not a general environment or raw NIF handle. | A BIF opts into `&mut dyn EnvOps` for short, non-suspending effects; application code does not construct the concrete VM context. |
| Normal scheduling | Runs on the caller's scheduler thread and must remain short, bounded, and non-blocking. `consume_timeslice` is cooperative body accounting, not preemption. | The same caller-owned rule applies. Cost expressions and `EnvOps::charge` make accounting explicit, but are not preemption. |
| Dirty scheduling | `DirtyCpu` and `DirtyIo` keep Rustler's unchanged run-to-completion contract. Call-scoped terms, atoms, semantic errors, serde, fresh references, portable ETF, and registered resources use narrow VM- or generation-scoped worker capabilities; unsupported process and resource effects remain gated. | `schedule = "dirty_cpu"` or `"dirty_io"` moves owned arguments to bounded blocking work and supplies `CancelToken`. Saturation raises `system_limit`. |
| Errors | Supported codecs, `NifResult`, `Error`, `Return`, and panic conversion preserve the Rustler call contract. Keep stock tests for representation-sensitive behavior. | Decode failure raises `badarg`; `Result<T, Exception>` raises an intentional BEAM exception; an unwinding boundary panic raises `rust_panic`. |
| Code lifecycle | The wrapper follows per-VM, per-module-version `load_nif/2` rules for reload, unsupported upgrade, old code, rollback, and purge. A linked registration is not callable until the exact crate owner and module generation commit; a vetoed, replacement, or foreign-VM generation cannot borrow that authority. Linked Rust changes only with a new executable. | BEAM modules can reload, but compiled-in Rust does not participate in BEAM hot code loading. Rust changes require a new executable. |
| Multiple VMs | Registration and module-generation state are independent per VM. Retained `LocalPid` and `ResourceArc` values reject another VM. | `Vm`, `Node`, `ProcessHandle`, and `ResourceOwner` carry scope. A raw `Pid` and ordinary `Resource<T>` do not. In-process VMs still share linked code and a crash boundary. |
| Performance | The adapter reaches shared native dispatch but retains its call arena and compatibility conversions where required. Source portability can be worth that cost. | Direct borrowed and typed codecs can avoid work when their ownership contract fits. Dirty and process handoffs have their own costs. Measure the shipped payload and concurrency. |

### Understand what the adapter costs

Rustler compatibility costs are confined to Rustler-authored calls. Pure BEAM
code does not create a Rustler environment or call arena, and a DREAM-native
function does not route through Rustler's codecs or module-generation guard.

An empty normal Rustler call still does more boundary work than an empty
DREAM-native call: it creates a call-scoped environment, roots its arguments,
runs Rustler's decode/body/return conversions, promotes the selected result,
and establishes the exact loaded module generation needed by custom codecs and
resources. Rooting is not automatically a deep copy. A decoded binary borrows
its rooted backing, compound terms share immutable children, and returning an
existing term moves the selected arena root rather than round-tripping it
through ETF.

A dirty Rustler call additionally detaches arguments on the scheduler,
rehydrates them in a worker arena, and detaches the completion for the trip
back. That ownership handoff keeps long work off the normal scheduler, but it
can matter for large compound values. Once admitted, unchanged Rustler work
runs to completion even if its caller exits. DREAM-native dirty work can
cooperate with cancellation instead.

Resource access validates the VM and exact module generation, then uses a typed
shared lease; it does not perform a global registry lookup on every field
access. Module load and reload use short locked state transitions while
registration and the user callback run outside the code-server lock. Those are
cold lifecycle costs, although the callback itself runs on its caller's
scheduler and must remain bounded.

No fixed Rustler-versus-native multiplier is meaningful for every function. For
a small scalar body, boundary work may dominate. For a large codec or
algorithm, conversion, allocation, and body work can matter more. For dirty
calls, concurrency and ownership handoff matter too. Compare the same compiled
BEAM caller and payload corpus in the two assembled executables, keep
module-load timing separate from steady-state calls, and include a pure-BEAM
control loop. Maintainers can follow the repository's
[Rustler performance-isolation audit](../perf/experiments/rustler-performance-isolation.md)
for the component benchmarks and quiet-host method.

Dirty functions also keep their scheduling behavior when BEAM code passes them
as callbacks to `lists`, `maps`, or ETS higher-order functions. DREAM
recognizes the dirty registration before invoking the callback, runs it through
the ordinary scheduler handoff exactly once, and resumes the surrounding
higher-order operation after completion. A Normal Rustler callback still runs
on the caller's scheduler, but its process-aware registration enters through
the loaded BEAM wrapper and the bytecode callback path. Resolved static
DREAM-native callbacks also use a staged scheduler turn, even when they return
synchronously; the uniform rule safely carries trapping, yielding, mailbox, and
nested higher-order outcomes without a separate eligibility list.

For detailed contracts, continue to:

- [Writing native functions](../reference/rust-sdk/native-functions.md) for both
  authoring surfaces and the complete current Rustler boundary;
- [Rustler resources](../reference/rust-sdk/rustler-resources.md) and
  [Rustler Serde](../reference/rust-sdk/rustler-serde.md) for those adapter
  surfaces;
- [Terms and the DREAM codec](../reference/rust-sdk/terms-and-codec.md),
  [environment and suspension](../reference/rust-sdk/env-and-suspend.md), and
  [process homes](../reference/rust-sdk/process-homes.md) for DREAM-native code; and
- [known limitations](../reference/known-limitations.md#native-extension-compatibility)
  for the current deployment boundary.

## Know what is shared and what is adapter-only

On DREAM, both doors share these runtime foundations:

- linked module, function, and arity registration;
- execution as the calling BEAM process for a normal native call;
- typed decode and encode around the Rust body;
- scheduler dispatch, panic containment, and BEAM-visible failure delivery;
- static inclusion in the assembled executable; and
- the same term, process, code-server, and resource foundations.

Rustler names such as `Env<'call>`, `Term<'call>`, `ResourceArc<T>`,
`NifResult`, `rustler::init!`, `consume_timeslice`, and
`thread::is_scheduler_thread` are compatibility adapters. Use them when Rustler
source portability is the goal. They do not unlock the rest of DREAM's SDK, and
their presence does not imply C NIF ABI support.

DREAM-native names such as `EnvOps`, `CancelToken`, `OwnedTerm`, `Resource<T>`,
`Vm`, `Node`, and the native process homes expose DREAM's own ownership and
capability model. Use these for new DREAM-specific code. Do not wrap them in
Rustler-shaped types merely to make a new project look portable.

`register_nif_interception!` is a narrow migration adapter. Use it only when a
hand-written DREAM port deliberately keeps an existing wrapper whose `on_load`
function still calls `load_nif/2`. It acknowledges that wrapper call and its
exact linked function set; it is not a general NIF loader and is unnecessary
for a new direct DREAM-native module.

## Avoid the common wrong turns

- Do not start new DREAM-only code on the compatibility shim solely because
  `#[rustler::nif]` is familiar. The shim is for a concrete standard Erlang/OTP
  source portability requirement.
- Do not port an existing Rustler crate before checking the supported subset.
  Comparing its observable results with standard Erlang/OTP is valuable.
- Do not block in a normal BIF or NIF. Reduction accounting is not preemption,
  and an `Env` does not make waiting safe.
- Do not use a dirty call as a long-lived service. Dirty work is one bounded
  call; state, repeated waits, backpressure, and supervision belong in a
  process.
- Do not move borrowed binaries, strings, terms, iterators, or resource borrows
  across a call, trap, or thread boundary. Decode or detach an owned value.
- Do not treat a resource as a serializable Rust object. A native Rust
  `Resource<T>` handle may be shared in-process, but its opaque BEAM term
  cannot cross ETF or distribution. Rustler `ResourceArc<T>` additionally
  retains its VM and module-generation provenance.
- Do not assume a successful `load_nif/2` call means DREAM loaded a shared
  library. The shim activated code already linked into this executable.
- Do not build a shim design around `OwnedEnv`, arbitrary-thread send, raw C
  handles, `rustler::sys`, or `Term::get_erl_type`. Those are outside the
  supported boundary; use owned native processes or safe term inspection.
- Do not expect BEAM hot-code loading to replace compiled Rust. Rebuild and
  replace the executable.
- Do not choose between the doors from an unrepresentative microbenchmark.
  Measure argument conversion, useful work, scheduling, and result delivery
  together.

Application code should depend on `dreamvm-native`, not its internal component
crates. Never import `dreamvm_native::__private`; it exists so re-exported
macros can generate code using one facade dependency. Do not construct a
concrete call environment, invoke generated dispatch shims, manipulate raw
tagged words, or use internal mailbox-await and trap plumbing. The public
facade, `EnvOps`, dirty scheduling, and process homes are the supported
choices.

## Migrate from Rustler to DREAM-native

1. Freeze the BEAM-facing module, function names, arities, term shapes, and
   failure behavior in a shared corpus. Keep the stock Rustler result as the
   reference result while porting.
2. Replace `#[rustler::nif]` with `#[bif]`, and name the module once with
   `bif_module!`. Preserve the Rust body when its inputs and outputs map
   directly, as the `checksum` example does.
3. Translate `Encoder` and `Decoder` implementations or derives to DREAM's
   `Encode`, `Decode`, and `DecodeRef`. Make binary-versus-byte-list choices
   explicit with `Bytes` or `ByteList`.
4. Replace call-scoped terms with typed values. Use `Term` only where the
   protocol is intentionally open, `TermRef<'_>` for a synchronous borrow, and
   `OwnedTerm` when the value crosses an ownership boundary.
5. Replace `ResourceArc<T>` with `#[resource]` and `Resource<T>`. Preserve the
   BEAM-visible opaque identity and final-owner behavior in tests rather than
   matching a Rust pointer or debug representation. Add `ResourceOwner` when
   cleanup must remain bound to one VM process.
6. Translate supported `Env` operations to the matching `EnvOps` capability.
   Redesign `OwnedEnv`, arbitrary-thread send, callbacks, or repeated waits as
   a native process or typed service.
7. Give dirty functions owned inputs and a trailing `CancelToken`, then check
   cancellation at useful work boundaries. Translate `consume_timeslice`
   deliberately; it is not equivalent to a guessed `#[bif(cost = ...)]`.
8. Link the native crate without `rustler_shim = true`. Remove the NIF-loading
   wrapper when the BEAM API no longer needs it, or use the documented
   interception adapter when keeping that wrapper is an intentional migration
   constraint.
9. Run the same corpus through the port. Add scheduler, cancellation, panic,
   multi-VM, and resource-lifecycle cases for the native capabilities the port
   now uses.

The [ported-NIF example](../../examples/ported-nif/) demonstrates this process
without pretending every source line has a one-to-one translation.

## Migrate from DREAM-native to Rustler

Move in this direction only when standard Erlang/OTP source portability is a
real requirement.

1. Freeze the public BEAM API and build a stock/DREAM result corpus before
   changing the Rust boundary.
2. Keep pure Rust computation in ordinary functions. Adapt only the boundary
   parameters and return types to Rustler `Encoder` and `Decoder` values.
3. Replace `#[bif]` with `#[rustler::nif]` and add the ordinary Rustler `init!`
   declaration and BEAM wrapper. Set `rustler_shim = true` only in the DREAM
   assembly manifest.
4. Replace DREAM codecs and resources with Rustler types that are in the
   current supported subset. Check the resource and Serde guides before
   assuming a derive or callback is available on both runtimes.
5. Remove `EnvOps`, native-process, `Node`, application-environment, and other
   DREAM-only capabilities from the portable boundary. A native process does
   not become a NIF by changing an attribute; redesign its state and lifecycle
   explicitly.
6. Decide how work cooperates with each scheduler. Rustler `consume_timeslice`
   is an explicit body request, not a translation of DREAM's cost expression.
   An unchanged dirty Rustler body cannot keep DREAM-native cancellation
   semantics.
7. Build and run the real Rustler library on the pinned stock runtime, then run
   the same source through DREAM's shim. Keep both legs in continuous testing.

If preserving behavior would require the general C NIF ABI, handleless
environments, arbitrary-thread send, or retrofitted cancellation, the source
cannot be portable through the shim. Keep the DREAM-native implementation or
move the component behind a separately managed OS-process boundary.

## Measure and ship the choice

Both doors run trusted Rust in the VM's OS process. Use `panic = "unwind"`,
keep unsafe and FFI risk within the trust model you are willing to accept, and
use a separate process when crash or tenant isolation is required.

Measure the boundary you will ship. Include decode, useful work, encode,
scheduler or pool handoff, concurrency, and cancellation latency. The
[performance guide](../reference/rust-sdk/performance.md) provides checked
benchmarks and an application-measurement procedure without claiming a
universal winner.

For deployment, add the selected crate to `[native].crates` in
`dream.build.toml`. A Rustler entry adds `rustler_shim = true`; a DREAM-native
entry does not. After assembly, run `my-app inspect rustler-compatibility` to
see the manifest choice, NIFs, resources, caveats, and permanent boundaries in
that exact executable; the
[report reference](../reference/rustler-compatibility-report.md) explains the
output. The
[assembly guide](../reference/rust-sdk/assembly.md#link-native-rust-crates)
documents locked registry, Git, and path sources. The
[native extension](../../examples/native-extension/) is the smallest complete
DREAM-native deployment, while the [ported NIF](../../examples/ported-nif/)
checks the dual-runtime workflow.

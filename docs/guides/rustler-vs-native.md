# Choose Rustler or DREAM-native Rust

Use DREAM-native APIs for new Rust code that is meant specifically for DREAM.
Keep Rustler when you already have a Rustler crate, or when one Rust source tree
must run on both stock BEAM and DREAM. Both paths expose ordinary BEAM
`module:function/arity` calls; the choice is about Rust portability and which
runtime capabilities the Rust code may use.

## Decide in one minute

| Your situation | Start with | Why |
| --- | --- | --- |
| New DREAM-specific function or resource | DREAM-native `#[bif]` | It uses DREAM's typed codec, explicit capabilities, reduction costs, cooperative dirty-work cancellation, and native process model. |
| Existing high-level Rustler 0.37.4 crate | Rustler compatibility shim | Supported source can stay unchanged and keep a stock-BEAM oracle. |
| One Rust source tree must target stock BEAM and DREAM | Rustler compatibility shim | Rustler is the portable authoring API; test the same calls on both runtimes. |
| Existing Rustler code needs an unsupported shim API | DREAM-native port | Preserve the BEAM-facing module and term shapes, then express the work with DREAM's owned values and capabilities. |
| Work owns state, waits repeatedly, receives messages, or needs supervision | DREAM-native process or typed service | A native function belongs to its BEAM caller. A process supplies the missing mailbox, lifecycle, backpressure, and supervision boundary. |
| Raw C NIF or dynamic `.so` loading is required | Redesign or use a separate OS process | DREAM does not implement the general C NIF ABI or dynamically load NIF libraries. |

Before choosing the shim, check the current
[supported Rustler boundary](../rust-interop/19-native-functions.md#know-the-current-rustler-limits).
The compatibility target is Rustler 0.37.4, not every Rustler release or API.

## See the same function both ways

Both examples below implement the checked `checksum/1` function from the
[ported-NIF example](../../examples/ported-nif/). BEAM code observes the same
function name, argument, and result.

### DREAM-native

```rust
use dreamvm_native::bif::{bif, bif_module};

bif_module!("Elixir.PortedNif.Native");

#[bif(cost = "len(arg1) / 16 + 1")]
fn checksum(binary: &[u8]) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}
```

The borrowed byte slice is valid only for this synchronous call. The `cost`
expression charges work in proportion to the input length; it does not
preempt the Rust body.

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

Stock BEAM builds this crate with Rustler. A DREAM assembly manifest links the
same crate with `rustler_shim = true`; DREAM patches its `rustler` dependency to
the compatibility shim instead of loading the resulting `.so`.

Both are called the same way:

```elixir
1410 = PortedNif.Native.checksum(<<0, 1, 2, 255>>)
```

Run `just ported-nif` from the DREAM repository root to build the stock Rustler
library, the unchanged shimmed source, and the hand-written DREAM-native port
against one result corpus.

## Compare the contracts

A NIF is Rustler's native function. A BIF is a function implemented by the
runtime. On DREAM, supported `#[rustler::nif]` functions are adapted onto the
same linked `#[bif]` registration and dispatch substrate used by DREAM-native
functions. That common substrate does not make their Rust APIs interchangeable.

| Concern | Rustler compatibility | DREAM-native |
| --- | --- | --- |
| Rust-source portability | The supported high-level Rustler 0.37.4 subset can compile against stock Rustler and DREAM's shim. Keep both runtime tests. | Targets DREAM. Prefer it when stock BEAM source portability is not a requirement. |
| Function declaration | Keep `#[rustler::nif]` and `rustler::init!`. DREAM activates the linked registration when the wrapper calls `load_nif/2`. | Use `#[bif]` and optionally `bif_module!`. Link the crate as an ordinary native assembly entry. |
| Codecs | Uses Rustler `Encoder` and `Decoder`, built-in codecs, supported derives, and normal-call Serde support. | Uses DREAM `Encode`, `Decode`, and `DecodeRef`, including derived application types and path-aware conversion errors. |
| Terms and borrows | `Term<'call>`, `Binary<'call>`, `NewBinary`, map iterators, and resource borrows are call-scoped. Direct terms cannot cross calls or threads. | Typed values are preferred. Borrowed `&str`, `&[u8]`, and `TermRef<'_>` stay in a synchronous call; use `String`, `Bytes`, or `OwnedTerm` across suspension or ownership boundaries. Raw `Term` is an explicit escape hatch. |
| Resources | Normal calls support registered `ResourceArc<T>` values, owned and borrowed decoding, stable identity, and plain Rust `Drop`. Environment-taking destructor callbacks, resource monitors, dirty resource values, and resource-backed binaries are not supported yet. | Use `#[resource]` and `Resource<T>` for VM-local opaque Rust state. Access is explicit through the resource API rather than Rustler callback conventions. |
| Call environment | `Env<'call>` is a bounded compatibility capability. Its supported normal-call and load-callback operations are documented explicitly; it is not general `Env` or a raw NIF handle. | A BIF opts into `&mut dyn EnvOps` for short, non-suspending effects. Application code receives the trait object and does not construct or name the concrete VM context. |
| Capabilities outside a call | Handleless `OwnedEnv`, arbitrary-thread send, and Rustler worker-spawner patterns are unavailable. A retained `LocalPid` remains bound to its originating VM. | `Node`, process handles, typed services, and async, thread, or fiber process contexts own explicit VM-scoped capabilities. Choose the context whose waiting and failure contract matches the work. |
| Normal scheduling | A normal NIF runs on its BEAM caller's scheduler thread. It must remain short, bounded, and non-blocking. | A normal BIF has the same caller-owned scheduling rule. It must remain short, bounded, and non-blocking. |
| Dirty scheduling | Supported scalar and owned signatures can keep `DirtyCpu` or `DirtyIo`. The unchanged Rustler body runs to completion; some term, error, atom, and resource shapes remain compile-time gated. | `schedule = "dirty_cpu"` or `"dirty_io"` moves owned arguments to bounded blocking work and supplies a `CancelToken`. Saturation raises `system_limit`. |
| Async work and cancellation | Rustler does not make a normal NIF async. DREAM does not retrofit cancellation into an unchanged dirty body, and the declined `OwnedEnv` pattern is not an async substitute. | Dirty work checks `CancelToken` cooperatively. Long-lived async work usually belongs in an async native process or typed service; thread and fiber homes cover blocking or scheduler-coupled loops. |
| Reductions | Shimmed functions keep the stock-compatible one-reduction descriptor baseline. `consume_timeslice` can charge a normal caller and asks the body to return soon; it is a dirty-call no-op. | `#[bif]` accepts constant or input-length cost expressions. `EnvOps::charge` supports explicit body accounting. `dreamvm inspect native-costs` reports linked declarations; there is no automatic calibration command. |
| Errors and panics | Rustler codecs, `NifResult`, `Error`, `Return`, and panic conversion preserve the supported Rustler call contract. Keep stock-runtime tests for representation-sensitive behavior. | Decode failure raises `badarg`; return `Result<T, Exception>` for an intentional BEAM exception. An unwinding panic at the BIF boundary raises `rust_panic`. |
| Hot code | The BEAM wrapper follows per-VM module-version `load_nif/2` lifecycle rules, including reload, unsupported upgrade, old-code, rollback, and purge behavior. The linked Rust implementation still changes only with a new executable. | BEAM modules can reload normally, but compiled-in Rust does not participate in BEAM hot code loading. Updating the Rust implementation requires a new executable. |
| Multiple VMs | Registration and module-generation state are independent in each VM. Local pids and resources are checked against their originating VM. | `Vm`, `Node`, process handles, pids, and resources retain VM scope. Several VMs may share one host process, allocator, and linked native code; they are not hostile-tenant or crash isolation. |
| Performance | On DREAM, the adapter reaches the shared native dispatch substrate but preserves Rustler's call arena and compatibility conversions where its API requires them. Do not infer a universal overhead from the attribute name. | Direct typed and borrowed codecs can avoid work when their ownership contract fits. Dirty handoff and process boundaries add different costs. Neither path is always faster; measure the real payload and concurrency. |
| Trust boundary | The Rustler crate and its Cargo graph are trusted in-process code on DREAM. Unwinding panics are contained at supported boundaries, but unsafe code, FFI faults, aborts, and memory corruption can terminate the host. | The same trust rule applies. VM-scoped capabilities prevent accidental cross-VM use; they do not sandbox hostile native code. |
| Testing | Best when one source tree is exercised on stock BEAM and DREAM. Compare public results, term shapes, errors, load lifecycle, and any representation-sensitive cases the application relies on. | Test through the public SDK and a real BEAM caller when behavior crosses the language boundary. Use focused codec tests for Rust types and integration tests for scheduler, lifecycle, and VM effects. |
| Deployment | Stock BEAM deploys Rustler's native library in its usual application layout. DREAM instead links the same Rust source into the assembled executable; it never loads that `.so`. | `dreamvm build` links the crate and packages it with the BEAM application. The redistributed executable contains the native implementation; updating it means replacing the executable. |
| API posture | Source compatibility is deliberately bounded and pinned. Use the documented subset rather than assuming an upstream symbol exists in the shim. | `dreamvm-native` is the application facade. It is pre-1.0 and DREAM-specific, and it is the intended path to DREAM's native SDK. |

For detailed contracts, continue to:

- [Writing native functions](../rust-interop/19-native-functions.md) for both
  authoring surfaces and the complete current Rustler boundary;
- [Rustler resources](../rust-interop/20-rustler-resources.md) and
  [Rustler Serde](../rust-interop/21-rustler-serde.md) for those adapter
  surfaces;
- [Terms and the DREAM codec](../rust-interop/02-terms-and-codec.md),
  [environment and suspension](../rust-interop/03-env-and-suspend.md), and
  [process homes](../rust-interop/01-tiers.md) for DREAM-native code; and
- [known limitations](../known-limitations.md#native-extension-compatibility)
  for the current deployment boundary.

## Know what is shared and what is adapter-only

On DREAM, both doors share these runtime foundations:

- linked module, function, and arity registration;
- execution as the calling BEAM process for a normal native call;
- typed decode and encode around the Rust body;
- scheduler dispatch, panic containment, and BEAM-visible failure delivery;
- static inclusion in the assembled executable; and
- the same VM-owned term, process, code-server, and resource foundations.

Rustler names such as `Env<'call>`, `Term<'call>`, `ResourceArc<T>`,
`NifResult`, `rustler::init!`, `consume_timeslice`, and
`thread::is_scheduler_thread` are compatibility adapters. Use them when
Rustler source portability is the goal. They do not unlock the rest of
DREAM's SDK, and their presence does not imply C NIF ABI support.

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
  `#[rustler::nif]` is familiar. The shim is for source portability.
- Do not port an existing Rustler crate before checking the supported subset.
  Keeping a working stock-BEAM oracle is valuable.
- Do not block in a normal BIF or NIF. Reduction accounting is not preemption,
  and an `Env` does not make waiting safe.
- Do not use a dirty call as a long-lived service. Dirty work is one bounded
  call; state, repeated waits, backpressure, and supervision belong in a
  process.
- Do not move borrowed binaries, strings, terms, iterators, or resource borrows
  across a call, trap, or thread boundary. Decode or detach an owned value.
- Do not treat a resource as a serializable Rust object. It is a VM-local
  opaque handle, even when its reference-shaped term can be inspected or
  encoded.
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
facade, `EnvOps`, dirty scheduling, and process homes are the supported choices.

## Migrate from Rustler to DREAM-native

1. Freeze the BEAM-facing module, function names, arities, term shapes, and
   failure behavior in a shared corpus. Keep the stock Rustler result as the
   oracle while porting.
2. Replace `#[rustler::nif]` with `#[bif]`, and name the module once with
   `bif_module!`. Preserve the Rust body when its inputs and outputs map
   directly, as the `checksum` example does.
3. Translate `Encoder` and `Decoder` implementations or derives to DREAM's
   `Encode`, `Decode`, and `DecodeRef`. Make binary-versus-byte-list choices
   explicit with `Bytes` or `ByteList`.
4. Replace call-scoped terms with typed values. Use `Term` only where the
   protocol is intentionally open, `TermRef<'_>` for a synchronous borrow, and
   `OwnedTerm` when the value crosses an ownership boundary.
5. Replace `ResourceArc<T>` with `#[resource]` and `Resource<T>`. Preserve
   VM-local identity and final-owner behavior in tests rather than matching a
   Rust pointer or debug representation.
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

Move in this direction only when stock-BEAM source portability is a real
requirement.

1. Freeze the public BEAM API and build a stock/DREAM result corpus before
   changing the Rust boundary.
2. Keep pure Rust computation in ordinary functions. Adapt only the boundary
   parameters and return types to Rustler `Encoder` and `Decoder` values.
3. Replace `#[bif]` with `#[rustler::nif]` and add the ordinary Rustler
   `init!` declaration and BEAM wrapper. Set `rustler_shim = true` only in the
   DREAM assembly manifest.
4. Replace DREAM codecs and resources with Rustler types that are in the
   current supported subset. Check the resource and Serde guides before
   assuming a derive or callback is available on both runtimes.
5. Remove `EnvOps`, native-process, `Node`, application-environment, and other
   DREAM-only capabilities from the portable boundary. A native process does
   not become a NIF by changing an attribute; redesign its state and lifecycle
   explicitly.
6. Decide how work cooperates with each scheduler. Rustler
   `consume_timeslice` is an explicit body request, not a translation of
   DREAM's cost expression. An unchanged dirty Rustler body cannot keep
   DREAM-native cancellation semantics.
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
[performance guide](../rust-interop/15-performance.md) provides checked
benchmarks and an application-measurement procedure without claiming a
universal winner.

For deployment, add the selected crate to `[native].crates` in
`dream.build.toml`. A Rustler entry adds `rustler_shim = true`; a DREAM-native
entry does not. The [assembly guide](../rust-interop/07-assembly.md#link-native-rust-crates)
documents locked registry, Git, and path sources. The
[native extension](../../examples/native-extension/) is the smallest complete
DREAM-native deployment, while the [ported NIF](../../examples/ported-nif/)
checks the dual-runtime workflow.

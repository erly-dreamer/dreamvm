# Compiler observatory: bounded spike findings

Status: spike complete. This document is the durable deliverable of the
bounded spike scoped in [rust-liveview.md](../rust-liveview.md) ("Bindgen
feasibility", verdict section). The throwaway capture code lives in
`spikes/compiler-observatory/` and is not wired into the workspace build.

## What the spike did

Hosted the then-pinned Elixir 1.20.0-rc.6 compiler as bytecode on DREAM (`dreamvm
elixir`), installed a compilation tracer, compiled an Elixir twin of the
Rust counter view (`Spike.CounterLive`, `use Phoenix.LiveView` + `~H`,
same assigns/events/tick as `examples/tokenboard/native/liveview`) with
the acceptance app's pinned phoenix_live_view 1.1.30 on the code path,
and harvested four sources in one pass:

1. **Tracer events**: `Code.put_compiler_option(:tracers, [Mod])`;
   `Mod.trace(event, env)` receives `{:remote_macro, meta, module, name,
   arity}`, `{:imported_macro, ...}`, `{:local_macro, ...}`,
   `{:struct_expansion, ...}`, and `{:on_module, bytecode, _}` (the
   compiled module's bytecode, in-memory, before any write to disk).
   Verified against the then-pinned Elixir source at tag `v1.20.0-rc.6`
   (`lib/elixir/lib/code.ex`, compiler-tracing section).
2. **The behaviour**: `Phoenix.LiveView.behaviour_info(:callbacks |
   :optional_callbacks)` plus `Code.Typespec.fetch_callbacks/1` on the
   PLV beam (reads the `debug_info` chunk), rendered through
   `Code.Typespec.spec_to_quoted/2`.
3. **The template's assigns sets**: recovered from the compiled
   module's `elixir_v1` debug info (via the `:on_module` bytecode). The
   HEEx engine never exposes its per-dynamic assigns tracking through
   any API; it embeds it in the expanded code as
   `Phoenix.LiveView.Engine.changed_assign?(changed, :key)` checks, one
   `vN = case <checks> do ...` assignment per dynamic slot
   (`deps/phoenix_live_view/lib/phoenix_live_view/engine.ex`,
   `to_conditional_var/3` + `changed_assigns/1`). Walking the
   definitions AST for those case subjects yields the ordered per-slot
   dependency sets and the template's full assigns set.
4. **Inferred set-theoretic signatures**: from the `ExCk` beam chunk,
   rendered through `Module.Types.Descr.to_quoted_string/1`, with
   `Code.put_compiler_option(:infer_signatures, [:elixir,
   :phoenix_live_view, :phoenix])` so cross-module inference consults
   the dependency apps' signatures.

Events, initial-assign field types, and info-message shapes were
harvested from the same debug info: `handle_event/3` clause-head
patterns (event name literals + payload map keys), `mount/3`'s
`assign(socket, kw)` literal keyword types, and `handle_info/2`'s
inferred domain (`:tick` survives as an atom singleton in the ExCk
signature).

A generator (`generate.exs`) then emitted two Rust artifacts from the
harvest: `out/generated/live_view_raw.rs` (raw-layer trait skeleton) and
`out/generated/counter_assigns.rs` (typed assigns struct + event/info
enums). Both are committed for reference and are rustfmt-clean.

## Premise correction: Elixir 1.20 does persist inferred types

The spike's framing ("1.20-final persists NO inferred-type information,
making live capture the only harvest path") is **wrong on the first
half**. Since the checker chunk gained signatures, every exported `def`
of every module compiled by Elixir 1.20 carries its inferred signature
in the beam's `ExCk` chunk: `term_to_binary({:elixir_checker_v8,
%{exports: [{{name, arity}, %{sig: {:infer | :strong, domain, clauses}}
...]}})`, written by `elixir_erl:checker_chunk/4`. Verified empirically
on the pinned toolchain: the stdlib's own beams and the prod-compiled
phoenix_live_view 1.1.30 beams (40/41 exports with signatures) both
carry it, and `Module.Types.Descr.to_quoted_string/1` renders the
descrs (e.g. `Enum.count/1` renders as `(list(term())) -> integer()`). This is
how 1.20's own cross-app inference works: `Module.ParallelChecker`
lazily caches dependency signatures *from the chunk*
(`cache_chunk/3`).

What remains true: there is **no public API** (the chunk name, format,
and `Descr` are internal and version-gated: `elixir_checker_v8` bumps
invalidate consumers silently), and nothing below the export surface is
persisted: private functions, per-call-site argument types, and local
variable types exist only inside `Module.Types` during compilation and
are not observable without patching the compiler.

Consequence: **most of this harvest is artifact-walkable after the
fact** (ExCk + debug_info + Docs chunks on any compiled beam). What
live hosting uniquely adds is (a) the tracer event stream (expansion
sites, which post-expansion artifacts destroy); (b) control of compile
options for code being compiled anyway (keep `debug_info`, widen
`:infer_signatures`); and (c) the only place a richer capture could
ever hook. The observatory is best understood as *one harvest library
over (ExCk, debug_info, Docs, tracers)* that runs identically over
fresh compilation and existing artifacts, not as a capability cliff
between the two.

## DREAM hosting: no missing seam

The full pipeline (tracer installation, `use Phoenix.LiveView` + HEEx
compile against the 1.1.30 dependency tree, debug-info walk, ExCk
harvest, artifact generation) ran under `dreamvm elixir` and produced
output **byte-identical** to the host-BEAM oracle (same pinned
toolchain, same script): identical macro-event streams, identical
7860-byte module, identical harvest JSON, identical generated Rust. No
compiler-hosting seam is missing.

## Generated vs hand-written: the comparison

Hand-written targets: `LiveView` trait
(`crates/dreamvm-liveview/src/view.rs`) and
`CounterAssigns`/`CounterEvent`/`CounterInfo`
(`examples/tokenboard/native/liveview/src/lib.rs`).

### Counter data shapes

| Item | Hand-written | Generated | Verdict | Source |
| --- | --- | --- | --- | --- |
| `CounterAssigns.count` | `i64` | `i64` | exact | field name from HEEx changed-tracking; type from `mount` assign literal |
| `CounterAssigns.label` | `String` | `String` | exact | same |
| `CounterAssigns.ticks` | `i64` | `i64` | exact | same |
| `CounterEvent::Inc` | unit variant | unit variant | exact | `handle_event/3` clause pattern `"inc"` |
| `CounterEvent::Set` | `{ value: i64 }` | `{ value: OwnedTerm }` | **gap: payload type** | key from pattern `%{"value" => v}`; no type source |
| `CounterInfo::Tick` | unit variant | unit variant | exact | ExCk: `handle_info/2` inferred as `(:tick, term()) -> ...` |
| Template slots | `[label], [count], [ticks]` | `v0:[label], v1:[count], v2:[ticks]` | exact (order + statics/dynamics arity + root) | engine's embedded `changed_assign?` checks |

### The trait

| Hand-written `LiveView` | Generated `LiveViewRaw` | Verdict |
| --- | --- | --- |
| `const NAME` (registry key) | absent | DREAM-adapter concept, not a PLV artifact; idiomatic layer by design |
| `type Assigns: Encode + Decode` | absent (`render(assigns: OwnedTerm)`) | associating a struct with the callbacks is curation; the struct itself generated separately |
| `type Event: LiveEvent` | absent (`handle_event(event: String, ...)`) | same: the enum is generated, the enum-dispatch design is curation |
| `type Info: Decode` | absent (`handle_info(msg: OwnedTerm, ...)`) | same |
| `template() -> &Template<Assigns>` | absent (behaviour has `render/1`) | template-as-value is the DREAM adapter split, not in any artifact |
| `mount(Params, Session, ctx) -> Result<Assigns, ViewError>` | `mount(params, session, socket) -> MountResult::{Ok, OkOpts}` | raw parity on inputs and result union; assigns-return + `ViewError` are idiomatic |
| `handle_event(Event, &mut Assigns, ctx) -> Result<EventOutcome, _>` | `handle_event(...) -> EventResult::{NoReply, Reply}` | return-shape parity: `EventOutcome`'s two variants fall out of the `@callback` return union |
| `handle_info(...)` defaulted | defaulted (in `optional_callbacks`) | parity, including defaultedness |
| (absent) | `handle_params/handle_call/handle_cast/handle_async/terminate` | behaviour has 9 callbacks; the hand trait's 4-callback slice is a scope decision no artifact encodes |
| `mount`/`handle_event` required | all 9 optional | `behaviour_info(:optional_callbacks)` lists **all** callbacks (Renderer's `__before_compile__` can inject `render`); required-ness is DX intent, not artifact fact |

### Honesty notes on the generator

- The result enums (`MountResult`, `EventResult`, ...) were transcribed
  from the harvested `@callback` return unions into a per-callback
  mapping table by hand; the spike did not parse the spec AST into
  Rust types mechanically. The harvest contains the full spec AST, so
  that step is mechanical work, not a feasibility question.
- Assigns field types come from `mount`'s literal keyword (`count: 0`
  becomes `i64`); any non-literal initializer degrades that field to
  `OwnedTerm`. This is AST analysis, not type inference; see the gap
  table.

## Gaps and the type source that closes each

| Gap | Why | Closing source |
| --- | --- | --- |
| Event payload field types (`value: i64`) | Params arrive as unsigned JSON; the descr lattice has no string singletons and `handle_event`'s params infer as `term()`. The hand-written `i64` encodes a *decode contract*, present in no artifact. | Only usage-site inference (`assigns.count = value` yields `integer()`): 1.20 computes this internally per-variable but does not persist or expose it. Needs an upstream type-query API (tracer-style events from `Module.Types`, worth an upstream conversation) or corpus heuristics. Dialyzer adds nothing here (same `term()` verdict on unsigned params). |
| Assigns field types beyond literals | `Phoenix.Component.assign/2` infers `(term(), ...) -> dynamic()`, so socket assign types wash out at every callback boundary; ExCk carries nothing per-call-site. | Same upstream type-query API; or Dialyzer PLT success typings (DREAM builds PLTs) for modest refinement over whole functions; or literal/AST analysis (what the spike shipped). |
| Required-vs-optional callbacks, the 4-callback slice, `NAME`, typed-assigns association, `template()`-as-value, `ViewError` | Design intent; the artifacts genuinely do not encode it. | None; this *is* the hand-curated idiomatic layer of the two-layer verdict in rust-liveview.md. The spike measured the boundary exactly where that verdict predicted. |
| Macro expansion *results* paired to call sites | Tracer events carry call-site meta but not the expansion; the expansion exists only in the final AST. | Correlate tracer meta with `debug_info` AST spans (coarse, line-level), or an upstream richer tracer event. Not needed for the raw layer. |

Untested edges (bounded out): always-render slots (`keys == %{}`),
nested assigns (`@user.name` routes to `nested_changed_assign?` paths, the
walker collects them but no fixture exercised it), comprehensions and
`live_component` subtrees, `:strong` signatures from `@spec`-carrying
modules.

## Verdict: go, re-scoped

**Go.** The raw layer is mechanically reachable and the counter's data
shapes hit exact parity everywhere a type source exists; every miss has
a named cause and a named (or explicitly absent) closing source. The
rust-liveview.md two-layer verdict stands unchanged: the idiomatic
layer (adapter architecture, associated types, builders, error shape)
remains hand-curated, and this spike measured that boundary precisely.

Re-scoping from the original framing: the moat is not "only live
capture can see types" (ExCk persistence falsifies that) but "DREAM
ships the compiler, the artifacts, and the harvest in one place"; the
same harvest library serves fresh compilation (with tracers and
controlled options) and existing beams identically, and DREAM already
owns the adjacent type sources (OTP Type chunk, PLTs, EEP-48).

Next increment if scheduled (none of it is v0.8 work):

1. Replace the generator's hand mapping table with mechanical spec-AST
   to Rust-type lowering (the harvest already carries the AST).
2. Run the harvest over the full acceptance app + phoenix_live_view
   corpus to measure hit-rate on the untested edges above.
3. Decide the product surface (a `dreamvm bindgen` subcommand vs a
   build.rs helper) only after (2) shows the corpus hit-rate justifies
   it; ExCk's version gate (`elixir_checker_v8`) means any consumer
   must pin and re-verify per Elixir release, exactly like the OTP pin
   discipline in `mise.toml`.

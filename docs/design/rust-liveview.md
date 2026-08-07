# Rust LiveView

Write a Phoenix LiveView view whose application code is 100% Rust. Phoenix's
channels, transport, and diff engine keep running as BEAM bytecode; the Rust
surface produces `Phoenix.LiveView.Rendered`-compatible trees and Phoenix
diffs them. The app developer writes no Elixir: a DREAM-shipped generic
adapter module proxies the LiveView behaviour callbacks to a registered Rust
view.

What works today is the core vertical: mount, render and diff, `handle_event`,
and server push, exercised end to end by the `dreamvm-tokenboard-liveview`
counter example. Not yet supported: components, uploads, comprehension diffs,
and live navigation. The generalizing dispatch primitive is specified in
[native-module-export.md](native/native-module-export.md); this document owns the
LiveView-specific surface and the Elixir-idiom-to-Rust-idiom mapping record.

## Verified wire contract

Verified against the pinned `phoenix_live_view` **1.1.30** (the version in
`acceptance/phoenix_app/mix.lock`; source fetched from the hex tarball, not
recalled from memory). Citations are file:line into that package.

### The `Rendered` tree

`lib/phoenix_live_view/engine.ex:108`:

```elixir
defstruct [:static, :dynamic, :fingerprint, :root, caller: :not_available]
```

- `static :: [String.t()]`: literal segments. The engine maintains
  `length(static) == length(dynamic slots) + 1`; dynamics are interleaved
  between consecutive statics.
- `dynamic :: (boolean() -> [dyn()])`: **a fun of one boolean**
  (`track_changes?`), engine.ex:119. Each returned element is
  `dyn() :: nil | iodata() | Rendered.t() | Comprehension.t() | Component.t()`
  (engine.ex:110-115). `nil` means "unchanged slot".
- `fingerprint :: integer()`: an opaque equality token. The diff engine
  only compares it against the print tree
  (`lib/phoenix_live_view/diff.ex:400,421`); any stable integer that changes
  when the static structure changes is valid.
- `root :: nil | true | false`: whether the template has a single static
  root tag; the diff emits `:r => 1` on a fresh render when set
  (diff.ex:421-442).

`Phoenix.LiveView.Comprehension` (engine.ex:58) and
`Phoenix.LiveView.Component` (engine.ex:10) are the other two container
shapes; both are out of the v0.8 vertical.

### How Diff consumes it

`Phoenix.LiveView.Diff.render/4` starts traversal with
`track_changes? = true` (diff.ex:155-157). `invoke_dynamic/2`
(diff.ex:587-600) calls `dynamic.(changed?)`:

- fingerprint matches the print tree → `invoke_dynamic(rendered, changed?)`
  and only non-`nil` dynamics emit (diff.ex:400-419);
- fingerprint differs → `invoke_dynamic(rendered, false)`, a **full
  render**; every slot must return its real value, never `nil`
  (diff.ex:421-442).

So the dynamic fun must genuinely respond to its argument: `nil`-for-
unchanged is only valid when called with `true`. A plain binary/iodata
dynamic is serialized at its slot index; a `nil` is skipped
(diff.ex:614-691).

### Callback return contracts

- `mount/3` → `{:ok, socket}` or `{:ok, socket, opts}`; enforced by
  `handle_mount_result!` (`lib/phoenix_live_view/utils.ex:385-402`).
- `handle_event/3` → `{:noreply, %Socket{}}` or
  `{:reply, map, %Socket{}}`; enforced by `view_handle_event/3`
  (`lib/phoenix_live_view/channel.ex:517-543,624-664`).
- `handle_info/2` → `{:noreply, %Socket{}}`
  (channel.ex:545-562 via `handle_result`).
- `render/1` → must be `%Rendered{}`; enforced by `check_rendered!`
  (`lib/phoenix_live_view/renderer.ex:126`).
- `__live__/0` → the view-module config map
  (`%{kind: :view, container: ..., layout: ..., lifecycle: ..., log: ...}`),
  read by `load_live!` (`lib/phoenix_live_view/static.ex:303`), the channel
  (channel.ex:1157), route/logger/renderer. `Phoenix.LiveView.__live__/1`
  (`lib/phoenix_live_view.ex:471`) is the public constructor for that map,
  so the adapter delegates to it rather than hardcoding the shape.

### Change tracking

Assigns carry a `__changed__` map (`%Socket{assigns: %{__changed__: %{}}}`,
`lib/phoenix_live_view/socket.ex:61-67`). `Phoenix.Component.assign` records
changed keys through `Utils.force_assign` (utils.ex:89-111);
`render_assigns/1` passes the full assigns map (including `__changed__`)
into `render/1` (renderer.ex:121-124). The compiled template's dynamic fun
consults `__changed__` when its boolean is `true` and returns `nil` for
slots whose referenced assigns are all unchanged (engine.ex:206-219). The
channel gates rendering on `Utils.changed?` and clears `__changed__` after
each diff (channel.ex:1007-1041).

Consequence for DREAM: **assign semantics are not reimplemented**. The
adapter merges Rust-computed assign updates through
`'Elixir.Phoenix.Component':assign/2`, so `__changed__` bookkeeping,
`changed?` gating, and clearing stay Phoenix-owned and version-exact.

## Architecture

```
Phoenix router (demo fixture)                       BEAM bytecode
  live "/counter", DreamVM.LiveView.Adapter,
    session: %{"dreamvm_view" => "counter"}
        |
Phoenix.LiveView.Channel  ── apply(Adapter, mount|render|handle_event|...)
        |
'Elixir.DreamVM.LiveView.Adapter'   DREAM-shipped .beam (companion module,
        |                            layer 3 of native-module-export)
        |  call_ext
dreamvm_liveview:*  #[bif] dispatch surface          Rust
        |
ViewRegistry (inventory) ── the registered `impl LiveView` + its Template
```

### The adapter module

One generic, DREAM-shipped Elixir module (`DreamVM.LiveView.Adapter`),
committed as source plus a pinned-toolchain `.beam` fixture (the
`crates/dreamvm-sched/sources/` pattern, compiled with `elixirc` instead of
`erlc`). It is the only BEAM code in the system that the LiveView behaviour
sees, and it exists because DREAM has no native closures:
`Rendered.dynamic` must be a real BEAM fun, so BEAM code must mint it.

It is Elixir for its audience (LiveView users reading the mechanism) and
for native module naming, but deliberately **not** `use Phoenix.LiveView`:
every Phoenix call in it is a plain runtime remote call, so the fixture
compiles with the pinned `elixirc` alone (no Hex dependency tree at
regeneration time) and stays decoupled from the pinned phoenix_live_view
version.

- `'__live__'() -> 'Elixir.Phoenix.LiveView':'__live__'([]).`:
  version-proof delegation.
- `mount(Params, Session, Socket)`: reads the view key from the route
  session (`"dreamvm_view"`), calls the mount dispatch BIF, merges the
  returned initial assigns (plus a private `'__dreamvm_view__'` assign
  carrying the key) via `'Elixir.Phoenix.Component':assign/2`, returns
  `{ok, Socket1}`.
- `render(Assigns)`: fetches `{Statics, Fingerprint, Root}` from the
  template dispatch BIF and builds the `Rendered` struct-map directly:

  ```erlang
  #{'__struct__' => 'Elixir.Phoenix.LiveView.Rendered',
    static => Statics,
    dynamic => fun(Track) ->
        dreamvm_liveview:render_dynamics(Key, Assigns, Track)
    end,
    fingerprint => Fingerprint, root => Root,
    caller => not_available}
  ```

  The closure captures the full assigns map (including `__changed__`), so a
  later `dynamic.(false)` full render re-enters Rust with the same assigns
  and the correct tracking flag.
- `handle_event(Event, Payload, Socket)` / `handle_info(Msg, Socket)`:
  call their dispatch BIFs with the event/message and the current assigns;
  the BIF returns `{reply | noreply, ChangedAssigns}`; the adapter merges
  through `assign/2` and returns the exact tuple shape the channel
  validates.

One adapter serves every registered Rust view; routes differ only in their
session map. LiveView identity (`socket.view`) is the adapter for all Rust
views, which the diff engine never inspects beyond `__live__/0` and
fingerprints.

### The dispatch BIFs (`dreamvm_liveview` module)

Synchronous `#[bif]`s with `wants_env = true`
([native-module-export.md](native/native-module-export.md) layer 1):

- `template(ViewKey)` → `{Statics, Fingerprint, Root}` from the registered
  view's compiled template.
- `mount(ViewKey, Params, Session)` → initial assigns map. `EnvOps` gives
  mount the channel process's identity, so a view can arm a server-push
  timer (`env.send_after` to self) with no process machinery; the timer
  message arrives as `handle_info`.
- `render_dynamics(ViewKey, Assigns, Track)` → `[dyn()]`: decodes the
  typed assigns struct plus `__changed__`, evaluates each dynamic slot, and
  returns `nil` for a slot whose referenced fields are unchanged when
  `Track` is `true`.
- `handle_event(ViewKey, Event, Payload, Assigns)` →
  `{nil | ReplyMap, NewAssigns}` (`nil` means no-reply; a reply is always a
  map).
- `handle_info(ViewKey, Msg, Assigns)` → `NewAssigns` (the caller's own
  assigns term is returned unchanged for a message outside the view's `Info`
  protocol).

Callback bodies run on the channel process's scheduler slot, matching where
Elixir LiveView callbacks run. Panics contain as `error:rust_panic` and
crash the channel process exactly as a raising Elixir callback would.

### State flow

View state is the typed assigns struct, owned by the BEAM socket as terms.
Every callback decodes assigns → struct, mutates the struct, and returns
only the changed fields (computed with per-field `PartialEq` against the
pre-callback value) so `Phoenix.Component.assign` sees a minimal change set.
No Rust-side state registry: a restartable channel process, dead renders,
and reconnects all keep working because the socket owns everything, exactly
as in Elixir LiveView. Views that need heavyweight native state hold a
`#[resource]` handle in an assign.

## The template story

### Decision: proc-macro `heex!`, inline templates

A `heex!` proc-macro compiling an inline template literal at Rust compile
time, over a build-script `.heex` file pipeline:

- **Typed assigns need rustc.** The macro rewrites `@field` to
  `assigns.field` in generated code; an unknown assign fails the ordinary
  type check, with the error span mapped onto the template token. No
  cross-item introspection, no registry of struct fields; the type system
  is the checker. A build script cannot place spans into foreign files and
  would re-implement half of this with worse errors.
- **The static/dynamic split is a pure function of the template**, so it
  belongs at macro expansion exactly as Phoenix computes it at Elixir
  compile time (engine parity, one mental model).
- A `heex_file!("templates/counter.heex")` variant for external files and
  editor tooling is additive later (same compiler core, `include_str!`
  semantics) and does not change this decision.

### Compilation model

The macro mirrors `Phoenix.LiveView.Engine`'s output shape:

- parse the template into `N+1` static literals and `N` dynamic slots;
- each dynamic slot is a Rust expression (with `@field` sugar) evaluated
  against `&Assigns`, HTML-escaped by default through a `ToHtml` trait
  (`Raw(...)` opts out), the `Phoenix.HTML.Safe` equivalent;
- each slot records its referenced assign fields; `render_dynamics` returns
  `nil` for a slot when tracking is on and none of its fields appear in
  `__changed__`;
- `fingerprint` is a stable 64-bit hash of the static segments computed at
  expansion; `root` is computed from the parse (single static root tag);
- v0.8 vertical: flat iodata dynamics. Nested `Rendered` (conditional
  blocks), `Comprehension` (`:for`), and `Component` slots are explicitly
  deferred until the demo's evidence; the parser rejects what it does not
  compile rather than approximating.

### Typed assigns and events

```rust
#[derive(Encode, Decode)]        // encode/decode <-> assigns map,
struct CounterAssigns {          // per-field change detection,
    count: i64,                  // __changed__ field-set decoding
}

#[derive(LiveEvent)]            // "inc" -> Inc; payload fields decoded
enum CounterEvent {             // from the phx event params map
    Inc,
    Set { value: i64 },
}

struct Counter;

impl LiveView for Counter {
    const NAME: &'static str = "counter";
    type Assigns = CounterAssigns;
    type Event = CounterEvent;
    type Info = Tick;

    fn mount(_p: Params, _s: Session, ctx: &mut ViewCtx<'_>)
        -> Result<CounterAssigns, ViewError> { ... }
    fn handle_event(ev: CounterEvent, a: &mut CounterAssigns,
        ctx: &mut ViewCtx<'_>) -> Result<EventOutcome, ViewError> { ... }
    fn handle_info(t: Tick, a: &mut CounterAssigns,
        ctx: &mut ViewCtx<'_>) -> Result<(), ViewError> { ... }
    fn template() -> &'static Template<CounterAssigns> {
        heex! { CounterAssigns,
            r#"<div>
                 <span>Count: {@count}</span>
                 <button phx-click="inc">+</button>
               </div>"#
        }
    }
}

register_live_view!(Counter);   // inventory registration under NAME
```

Unknown template assigns, unknown event fields, and a payload/enum mismatch
are compile errors or decoded `badarg`s, never silently-empty renders.

## Mapping cookbook

The reusable Elixir-idiom → Rust-idiom decisions, recorded as they were
made. Each is a candidate convention for any future "Rust surface for an
Elixir framework" work, LiveView or not.

| Elixir idiom | Rust idiom | Notes |
| --- | --- | --- |
| `use Phoenix.LiveView` (macro injecting callbacks + `__live__/0`) | `impl LiveView for T` + `register_live_view!(T)` | A `use`-style macro is a *module contract*: behaviour conformance plus a generated-defs list. Model it as a trait plus an inventory registration; never as a typed call. |
| Behaviour (`@callback`) | Trait with associated types | Optional callbacks become defaulted trait methods. |
| Assigns map + `__changed__` | Named struct + derived per-field change set | Unknown assigns move from runtime `KeyError`/silent `nil` to compile error. The map's openness is deliberately given up; open extras would re-import stringly-typed access. |
| `assign(socket, ...)` change tracking | Delegated to real `Phoenix.Component.assign/2` from the adapter | Never reimplement framework bookkeeping that BEAM code can be asked to do; version drift then stays Phoenix's problem. |
| HEEx `~H` sigil (EEx engine at Elixir compile time) | `heex!` proc-macro at Rust compile time | Same artifact (static/dynamic split + fingerprint), same compile-time placement, host language's checker does the assign validation. |
| Protocol (`Phoenix.HTML.Safe`) | Trait (`ToHtml`), escape-by-default, `Raw` newtype opt-out | Protocol dispatch on term type becomes trait dispatch on Rust type. |
| Event name string + params map | Enum with derive (`LiveEvent`); variant per event name, fields decoded from params | Pattern-matched callback heads (`handle_event("inc", _, socket)`) become match arms; the decode failure is one typed place instead of a `FunctionClauseError`. |
| Keyword opts (`{:ok, socket, temporary_assigns: [...]}`) | `Result<Assigns, ViewError>` returned from `mount` | The plain `{:ok, socket}` return is `Ok(assigns)`; `temporary_assigns` is not yet surfaced. |
| Funs in returned terms (`Rendered.dynamic`) | Cannot exist natively; a DREAM-shipped companion `.beam` mints the closure that re-enters Rust | The one place BEAM code is irreplaceable. Generalized as layer 3 of [native-module-export.md](native/native-module-export.md). |
| `send(self(), msg)` / `Process.send_after` for server push | `ViewCtx` over `EnvOps` (`send_after` to the channel process) | The callback context object is the capability surface; no global process dictionary equivalents. |
| Behaviour-callback state threading (socket in/out) | `&mut Assigns` + returned status enum | Mutation-in-place plus an explicit status is clearer in Rust than rebuilding a socket value; the term-level socket never crosses into Rust. |
| Module identity (`socket.view`) | Registry key string (`NAME`) carried in a private assign | Rust views are values, not modules; identity is data. |

## Bindgen feasibility: generating the Rust surface from Elixir/Erlang artifacts

Assessment only; nothing here is built in the v0.8 program.

### What is mechanically extractable

- **Behaviour callback lists**: `behaviour_info(callbacks)` is runtime-
  callable from any loaded module; `-callback` specs live in the abstract
  code chunk when compiled with `debug_info`. Traits with term-shaped
  signatures (`Term -> Term`) are generatable today.
- **Types on the callback signatures**: `-spec`/`-callback` types, EEP-48
  signatures, the OTP Type chunk (DREAM already parses it for the JIT
  lattice), and Dialyzer success typings from PLTs (DREAM already builds
  PLTs) refine `Term` into structural Rust types. Records and typespecs map
  to structs mechanically.
- **Struct shapes**: `defstruct` fields are in the module's `__struct__/0`;
  Elixir 1.21+ typed structs (announced next-milestone after 1.20) will
  make these nominally typed at the source.

### What is not extractable from artifacts

The macro DX layer (the part people love) lives in **macro
implementations**, not in post-expansion AST. `~H` compiles to a fun that
builds `%Rendered{}`; the expansion tells you nothing about the template
language. `use Phoenix.LiveView`'s expansion is a pile of defs, not the
contract "implement these four callbacks and return these tuple shapes".
Every essential fact in the wire-contract section above was recovered by
reading framework *source*, not signatures: "dynamic is a fun of
track_changes", "nil means unchanged", "assign/2 must own `__changed__`";
none of it is encoded in any machine-readable artifact. A generator
consuming artifacts alone would emit a correct-but-hostile raw layer and
could not produce this document's design decisions.

### The compiler observatory variant

DREAM hosts the Elixir compiler as bytecode, which enables a strictly
stronger harvest than static artifact walking:

- **Compilation tracers** (`:tracers` compiler option) observe
  `remote_macro`/`local_macro` events with call-site metadata, pairing
  pre-expansion forms with their expansions, the information that
  post-expansion AST destroys.
- **Live type harvest**: Elixir 1.20 (the repo pins its rc) completes
  set-theoretic inference across all constructs: guards, whole-body
  inference, cross-clause occurrence typing, row-typed map key tracking
  with `Map.put/delete/replace` transformers, inference across
  dependencies. *Correction, measured by the spike
  ([compiler-observatory.md](jit/compiler-observatory.md)):* exported-def
  signatures **are** persisted, in the internal version-gated `ExCk`
  beam chunk (`elixir_checker_v8`) that cross-app inference itself
  reads; there is still no public API, and nothing below the export
  surface (private functions, per-call-site and local-variable types)
  is persisted or observable without patching the compiler.
- **Per-instantiation macro signatures**: capturing the type system's
  verdict on expanded code and lifting it back to the un-expanded call
  site gives each macro invocation an empirical, monomorphization-style
  signature. Corpus generalization to parametric signatures is heuristic,
  but workable for disciplined DSL macros (router DSLs, Ecto schemas).
  `use`-style macros stay modeled as module contracts, never typed calls.
- **Fusable type sources DREAM uniquely holds**: live 1.20 inference, the
  OTP Type chunk, Dialyzer PLTs, EEP-48, and `-spec`s: five sources, one
  host. `Kernel.ParallelCompiler` `profile: :time` now reports per-module
  type-checking cost, so the harvest can be budgeted.
- **HEEx-derived assigns structs**: the HEEx engine already computes which
  assigns a template touches (it drives change tracking). A
  template-compile under the observatory can emit the assign set, and,
  fused with inference, field types, meaning **typed assigns structs are
  generatable from templates**. That is the eventual replacement for this
  program's hand-written assigns struct; the hand-written struct stays
  correct (and is the shape the generator must hit) for the v0.8 slice.

### Verdict

- Static artifact walking alone: **not worth building** beyond trait
  skeletons; it cannot see macro DX and, post-1.20, cannot see the best
  type information either.
- Compiler observatory: **credible for the raw layer**, behaviour traits
  with inferred types, records/structs, and template-derived assigns
  structs are all mechanically reachable, and DREAM's position (hosting
  the compiler, already owning Type-chunk and PLT tooling) is a real
  moat. It still does not produce the idiomatic layer: adapter
  architecture, closure workarounds, escape-by-default, builder shapes,
  and every row of the mapping cookbook remain hand-curated design.
- The right structure is therefore **two-layer, bindgen-style**: an
  observatory-generated raw layer under a hand-curated idiomatic layer.
  This LiveView program *is* the idiomatic layer for one behaviour, built
  first so the generator has a target to hit.

**Bounded spike shape** (executed; findings and go/no-go in
[compiler-observatory.md](jit/compiler-observatory.md)): host the
compiler over `phoenix_live_view` plus one sample app with tracers and
inference capture on; harvest (a) the LiveView behaviour callbacks fused
with inferred types and (b) the counter template's assign set from the
HEEx engine; emit one generated trait and one generated assigns struct;
success is shape-parity with the hand-written `LiveView` trait and
`CounterAssigns` from this program. If parity fails, the delta is the
measured gap between artifact reality and the DX bar, which is itself the
decision input for whether generation ever replaces curation.

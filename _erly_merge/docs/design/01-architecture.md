# 01: Architecture

The layer map in `crates/xtask/src/main.rs::layer_map` is authoritative
for crate layering. This doc reflects the intent; if the two
disagree, the map wins and this doc gets updated. Per-crate scope
and sequencing live in `02-roadmap.md`.

## Node-shape spectrum

erly's foundation crates are building blocks for a spectrum of
Rust-side BEAM-connected processes. The spectrum spans:

### Initiator-only client (Mode A)

A Rust process that opens outbound dist connections to BEAM peers and
issues RPC calls. No listener; not visible in peers' `nodes()`. The
canonical shape for static analysers, observability daemons, custom
RPC clients, deployment tooling.

Stack: `erly-erldist` (sans-io codec) + `erly-erldist-blocking`
or `erly-erldist-tokio` (transport adapter) + `erly-rpc` +
`erly-dist-pool-blocking` or `erly-dist-pool-tokio` (multi-peer
management) + `erly-cluster` (typed introspection) +
`erly-cluster-fanout` (multi-node queries) + `erly-anchor` (cleanup
on disconnect).

- Mode A (initiator-only): served by `erly-erldist-blocking`
  + `erly-rpc-blocking` (sync) OR `erly-erldist-tokio` +
  `erly-rpc-tokio` (async).

`erly-node-blocking` is NOT needed for Mode A. A long-running Rust
service that only initiates connections still benefits from the full
stack.

### Hidden cluster member (Mode B)

A Rust process that accepts inbound dist connections from BEAM peers
and integrates into the cluster mesh, but advertises `DFLAG_PUBLISHED = 0`.
Doesn't appear in `nodes()`; doesn't participate in `global` or
`net_kernel` cluster-wide protocols. Suitable for ephemeral debugging
tools that attach to running clusters.

- Mode B/C (visible node): served by `erly-node-blocking`
  (sync) OR `erly-node-tokio` (async, a rewrite per ADR 0028).

Stack: Mode A stack + `erly-node-blocking` (listener + peer registry +
mailbox abstraction) configured with `NodeMode::Hidden`.

### Visible real node (Mode C)

A Rust process that advertises `DFLAG_PUBLISHED = 1`. Appears in
`nodes()`. Responds to `net_kernel` and `global` protocol messages
(honest stubs by default). Suitable for production Rust-side services
that participate as first-class cluster peers.

Stack: Mode B stack + `NodeMode::Visible` configuration. Optional
custom `SystemMessageHandler` / `GlobalHandler` for deeper participation
in OTP protocols; inbound `SPAWN_REQUEST`s surface as
`NodeEvent::SpawnRequest` events the consumer answers via
`Node::reply_spawn_request` (the event model, ADR 0035 -- there is no
installed spawn handler on the blocking node).

### Choosing a shape

The shape is a deployment decision; the same code can run as Mode A
during development (no listener, no EPMD registration) and Mode C in
production (full peer participation). The foundation crates are mode-
agnostic; consumers configure the participation level explicitly.

## Layered structure (planned)

```
erly-symbols                                       <- layer 1: identity foundation
   |
   v
erly-etf      erly-cookie       erly-erl-term    <- layer 2: smallest format /
   |               |                   |                       auth readers /
   v               |                   |                       term-source parser
erly-beam-format  |   erly-erl-ast   |             <- layer 2: format readers
       |           |       |           |                       (same-layer DAG;
       |           |       v           |                        ADR 0009)
       |           |   erly-spec      |             <- layer 3: spec/type parser
       |           |       |
       v           v       v
erly-beam-diff   erly-epmd   erly-appup          <- layer 3: small diffs /
                                erly-relup                     EPMD / release
                                erly-release                   resource readers
                          |
                          v
                  [rizer-spec-diff]  erly-erldist   <- layer 4: signature diff
                                     erly-rpc                  / distribution
                                    (sans-io)                  protocol + RPC
                          |
                          +-- erly-epmd-blocking   <- layer 4: sync adapter
                          |
                          +-- erly-erldist-blocking<- layer 5: sync adapter
                          |
                          +-- erly-code-server-model<- layer 5: code-server rules
                                       |                          model (sans-io)
                                       v
                          erly-cluster             <- layer 6: introspection
                                       |
                                       v
                          erly-rollout (anticipated)<- layer 9: deployment app

erly-app-resource  erly-crashdump  erly-trace-events  <- layer 2-3: .app / crash
erly-config        erly-profiling  erly-dets               dump / trace events /
erly-disk-log                                               config / profiling / DETS

erly-mnesia  erly-ttb  erly-project-probe         <- layer 3-4: Mnesia /
                                                                TTB / project-probe

erly-tracer-client                                  <- layer 6: live trace streaming

erly-source           erly-gleam-cache            <- layer 2: source CST /
                                                                Gleam cache reader
erly-core-erlang      erly-project                <- layer 3: Core Erlang AST /
                                                                project layout

(anticipated; tool-builder test applies as for all crates)
   erly-behaviours  erly-edoc  erly-exdoc        <- layer 3-4: behaviour analysis /
   erly-elixir-ast  erly-project-lock                         doc extraction /
                                                                Elixir AST / lock files
   erly-ets-snapshot                               <- layer 2: ETS snapshot reader
   [rizer-diagnostics]                              <- layer 2: shared diagnostic model
   [rizer-xref  rizer-callgraph]                    <- layer 5+ (analysis pipeline)
   erly-typesig  erly-dataflow  erly-rules
   erly-checker
   erly-<base>-salsa adapters                      <- per ADR 0003
   erly-<base>-tokio adapters                      <- per ADR 0028
```

Tier numbers are conventional; the layer-map source is the
authority. The roadmap (`02-roadmap.md`) sequences these and
tracks status per crate.

## Dataflow shapes

### Static analysis flow (example consumer pipeline)

```
.beam bytes --[erly-beam-format]--> ParsedBeam
                                      | Dbgi chunk
                                      v
                              [erly-core-erlang]
                                      |
                                      v
                              [erly-types + analysis]
                                      |
                                      v
                                  diagnostics
```

This pipeline is what an external static analyzer would build on
top of `erly`. The `erly-types` and analysis crates are
deferred to "second consumer demands them"; `erly-types` is a
standalone crate once a second consumer appears.

### Cluster introspection flow

```
local code --[erly-epmd]--> port number
                |
                v
        [erly-erldist::Handshake]
        (sans-io state machine)
                |
                v          [erly-erldist-<runtime>]
        [erly-erldist::Conn] <----- runs the state machine
                |
                v
        [erly-rpc::call]
                |
                v
        application logic
```

The runtime adapter is the only crate aware of sockets and
timers. Replacing the runtime is a one-crate swap.

### HCR safety flow

```
old.beam, new.beam --[erly-beam-format]--> two ParsedBeams
                                            |
                                  [erly-beam-diff]   structural diff
                                            |
                                  [erly-spec] x2 -> [rizer-spec-diff]
                                            |        signature diff
                                            |
appup terms      --[erly-appup]--> Appup --+        intent
relup terms      --[erly-relup]--> Relup --+        compiled script
release.tar.gz   --[erly-release]-> Release-+       app graph + .rel
cluster snapshot --[erly-cluster]----------+        live state
code-server snap --[erly-code-server-model]+        load/purge rules
                                            |
                                            v
                                    [rizer-hcr-safety]
                                            |
                                            v
                                  compatibility verdict
                                  (with diagnostics)
```

The two BEAMs are required; everything else is optional.
`rizer-spec-diff` and `rizer-hcr-safety` are downstream
consumers of erly's foundational inputs; erly provides what
they consume, the analyses themselves live downstream.

## Sibling rules

Within a layer, sibling crates may depend on each other in an
acyclic DAG, but only in one direction: a sibling consuming
another sibling as a service. Per ADR 0009 the layer-rule tool
enforces "no upward deps" and trusts cargo to refuse cycles.
`erly-etf` does not depend on `erly-beam-format` even though
beam chunks contain ETF blobs; the dependency direction is
that `erly-beam-format` depends on `erly-etf`, not the
reverse.

When two siblings need to share a *type*, the type moves down a
layer, not sideways. Same-layer dependency for *consumed
services* is fine; same-layer dependency for *shared types* is
the signal that the type belongs on a lower layer. The
distinction is a code-review prompt, not a tooling rule.

## Adapter crate pattern

Where a foundation crate has an opt-in integration with a
runtime, an incremental engine, or a framework:

- The foundation crate stays plain (no salsa, no tokio, no
  framework dep).
- A sibling adapter crate at the same layer-or-higher ties the
  foundation to the integration:
  - `erly-beam-format-salsa` ties `erly-beam-format` to a
    salsa input.
  - `erly-erldist-blocking` ties `erly-erldist` to a blocking
    socket.
- Multiple adapter crates can coexist for the same foundation
  (different runtimes, different engines).

Adapter crates are written when a real consumer asks for them,
not speculatively.

## Runtime axis (added by ADR 0028)

Cross-cutting the layer axis, every crate above the
capability codec tier has a runtime variant:

- **Sans-io tiers** (foundation, protocol, capability codec):
  single column. Same crate serves both sync and async
  consumers. No runtime dep.
- **Above the codec**: parallel `-blocking` and `-tokio`
  columns. Capability clients, pools, nodes, host crates all
  ship in both flavours.

Diagram in `docs/design/06-concurrency-direction.md`.

The runtime axis is independent of the layer axis. A crate
is positioned by both: layer tells you what depends on what;
runtime tells you which sync / async stack it inhabits.

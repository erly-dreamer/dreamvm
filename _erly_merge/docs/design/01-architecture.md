# 01: Architecture

The layer map in `crates/xtask/src/main.rs::layer_map` is authoritative
for crate layering. This doc reflects the intent; if the two
disagree, the map wins and this doc gets updated. Per-crate scope
and sequencing live in `02-roadmap.md`.

## Node-shape spectrum

rizer's foundation crates are building blocks for a spectrum of
Rust-side BEAM-connected processes. The spectrum spans:

### Initiator-only client (Mode A)

A Rust process that opens outbound dist connections to BEAM peers and
issues RPC calls. No listener; not visible in peers' `nodes()`. The
canonical shape for static analysers, observability daemons, custom
RPC clients, deployment tooling.

Stack: `rizer-erldist` (sans-io codec) + `rizer-erldist-blocking`
or `rizer-erldist-tokio` (transport adapter) + `rizer-rpc` +
`rizer-dist-pool-blocking` or `rizer-dist-pool-tokio` (multi-peer
management) + `rizer-cluster` (typed introspection) +
`rizer-cluster-fanout` (multi-node queries) + `rizer-anchor` (cleanup
on disconnect).

- Mode A (initiator-only): served by `rizer-erldist-blocking`
  + `rizer-rpc-blocking` (sync) OR `rizer-erldist-tokio` +
  `rizer-rpc-tokio` (async).

`rizer-node-blocking` is NOT needed for Mode A. A long-running Rust
service that only initiates connections still benefits from the full
stack.

### Hidden cluster member (Mode B)

A Rust process that accepts inbound dist connections from BEAM peers
and integrates into the cluster mesh, but advertises `DFLAG_PUBLISHED = 0`.
Doesn't appear in `nodes()`; doesn't participate in `global` or
`net_kernel` cluster-wide protocols. Suitable for ephemeral debugging
tools that attach to running clusters.

- Mode B/C (visible node): served by `rizer-node-blocking`
  (sync) OR `rizer-node-tokio` (async, a rewrite per ADR 0028).

Stack: Mode A stack + `rizer-node-blocking` (listener + peer registry +
mailbox abstraction) configured with `NodeMode::Hidden`.

### Visible real node (Mode C)

A Rust process that advertises `DFLAG_PUBLISHED = 1`. Appears in
`nodes()`. Responds to `net_kernel` and `global` protocol messages
(honest stubs by default). Suitable for production Rust-side services
that participate as first-class cluster peers.

Stack: Mode B stack + `NodeMode::Visible` configuration. Optional
custom `SystemMessageHandler`, `SpawnHandler`, `GlobalHandler` for
deeper participation in OTP protocols.

### Choosing a shape

The shape is a deployment decision; the same code can run as Mode A
during development (no listener, no EPMD registration) and Mode C in
production (full peer participation). The foundation crates are mode-
agnostic; consumers configure the participation level explicitly.

## Layered structure (planned)

```
rizer-symbols                                       <- layer 1: identity foundation
   |
   v
rizer-etf      rizer-cookie       rizer-erl-term    <- layer 2: smallest format /
   |               |                   |                       auth readers /
   v               |                   |                       term-source parser
rizer-beam-format  |   rizer-erl-ast   |             <- layer 2: format readers
       |           |       |           |                       (same-layer DAG;
       |           |       v           |                        ADR 0009)
       |           |   rizer-spec      |             <- layer 3: spec/type parser
       |           |       |
       v           v       v
rizer-beam-diff   rizer-epmd   rizer-appup          <- layer 3: small diffs /
                                rizer-relup                     EPMD / release
                                rizer-release                   resource readers
                          |
                          v
                  rizer-spec-diff   rizer-erldist   <- layer 4: signature diff
                                    rizer-rpc                  / distribution
                                    (sans-io)                  protocol + RPC
                          |
                          +-- rizer-epmd-blocking   <- layer 4: sync adapter
                          |
                          +-- rizer-erldist-blocking<- layer 5: sync adapter
                          |
                          +-- rizer-code-server-model<- layer 5: code-server rules
                                       |                          model (sans-io)
                                       v
                          rizer-cluster             <- layer 6: introspection
                                       |
                                       v
                          rizer-hcr-safety          <- layer 7: HCR analyzer
                                       |
                                       v
                          rizer-explorer            <- layer 9: validation app
                          rizer-rollout                         (rollout deferred)

rizer-app-resource  rizer-crashdump  rizer-trace-events  <- layer 2-3: .app / crash
rizer-config        rizer-profiling  rizer-dets               dump / trace events /
rizer-disk-log                                               config / profiling / DETS

rizer-mnesia  rizer-ttb  rizer-project-probe         <- layer 3-4: Mnesia /
                                                                TTB / project-probe

rizer-tracer-client                                  <- layer 6: live trace streaming

rizer-source           rizer-gleam-cache            <- layer 2: source CST /
                                                                Gleam cache reader
rizer-core-erlang      rizer-project                <- layer 3: Core Erlang AST /
                                                                project layout

(anticipated; tool-builder test applies as for all crates)
   rizer-behaviours  rizer-edoc  rizer-exdoc        <- layer 3-4: behaviour analysis /
   rizer-elixir-ast  rizer-project-lock                         doc extraction /
                                                                Elixir AST / lock files
   rizer-ets-snapshot                               <- layer 2: ETS snapshot reader
   rizer-diagnostics                                <- layer 2: shared diagnostic model
   rizer-xref  rizer-callgraph  rizer-types         <- layer 5+ (analysis pipeline)
   rizer-typesig  rizer-dataflow  rizer-rules
   rizer-checker
   rizer-<base>-salsa adapters                      <- per ADR 0003
   rizer-<base>-tokio adapters                      <- per ADR 0028
```

Tier numbers are conventional; the layer-map source is the
authority. The roadmap (`02-roadmap.md`) sequences these and
tracks status per crate.

## Dataflow shapes

### Static analysis flow (mirrors diarizer's pipeline)

```
.beam bytes --[rizer-beam-format]--> ParsedBeam
                                      | Dbgi chunk
                                      v
                              [rizer-core-erlang]
                                      |
                                      v
                              [rizer-types + analysis]
                                      |
                                      v
                                  diagnostics
```

This pipeline is what an external static analyzer would build on
top of `rizer`. The `rizer-types` and analysis crates are
deferred to "second consumer demands them"; until that, diarizer
keeps its own.

### Cluster introspection flow

```
local code --[rizer-epmd]--> port number
                |
                v
        [rizer-erldist::Handshake]
        (sans-io state machine)
                |
                v          [rizer-erldist-<runtime>]
        [rizer-erldist::Conn] <----- runs the state machine
                |
                v
        [rizer-rpc::call]
                |
                v
        application logic
```

The runtime adapter is the only crate aware of sockets and
timers. Replacing the runtime is a one-crate swap.

### HCR safety flow

```
old.beam, new.beam --[rizer-beam-format]--> two ParsedBeams
                                            |
                                  [rizer-beam-diff]   structural diff
                                            |
                                  [rizer-spec] x2 -> [rizer-spec-diff]
                                            |        signature diff
                                            |
appup terms      --[rizer-appup]--> Appup --+        intent
relup terms      --[rizer-relup]--> Relup --+        compiled script
release.tar.gz   --[rizer-release]-> Release-+       app graph + .rel
cluster snapshot --[rizer-cluster]----------+        live state
code-server snap --[rizer-code-server-model]+        load/purge rules
                                            |
                                            v
                                    [rizer-hcr-safety]
                                            |
                                            v
                                  compatibility verdict
                                  (with diagnostics)
```

The two BEAMs are required; everything else is optional.
`rizer-hcr-safety` degrades gracefully on missing inputs and
surfaces a `CheckSkippedMissingInput` finding for each absent
optional input.

## Sibling rules

Within a layer, sibling crates may depend on each other in an
acyclic DAG, but only in one direction: a sibling consuming
another sibling as a service. Per ADR 0009 the layer-rule tool
enforces "no upward deps" and trusts cargo to refuse cycles.
`rizer-etf` does not depend on `rizer-beam-format` even though
beam chunks contain ETF blobs; the dependency direction is
that `rizer-beam-format` depends on `rizer-etf`, not the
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
  - `rizer-beam-format-salsa` ties `rizer-beam-format` to a
    salsa input.
  - `rizer-erldist-blocking` ties `rizer-erldist` to a blocking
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

# 01: Architecture

The layer map in `xtask/src/main.rs::layer_map` is authoritative
for crate layering. This doc reflects the intent; if the two
disagree, the map wins and this doc gets updated.

## Layered structure (planned)

```
(layer 0: empty)

rizer-symbols                                     <- layer 1: identity foundation
   |
   v
rizer-etf  rizer-beam-format  rizer-source        <- layer 2: format readers
   |               |               |
   |               +-- rizer-beam-format-salsa    <- layer 2 (sibling adapter)
   |               |
   v               v
rizer-project                                     <- layer 3: project introspection
   |
   v
rizer-epmd  rizer-erldist  rizer-rpc              <- layer 3-4: protocol
                  |
                  +-- rizer-erldist-blocking      <- layer 4 (sibling adapter)

rizer-core-erlang                                 <- layer 4: code model

rizer-types  rizer-callgraph  ...                 <- layer 5+: analysis (deferred)

rizer-hcr-safety  rizer-observer  ...             <- layer 9: applications
```

Tier numbers are conventional; the layer-map source is the
authority.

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
                                            v
                                    [rizer-hcr-safety]
                                            |
                                            v
                                  compatibility verdict
                                  (with diagnostics)
```

`rizer-hcr-safety` may also consume live cluster state via the
cluster path to ground its analysis in what's actually running.

## Sibling rules

Within a layer, sibling crates do not depend on each other.
`rizer-etf` does not depend on `rizer-beam-format` even though
beam chunks contain ETF blobs; the dependency direction is
that `rizer-beam-format` depends on `rizer-etf`, not the
reverse.

When two siblings need to share a type, the type moves down a
layer, not sideways.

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

# erly

Rust crates for working with BEAM, OTP, Erlang, Elixir, and Gleam.

If you are building a tool in Rust that needs to read BEAM files,
talk to an Erlang node, parse a crash dump, introspect a cluster,
or participate as a cluster peer, erly provides the primitives.
Each crate is focused, stands on its own, and composes with the
others without conversion noise.

## What you can do

- **Read and write BEAM file formats.** Decode `.beam` chunks, ETF
  (external term format), crash dumps, DETS tables, disk_log files,
  ETS snapshots, coverage data, profiler output.
- **Talk the Erlang distribution protocol.** Sans-io codecs for EPMD,
  the dist handshake, and RPC, plus blocking and tokio adapters that
  own the TCP connection.
- **Query a live BEAM node.** Typed clients for `supervisor`,
  `pg`, `global`, `code`, `file`, `sys`, `process_info`,
  `system_info`, and friends. Each returns typed Rust values, not raw
  Erlang terms.
- **Participate as a BEAM node.** Run a Rust-side node that joins a
  cluster, registers with EPMD, answers `gen_server` calls, serves
  file requests, and participates in `pg` / `global`.
- **Analyze source code.** Tree-sitter parsers for Erlang, Elixir,
  and Gleam; Core Erlang AST; EDoc and `-spec` parsers; a
  set-theoretic type lattice.
- **Work with OTP releases.** Parse and generate `.appup`, `relup`,
  release tarballs, and boot scripts.

## Quick start

Pick the crate for the job. For example, to decode Erlang's external
term format:

```toml
[dependencies]
erly-etf = "0.1"
```

```rust
use erly_etf::{decode_with_prefix, encode_with_prefix, Term};
use erly_symbols::Atom;

let original = Term::Tuple(vec![
    Term::Atom(Atom::known("ok")),
    Term::SmallInteger(42),
]);

let bytes = encode_with_prefix(&original);
let decoded = decode_with_prefix(&bytes).unwrap();

assert_eq!(decoded, original);
```

## How the toolbox is organized

Crates are layered. Lower layers depend only on `std` and each other;
higher layers add runtime choice (blocking, tokio) and composition.

- **Identity types** (`erly-symbols`). Atoms, pids, ports, references,
  node names. Every other crate uses these, so a `Pid` in `erly-etf` is
  the same `Pid` you pass to `erly-supervisor-blocking`.
- **Pure term algorithms** (`erly-term-hash`). OTP-exact `phash2` and
  legacy `phash` over a borrowed adapter, shared by wire terms and VMs
  without converting either representation.
- **Format parsers** (`erly-etf`, `erly-beam-format`, `erly-crashdump`,
  `erly-dets`, `erly-disk-log`, `erly-ets-snapshot`, `erly-mnesia`,
  `erly-cover`, `erly-fprof`, ...). Read bytes, return typed values.
  Sans-io: no sockets, no runtime, no threads.
- **Protocol codecs** (`erly-epmd`, `erly-erldist`, `erly-rpc`).
  State machines for the Erlang distribution protocol. Feed bytes in,
  get events out.
- **Runtime adapters** (`erly-erldist-blocking`, `erly-erldist-tokio`,
  `erly-rpc-blocking`, `erly-rpc-tokio`, TLS variants). Own the TCP
  connection and drive the codec for you. Blocking or tokio.
- **Capability clients** (`erly-supervisor` + `-blocking` + `-tokio`,
  `erly-pg` + siblings, `erly-code` + siblings, ...). Typed wrappers
  around OTP BIF families. The bare-name crate is the sans-io codec;
  the `-blocking` and `-tokio` siblings drive it over a connection.
- **Node participation** (`erly-node-blocking`, `erly-node-tokio`,
  `erly-anchor`, host crates). Run a Rust-side BEAM node, host OTP
  behaviours, or register cleanup-on-disconnect anchors.
- **Cluster introspection** (`erly-cluster`, `erly-cluster-fanout`,
  `erly-dist-pool`). Compose pool + strategy into multi-node fan-out.
- **Source analysis** (`erly-source`, `erly-erl-ast`, `erly-core-erlang`,
  `erly-spec`, `erly-types`, `erly-edoc`, ...). Parse and analyze
  Erlang, Elixir, and Gleam source.

## Design choices

- **Sans-io foundations.** Format parsers and protocol codecs take
  bytes in and give values out, with no socket or runtime. Your code
  drives the I/O. The same codec works under blocking I/O, tokio, or
  any custom transport.
- **Identity types defined once.** `Atom`, `Pid`, `Port`, `Ref`, and
  `NodeName` live in `erly-symbols`. No crate redefines them; types
  flow across layer boundaries without conversion.
- **Codec / client triplets.** Most BIF-wrapper families ship as three
  crates: a sans-io codec (bare name), a blocking client (`-blocking`),
  and an async client (`-tokio`). Pick the layer that matches your
  runtime.
- **Real fixtures and differential testing.** Format and protocol
  crates are tested against real OTP output, not just against their own
  models. Committed BEAM bytes, ETF captures, and dist recordings are
  the spine of the test suite.
- **Layered architecture enforced.** `cargo xtask check-layers` rejects
  layer violations at build time. Lower layers never depend on higher
  ones.

## Status

Pre-1.0. No backwards-compatibility commitments; APIs may change
between minor versions until a crate reaches 1.0. Every crate is
written against the OTP specification, but no correctness guarantees
are made for any particular use case.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT License ([LICENSE-MIT](LICENSE-MIT))

at your option.

erly implements specifications from [Erlang/OTP](https://www.erlang.org/),
which is licensed under the Apache License 2.0. We are grateful to the
OTP Team and the broader BEAM community for the documentation and source
that serve as the reference for every format, protocol, and behaviour in
this toolbox.

## For contributors

See `CONTRIBUTING.md` for dev environment setup, gates, commit
conventions, code style, and the documentation voice guide. The
internal design docs under `docs/` carry per-crate scope, performance
budgets, test strategy, and ADRs.

## See elsewhere for

`erly` is one piece of a larger landscape. For things outside its
scope:

- **Embedding Rust in Erlang or Elixir.** Use [rustler]. erly is the
  inverse direction: Rust code that talks to BEAM, not BEAM code that
  calls Rust.
- **A new BEAM-targeting language.** Use [Gleam]. erly serves languages
  that target the BEAM; it does not compete with them.
- **A Rust-built LSP for Erlang.** Use [ELP] (Erlang Language Platform).
  erly may produce LSP servers for its own analysers; it is not an LSP
  framework.
- **Static analysis for production Erlang or Elixir.** Use
  [Dialyzer] or [eqWAlizer]. erly provides primitives a static
  analyser can be built on; it is not itself an analyser.
- **In-cluster diagnostics from inside an Erlang shell.** Use the OTP
  `observer` application and [recon]. erly provides cluster-side
  introspection from outside the cluster, not from within it.

[rustler]: https://github.com/rusterlium/rustler
[Gleam]: https://gleam.run
[ELP]: https://github.com/WhatsApp/erlang-language-platform
[Dialyzer]: https://www.erlang.org/doc/man/dialyzer.html
[eqWAlizer]: https://github.com/WhatsApp/eqwalizer
[recon]: https://github.com/ferd/recon

# erly-file-host

**Status:** anticipated (near-term DREAM unblocker; see Placement
below). Pairs the existing `erly-file` codec with a *local* file-server
host -- the missing server-side half of OTP file I/O. Ships in two
runtime flavours, `erly-file-host-blocking` and `erly-file-host-tokio`,
per ADR 0031 / 0032; this doc covers the family.

**Layer:** 8 (host tier; depends on `erly-node-substrate` at layer 6 and
the matching Node at layer 7, per ADR 0031 + ADR 0034).

**Dependencies:** `erly-node-substrate` (the `NodeSubstrate` seam --
**this host is generic over the substrate, never bound to concrete
`erly-node`**; ADR 0034), `erly-file` (the codec sibling: typed
`FileInfo` / `PosixError` / reply shapes), `erly-symbols`
(`Pid` / `Atom`), `erly-etf` (`Term`). `std::fs` for the actual local
file access (this host *is* the file-system side; unlike the codec it
performs real OS I/O). The `-tokio` flavour adds `tokio` for the async
drive; the `-blocking` flavour does blocking `std::fs` calls on the
calling slot (acceptable at v0.x per the file/socket-I/O design note
below).

**Peer-OTP:** 26.0+ (the `file` / `prim_file` request shapes covered
have been stable across the supported range; pin exact request opcodes
against OTP source at build time).

## What this crate is

`erly-file` is **codec + `-blocking` client only**: it lets a Rust tool
*call out* to a remote BEAM node's `file` module (`file:read_file/1`,
`list_dir/1`, `read_file_info/1`). There is **no local file-server /
`prim_file` host** -- nothing that lets a Rust-side BEAM node *be* the
thing that answers `file:` / `prim_file:` requests against its own local
filesystem. That host does not exist anywhere in erly's roadmap, and it
is exactly what a BEAM VM needs to boot a real OTP application:
`application:load/1` reads the `.app` resource via `file:consult/1`,
which routes through `prim_file` / the `file_server_2` process. Without
a local file host, `ensure_all_started` dies immediately on a
`file:read_file` / `consult` of the `.app`.

`erly-file-host` is that missing half. It is the server-side counterpart
to `erly-file` the same way `erly-pg-host` is the server-side
counterpart to `erly-pg`: the codec encodes/decodes the wire shape; the
host *answers* the requests, backed by the local filesystem, and replies
on the node's behalf.

Per the erly-first leaf-primitive policy (file I/O is a generic
BEAM-world primitive a Rust tool builder building something that *isn't*
DREAM would also want: a deployment agent that serves files to a peer, a
test harness that fakes a file node), it belongs in erly. DREAM consumes
it with a thin VM-side wrapper that registers the `file:` / `prim_file:`
BIFs and the `file_server_2` process, lazy-loading `file.beam` /
`file_server.beam` from the code path.

## Scope

### In scope

- **Local `read_file` / `list_dir` / `read_file_info` host handlers** --
  the server side of the three BIFs `erly-file` already encodes, backed
  by `std::fs`, returning the `erly-file` typed reply shapes
  (`FileInfo`, `PosixError`, `Vec<u8>`, `Vec<String>`) re-encoded to the
  OTP wire form.
- **`file:consult/1` support path** -- the boot-critical operation:
  read a file and parse it as a sequence of Erlang terms. The host reads
  the bytes (`read_file`) and hands them back; term parsing is the
  consumer's (the parse uses `erly-erl-term` / the consumer's term
  reader). The host's job is the I/O + the OTP-faithful
  `{ok, [Term]} | {error, Reason}` shaping. (Whether `consult`'s term
  scan lives here or in the consumer is an Open question below.)
- **The `file_server_2` request protocol** -- the gen_server-style
  request envelopes a peer (or the local VM) sends to the registered
  `file_server_2` process: `{open, ...}`, `{read_file, Path}`,
  `{list_dir, Dir}`, `{read_file_info, Path}`, `{get_cwd}`,
  `{set_cwd, Dir}`, etc. The host registers a local pid under
  `file_server_2` (via the substrate's `register`), routes inbound
  gen_call envelopes to the matching handler, and replies via
  `reply_gen_call`. The exact request set is pinned against
  `kernel/src/file_server.erl` + `prim_file` at build time.
- **`prim_file` direct-call surface** -- the lower-level requests
  `prim_file` issues (the port/NIF-backed primitives `file` delegates
  to). Mapped onto the same `std::fs` handlers.
- **A `FileRoot` / sandbox-root configuration** -- the host serves a
  consumer-chosen root (the VM's working directory, a release lib dir).
  Path resolution is relative to it. (A correctness bound, not a
  security sandbox -- trust-model tier below.)
- **`FileHostError`** -- typed errors mirroring `erly-file`'s
  `PosixError` / `FileError` taxonomy on the *serving* side
  (the host maps `std::io::Error` kinds onto the OTP posix atom set,
  never stringifying).

### Out of scope

- **Write operations as a *blanket* permission** -- but unlike the
  read-only `erly-file` codec, the *host* path needs at least
  `write_file` / `make_dir` for a realistic boot (release dirs, log
  files). Write support is in-domain for the host but lands behind an
  explicit `FileHostConfig` opt-in (read-only is the default), since a
  host that writes to its own filesystem on peer request is a real
  capability that the consumer must enable deliberately. *Engineering
  note:* the codec sibling declares writes permanently out-of-domain
  (a remote *write* over dist is an incident risk); the host writes its
  *own* local filesystem, a different trust posture, so the asymmetry is
  by design.
- **Streaming / chunked file handles** (`file:open/2` + `file:read/2`'s
  server-side file-descriptor state machine) -- deferred-with-engineering-
  reason. The boot path (`consult` of `.app`, reading `.beam`) is
  whole-file; the handle state machine is a larger protocol. Trigger: a
  consumer that needs server-side `file:open`/`pread`/`pwrite`.
- **The VM-side BIF / process wiring** (out-of-domain): registering
  `file:` / `prim_file:` BIFs and lazy-loading `file.beam` /
  `file_server.beam` is DREAM's thin wrapper, not this crate. erly
  provides the host; the VM wires it to its dispatch table.
- **Salsa** (ADR 0003).

## Design notes

### Generic over `NodeSubstrate` (ADR 0034) -- non-negotiable

This host **must** be generic over `NodeSubstrate`, never bound to
concrete `erly-node`. It registers `file_server_2`, routes gen_call
envelopes, and replies entirely through the substrate's `register` /
`reply_gen_call` / `send` operations -- the same coarse surface every
host uses. A BYO-runtime (DREAM) that wants a local file server
implements `NodeSubstrate` once and gets this host for free, exactly
like the other host crates. See ADR 0034 and the de-risking-spike
sequencing.

### Blocking file I/O on the drive thread (a per-crate decision)

This is a fresh decision for this crate, not a citation to an
established erly stance. The `-blocking` flavour performs `std::fs`
calls synchronously on the thread the consumer drives the host from.
**This crate decides that a brief blocking `std::fs` read on the drive
thread is acceptable at v0.x:** the boot-path workload (a `.app`
consult, on-demand `.beam` reads) is whole-file and infrequent, the
host is single-threaded on the owning thread anyway (matching the
`NodeSubstrate` model), and a non-blocking file backend is a sizable
addition for a benefit the boot path does not yet need. The `-tokio`
flavour can offload to `spawn_blocking`, and an async / `io_uring`
backend is a future option behind a config knob -- both
deferred-with-trigger (a consumer whose profile makes drive-thread
file I/O a measurable problem). If that trigger fires, this decision is
the thing to revisit.

### erly-first, with a documented fallback

Per the erly-first policy, this host is the default home for the file
I/O server side. The documented fallback (if it proves heavier than a
consumer's near-term milestone can absorb) is a consumer-native file
subsystem migrated into erly later -- but the default is erly-first, and
this scope doc is the commitment.

## Placement

**Near-term DREAM unblocker.** Sequenced *ahead of* the broader Wave 8
host tier in the concurrency buildout, because it is on the critical
path for booting a real OTP application (`application:load` →
`file:consult` of the `.app`). It depends only on the `erly-file` codec
(shipped) and the `NodeSubstrate` seam (the Wave-5 prerequisite), so it
can land as soon as the seam does. Noted as a near-term unblocker in
`docs/design/02-roadmap.md` and `docs/process/concurrency-buildout-plan.md`.

## Performance budget

**Workload.** Boot-path file reads (one `.app` consult per application,
`.beam` reads on demand), occasional `list_dir` / `read_file_info`.
Realistic N: tens-to-hundreds per boot. **Budget:** "don't be
embarrassing" -- file I/O is dominated by the OS, not the host plumbing.
No benchmark earned at v0.1 (ADR 0015 deferred-with-trigger).

## Trust model

Host tier. The host serves a consumer-chosen `FileRoot`; path resolution
is relative to it. This is a **correctness bound** (don't read outside
the configured root by accident), **not** an adversarial sandbox -- erly
does not defend against a malicious peer crafting path-traversal
requests (that is the consumer's deployment-shape decision per the
trust-model discipline). Same-access caveat applies.

## Test strategy

- **Local-handler unit tests:** drive each request shape against a
  `tempfile`-backed root; assert the OTP-faithful reply term
  (`{ok, Binary}`, `{ok, [Filename]}`, `{ok, #file_info{}}`,
  `{error, PosixAtom}`), reusing `erly-file`'s decoders as the assertion
  oracle (encode on the host, decode with the codec, compare).
- **Substrate-driven integration:** register `file_server_2` on the
  spike's foreign-scheduler `NodeSubstrate` stub and on
  `erly-node-blocking`, send a `consult`-shaped gen_call, assert the
  reply -- the same host loop on both substrates (ADR 0034 spike shape).
- **Differential oracle (ADR 0008):** a real OTP peer issues
  `file_server_2` requests against the host; assert our replies match
  what a real OTP `file_server` returns for the same filesystem state.
  Deferred-with-engineering-reason until the "real-OTP-as-client"
  harness shape (`06-concurrency-direction.md`, host-crate tests) lands;
  the encode-then-decode round-trip against the `erly-file` codec pins
  the wire shape in the interim.

## Open questions

1. **Where `consult`'s term scan lives** -- in the host (returns
   `{ok, [Term]}`) or in the consumer (host returns bytes, consumer
   parses with `erly-erl-term`). The OTP-faithful boundary is that
   `file:consult` is in `file.erl`, layered over `prim_file` reads, so
   the term scan is arguably the consumer's; settle at build time.
2. **Write opt-in shape** -- a `FileHostConfig::read_only` flag vs a
   separate `FileHostWriter` capability type. Decide against the first
   consumer that needs writes.
3. **`-tokio` `spawn_blocking` offload** -- whether the async flavour
   offloads `std::fs` by default or only under a config knob. Deferred
   until a consumer profile makes slot-blocking measurable.

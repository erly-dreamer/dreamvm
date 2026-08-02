# erly-crashdump-encode

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; same-layer DAG above `erly-crashdump`
per ADR 0009, plus `erly-symbols`)

## What this crate is

The encoder half of the OTP `erl_crash.dump` text format: the inverse
of `erly-crashdump`'s reader. Input is a structured
`erly_crashdump::CrashDump` snapshot of VM state (header, atoms, loaded
modules, process table, port table, ETS tables, distribution, memory,
schedulers). Output is the exact OTP `erl_crash.dump` text so that
crash-dump viewers (`crashdump_viewer`, `observer`) and
`erly-crashdump` itself can read it back.

This crate is sans-io: it takes the structured data and emits a
`String`. It does **not** gather VM state. The caller (a real
BEAM-compatible VM such as a custom BEAM VM) constructs a `CrashDump` from its
live process table, ETS tables, ports, and memory counters at crash
time, then calls `encode` and writes the result to disk.

The forcing function is the BEAM-replacement requirement: a VM that
terminates abnormally must emit an `erl_crash.dump` so the standard
post-mortem tooling works. The reader (`erly-crashdump`) declined
writing as out-of-domain to keep its surface read-only; the writing
concern is real and lives here as a focused sibling, reusing the
reader's `CrashDump` data model so the two directions cannot drift.

Reference: the OTP emulator emits this format from
`~/github/erlang/otp/erts/emulator/beam/erl_crash_dump.c`
(`erl_crash_dump_v` -- the header and the `=memory`, `=loaded_modules`,
`=atoms`, `=end` frames), `.../break.c` (`=proc:<Pid>` and
`=mod:<Name>` bodies), `.../erl_db.c` + `.../erl_db_hash.c`
(`=ets:<Pid>` body), `.../io.c` (`=port:<Id>` body and the `State:`
flag set), `.../erl_alloc.c` (`=memory` key/value lines), and
`.../dist.c` (distribution sections). Where the format doc and the
source disagree, the source wins.

This crate's fidelity discipline is **round-trip against the reader**
(ADR 0008's spirit for a format crate without an OTP-side writer to
diff against): bytes produced by `encode` parse back through
`erly_crashdump::from_bytes` to a `CrashDump` carrying the same field
values. `crashdump_viewer`-parse of the output is the gold standard;
the committed proof is the reader round-trip, which exercises the exact
same per-section line grammar `crashdump_viewer` uses.

## Scope

A single crate exposing one entry point `encode` that renders a
`CrashDump` to OTP text, plus a `encode_binary_body` helper for the
`=binary:<HexAddr>` section payload shape.

### Public API

```text
/// Encode a `CrashDump` to the OTP `erl_crash.dump` text format.
/// Begins with `=erl_crash_dump:<version>` from the source dump and
/// ends with `=end` unless the source dump is flagged truncated. Never
/// panics; total over any `CrashDump`.
pub fn encode(dump: &erly_crashdump::CrashDump<'_>) -> String;

/// Encode raw bytes as a `=binary:<HexAddr>` section body line
/// (`<hex_size>:<base64>`), the shape `erly_crashdump`'s binary
/// decoder expects.
pub fn encode_binary_body(bytes: &[u8]) -> String;
```

The data model is `erly_crashdump`'s. This crate defines no new public
types; it consumes `CrashDump`, `ProcessEntry`, `PortEntry`,
`EtsTableEntry`, `MemoryInfo`, `LoadedModuleEntry`, `ProcessState`,
`PortState`, `PortFlag`, and `MfaArgsKind` from `erly-crashdump`, plus
the identity types `Pid`, `Port`, and `MonitorTarget` from
`erly-symbols`.

`CrashDump` -- and only `CrashDump` -- is re-exported at this crate's
root (`pub use erly_crashdump::CrashDump;`), because it is `encode`'s
argument type: a caller should not need a direct dependency on the
parser crate purely to spell the encoder's input. The rest stay where
they are defined; nothing in this crate's own signatures names them.

### Sections covered

The encoder renders the high-value summary sections a crashing VM
emits, in OTP's canonical order, with each section header and line
shape cited to OTP source:

- **`=erl_crash_dump:<version>`** header + `Slogan:` /
  `System version:` / `Taints:` / `Atoms:` / `Calling Thread:`
  (erl_crash_dump.c `erl_crash_dump_v`).
- **`=memory`** typed keys (`total`, `processes`, `processes_used`,
  `system`, `atom`, `atom_used`, `binary`, `code`, `ets`) + the
  `other` tail (erl_alloc.c).
- **`=proc:<Pid>`** body: `State:`, `Name:`, `Spawned as:`,
  `Last scheduled in for:`, `Current call:`, `Spawned by:`,
  `Message queue length:`, `Number of heap fragments:`,
  `Heap fragment data:`, `Last calls:`, `Link list:`, `Reductions:`,
  `Stack+heap:`, `OldHeap:`, `Heap unused:`, `OldHeap unused:`,
  `BinVHeap:`, `OldBinVHeap:`, `BinVHeap unused:`,
  `OldBinVHeap unused:`, `Memory:`, `Program counter:`,
  `Internal State:` (break.c).
- **`=port:<Id>`** body: `State:`, `Connected:`, `Links:`,
  `Task Flags:`, `Slot:`, `Monitors:`, `Suspended:`, `Registered as:`,
  `Input:`, `Output:`, `Queue:`, `Port Data:`, and the driver-name
  `Port controls <desc>:` line (io.c).
- **`=ets:<Pid>`** body: `Table:`, `Name:`, `Objects:`, `Words:`,
  `Type:`, `Protection:`, `Buckets:`, the `Chain Length *` stats,
  `Fixed:`, `Compressed:`, `Write Concurrency:`, `Read Concurrency:`
  (erl_db.c + erl_db_hash.c). `Words:` is rendered from
  `memory_bytes` in BEAM word units; non-word-aligned synthetic
  snapshots round up so the encoded value does not under-report
  memory.
- **`=scheduler:<N>`** body (erl_process_dump.c scheduler dump).
- **Distribution**: `=node:<Name>`, `=visible_node:<Name>`,
  `=hidden_node:<Name>`, `=not_connected:<Name>`, or the
  `=no_distribution` sentinel (dist.c).
- **`=loaded_modules`** `Current code:` / `Old code:` totals +
  per-module `=mod:<Name>` (break.c).
- **`=atoms`** one atom per line (erl_crash_dump.c).
  `atom.c::dump_atoms` routes each entry through `%T`, so the encoder
  mirrors `erl_printf_term.c::print_atom_name`: ASCII/Latin-1 names
  satisfying its lowercase-start and alphanumeric-or-underscore tail
  predicate stay bare; other names get surrounding single quotes.
  Quoted content escapes quote, backslash, newline, form feed, tab,
  carriage return, backspace, and vertical tab by name; other C0 and
  C1 controls use three-digit octal; remaining UTF-8 is emitted raw.
- **`=end`** termination sentinel, omitted for a truncated source dump.

### Identity formatting

Pids render as the OTP crashdump shape `<0.id.serial>` (node-id `0`
for the local node; the reader's `parse_pid` discards the leading
field) and ports as `#Port<0.id>`. This is deliberately **not** the
`erly-symbols` `Pid` / `Port` `Display`, which prints the node *atom*
(`<nonode@nohost.id.serial>`) and which the reader would reject.

## Out of scope

### Out of domain

- **Gathering VM state.** This crate serialises a `CrashDump`; it does
  not introspect a live VM. The host runtime builds the snapshot.
- **Reading crash dumps.** That is `erly-crashdump`'s domain. This is
  the write direction only.
- **The file-write edge.** Whole-file `std::fs::write` is a one-line
  caller concern. Per the same sans-io split the reader observes
  (ADR 0002), no `erly-crashdump-encode-blocking` / `-tokio` is
  warranted for a single non-streaming `write`; a `&CrashDump -> String`
  core is the deliverable. A streaming variant (writer that never
  materialises the whole string) is speculative ergonomics: no
  caller has a multi-GB crash dump that would pressure the single-
  string allocation.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **Term-decoded section emit** (`=proc_heap`, `=proc_messages`,
  `=proc_dictionary`, `=persistent_terms`, `=literals`, `=binary`).
  v0.1 emits the eagerly-parsed summary sections -- the set a crashing
  VM needs for `crashdump_viewer` to render a usable triage view. The
  term-text encoding (the `l`/`t`/`Mf`/`Yh`/`E` heap grammar) is its
  own focused chunk: it needs a `TermValue` / `HeapEntry` encoder that
  round-trips against the reader's `parse_heap_entry` /
  `parse_inline_term`, and the heap grammar itself is a multi-branch
  term-text format that warrants its own review pass.
  `encode_binary_body` ships now as the `=binary`
  payload primitive that the eventual heap-emit will build on.
  *Engineering reason:* the heap grammar is a substantial multi-
  section port (distinct from the summary sections, each with its
  own line shapes and escape rules); bundling it into v0.1 would
  muddy the summary-surface ready bar the same way a half-working
  text parser would. The round-trip discipline catches shape errors
  once the encoder exists; the cost is the focused work unit itself.
- **Allocator / dirty-scheduler / timer / fun sections.** The reader
  projects these; the encoder defers them.
  *Engineering reason:* the allocator section in particular is
  emulator-internal `(key, value)` text with no stable cross-VM
  shape to commit to; encoding it against one VM's allocator layout
  risks shipping a decoder that does not generalize (same shape as
  the `erly-net-kernel::nodes_info/0` opaque-field deferral).

## Definition of done for v0.1

- `encode` implemented; total over any `CrashDump`; never panics.
- `encode_binary_body` implemented for the `=binary` payload shape.
- Every emitted section header and line shape cited to OTP source in
  the encoder's doc comments.
- Round-trip tests: a constructed `CrashDump` (and the committed
  `erly-crashdump` real fixtures) encode, re-parse via
  `erly_crashdump::from_bytes`, and assert the re-parsed fields match
  the source (header, memory, process count + per-process fields, port
  fields, ETS fields, distribution shape, loaded modules, atoms,
  minimal dumps, optional-field edge cases, and binary payload bodies),
  except for documented textual canonicalizations such as ETS word
  rounding, no-flags port state, and missing ETS owner fallback.
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
  All gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the per-crate
  row in `02-roadmap.md` added.

## Trust model

Inputs are a `CrashDump` the caller constructs, not user-supplied
bytes. The encoder is total and infallible: it renders whatever the
snapshot carries. Field values that are themselves user-influenced
(slogan text, registered names) are emitted verbatim; the encoder does
not sanitise them, because the reader and `crashdump_viewer` tolerate
the same content the emulator would have written. Atom-table names are
the exception: they are identities rather than verbatim text fields,
so the encoder applies OTP's display quoting and escaping to preserve
their exact value without letting newlines or `=section`-shaped names
change the dump grammar.

## Performance budget

- Workload: per-crash-dump emit, once per VM termination. Cold path by
  definition -- the VM is already crashing. "Don't be embarrassing" is
  the bar: linear in the snapshot size, one preallocated `String` grown
  in place. Process call histories, link lists, and port PID lists stream
  directly into that output without temporary joined collections.
  Pid, port, process-state, and port-state formatting also writes
  directly into the destination buffer.
- No criterion bench earned at v0.1: the emit happens once, on the
  crash path, and is dominated by the disk write the caller does
  afterward.

## Test strategy

- **Round-trip (primary).** Construct a `CrashDump` covering each
  emitted section, `encode` it, parse the bytes back with
  `erly_crashdump::from_bytes`, and assert the re-parsed `CrashDump`
  carries the same field values. This is the fidelity proof: it
  exercises the exact per-section line grammar the reader (and
  `crashdump_viewer`) use, so a divergence from the OTP shape fails the
  test. Pid / port round-trip asserts on `id()` / `serial()` (the
  fields the textual format carries), since the crashdump format omits
  the node atom and creation.
- **Real-fixture round-trip.** Parse a committed `erly-crashdump`
  fixture, re-encode, re-parse, and assert the high-value summary
  fields survive the round-trip.
- **Edge-case round-trip.** Synthetic mutations cover minimal empty
  dumps, empty port state, optional ETS fields, scheduler records with
  blank optional fields, non-word-aligned ETS memory, and atom names
  spanning OTP's bare and quoted forms: `=section`-shaped and
  leading-quote names, embedded quotes and backslashes, every named
  control escape, three-digit C0/C1 octal, safe Latin-1 left bare, and
  quoted raw UTF-8. Each encoded spelling re-parses to the original
  atom identity. The same mutation set also covers
  `encode_binary_body` through the public `parse_binary` reader path
  (hex size, STANDARD base64). The edge cases assert the canonical form
  the reader can reconstruct when the text format cannot represent the
  source value byte-for-byte.

## Runtime stance

Sans-io per ADR 0002. Pure function over the reader's data model.
Std-only plus `erly-crashdump` (the shared `CrashDump` types),
`erly-symbols` (identity types), and `base64` (the `=binary` payload
encoding). No `unsafe`, no panics. Serde is opt-in via the `serde`
feature per ADR 0014 (off by default), pulling the matching feature on
`erly-crashdump` and `erly-symbols` so the borrowed projections
round-trip; the encoder itself adds no serde-derived types.

## Notes on design choices

- **Sibling crate, not a method on `erly-crashdump`.** The reader's
  scope doc declares "writing crash dumps" out-of-domain to keep its
  surface read-only. That stance is load-bearing and correct for the
  reader; the writing concern is real (a BEAM-replacement VM must emit
  dumps) and lands as a focused sibling that reuses the reader's data
  model. Same-layer DAG per ADR 0009. This keeps the reader narrow and
  makes drift between the two directions impossible: there is one
  `CrashDump` type, read one way and written the other.
- **Round-trip against the reader as the fidelity oracle.** OTP ships
  no `erl_crash.dump` *writer* to differential-test against -- the
  emulator's emit path is the only producer, and it cannot be driven
  on arbitrary synthetic state. The reader is the faithful caller of
  the OTP grammar (it tracks `crashdump_viewer.erl` line-for-line), so
  round-trip through it proves the encoder speaks the same grammar.
  `crashdump_viewer`-parse of the output is the stronger gold standard
  and is the manual-verification recipe; the committed automated proof
  is the reader round-trip.
- **OTP identity shapes, not erly Display.** The crashdump format
  prints `<0.id.serial>` / `#Port<0.id>` with a numeric local node-id,
  not the erly node-atom Display. Formatting the OTP shape directly is
  what makes the output parseable by the reader and by
  `crashdump_viewer`.
- **Summary sections first.** v0.1 emits exactly the sections a
  crashing VM needs for a usable triage view, matching the reader's
  eagerly-parsed tier. The lazy term-decoded sections (process heaps,
  mailboxes, dictionaries, literals) are deferred (see *Deferred*
  above), mirroring the reader's lazy split.

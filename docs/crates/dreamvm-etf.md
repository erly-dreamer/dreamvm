# dreamvm-etf

Layer: 5

## Purpose

`dreamvm-etf` implements Erlang External Term Format (ETF, version `131`)
encoding and decoding directly over [`dreamvm-core-heap`](dreamvm-core-heap.md)
and [`dreamvm-core-word`](dreamvm-core-word.md).

`erly-etf` owns generic wire tags and format constants, while `dreamvm-etf`
connects live `TurnRead` / `HeapMut` regions and detached `RawWord` slabs
directly to version-131 ETF byte streams without allocating an intermediate
AST.

## Public Contract

`dreamvm_etf::core_wire` (re-exported at the crate root) provides:

- `term_to_binary` and `term_to_binary_with_funs`: encode any BEAM term
  (small integers, big integers, IEEE-754 floats, UTF-8 atoms, tuples, proper
  and improper lists, flat and HAMT maps, heap/refc binaries, bitstrings, local
  and external pids/ports/references, external funs, and local closures via
  `CoreFunExportResolver`) into version-131 ETF bytes.
- `CoreTermToBinaryOpts` and `CoreMinorVersion`: support `{minor_version, 0..2}`,
  `deterministic` canonical map sorting, `compressed` / `{compressed, 0..9}`
  zlib framing (`tag 80` when compressed output is smaller than the raw body),
  and `local` (`LOCAL_EXT`, `tag 121`) lookup2 block hashing via
  `erly_symbols::term_hash::SelectedBlockHash`. A `local` body writes this VM's pids, ports and
  references with a `NIL` node and creation 0, and the decoder accepts that
  form only inside `LOCAL_EXT`. A local port's number (`generation << 32 |
  slot`) is the one `port_to_list/1` prints and the wire carries, and it orders
  ports as in OTP; the port's home scheduler is slot state in the port table,
  not part of the word, so a decoded port is the port it came from. A pid or
  port of this node above OTP's internal number limits is `badarg`, as in
  `dec_pid` and `dec_term`. A local reference travels as its OTP reference
  numbers (`dreamvm_core_word::local_ref_numbers`), and one of this node whose
  first number is `2^18` or more is `badarg`. A cold handle travels as the
  low 18 bits of its slot, the rest of its slot above its kind, and its
  bit-31-marked generation, so its first number varies per handle as an OTP
  magic reference's does.
- `CoreTermEncoder` and `CoreEncodeStep`: explicit GC-safe single-pass ETF
  workstack encoder backing both synchronous (`term_to_binary_with_funs`,
  `term_to_iovec_with_funs`) and cooperative chunked encoding (`step_chunk`,
  `sync_roots_to`, `sync_roots_from`, `finish`). Handles all minor versions
  (`0`, `1`, `2`), `deterministic` map sorting, `local` block hashing, zlib
  compression, wide references, cold handles, and `iovec` binary references
  without a pre-pass term walk.
- `binary_to_term_to_heap` and `binary_to_term_to_heap_with_opts`: decode
  version-131 ETF bytes directly onto a destination `HeapMut`, returning
  `CoreDecodedTerm { root, bytes_consumed }` for both plain `binary_to_term/1`
  and `{used}` offset reporting in `binary_to_term/2`. Both run
  `prepare_binary_to_term` (inflate, unwrap `LOCAL_EXT`, check `safe` atoms)
  and then decode; `decode_prepared_to_heap` reports the decode's work units,
  and `PreparedBinaryToTerm::finish` checks a term decoded in slices
  elsewhere.
- `CoreBinaryToTermOpts` and `CoreEtfErr`: enforce `safe` atom and node-table
  admission, `max_decompressed_bytes` zip-bomb protection during streaming zlib
  inflation, `LOCAL_EXT` digest verification against the receiving VM's seed,
  and typed `BadArg` / `SystemLimit` error classification.
- `external_size`: compute `erlang:external_size/1,2` byte widths using the
  same wire rules without materializing compressed payloads.

## Identity and Resource Rules

- Local pids, ports, and references project the owning VM's current node name
  and incarnation creation from `VmIdentity` (`EtfContext`); inbound identities
  classify as local only when both node name and creation match the active VM
  incarnation, keeping stale and foreign identities external.
- Bitstrings normalize unused trailing bits in the final byte per OTP
  `BIT_BINARY_EXT` rules, and empty `BIT_BINARY_EXT` inputs are rejected as
  malformed.

## Dependencies and Verification

`dreamvm-etf` depends on `dreamvm-core-word`, `dreamvm-core-heap`, `erly-etf`,
and `flate2`. It owns no scheduler, process table, or BIF continuation state;
`dreamvm-core-exec` invokes `core_wire` to execute `erlang:term_to_binary/1,2`,
`erlang:binary_to_term/1,2`, and `erlang:external_size/1,2`.

`tests/core_wire_otp_differential.rs` verifies byte-for-byte encoding, decoding,
compression, `LOCAL_EXT` hashing, `safe` rejection, `{used}` consumed-byte
reporting, deep container graphs, and zip-bomb bounds against the
`mise.toml`-pinned OTP `erl` oracle (`erts/emulator/beam/external.c`).

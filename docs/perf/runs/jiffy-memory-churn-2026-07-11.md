# jiffy encode/decode memory-churn: borrow-encode + Term-native decode (task #51)

Date: 2026-07-11. Lane JP. Target: the `jiffy_encdec` NIF-floor row
(`docs/perf/runs/nif-perf-floor-2026-07-10.md` B7), baseline **3.04x ins /
6.64x cyc** vs the real jiffy 2.0.1 C NIF -- over the 2.0x budget, with the
cyc-ratio at ~2.2x the ins-ratio flagging a MEMORY-bound gap (allocation /
copy churn, not instruction count). The meter: `scripts/perf-nif.sh` jiffy row
(200-record ~23 KB JSON document x 2000 encode+decode iters), OTP running the
real jiffy 2.0.1 beam + C NIF at `~/.cache/dream-nif-perf/jiffy_build`.

## Result

| metric (jiffy_encdec, +S1, boot-subtracted) | baseline | after  | delta |
|----------------------------------------------|----------|--------|-------|
| DREAM workload instructions                  | 21.842B  | 15.006B | **-31%** |
| ins ratio vs OTP jiffy 2.0.1                  | 3.04x    | **2.09x** | -0.95x |
| DREAM workload cycles                         | 10.663B  | 4.603B | **-57%** |
| cyc ratio vs OTP                              | 6.64x    | **2.81x** | -3.83x |
| DREAM IPC (ins/cyc)                           | 2.05     | **3.26** | up from stall |

Instructions is the determination (deterministic; the ratio was stable across
readings at REPEAT=8; OTP's cyc denominator is small and boot-sensitive, so the
cyc ratio reads noisier). **The memory-bound divergence the lane targeted is
substantially closed**: the cyc-ratio/ins-ratio dropped from 6.64/3.04 = 2.19
to 2.81/2.09 = 1.34, and DREAM's IPC rose from 2.05 to 3.26 -- the workload is
far less allocation-stalled. The residual is now mostly instruction-count plus
the irreducible per-node term allocation, dominated by two STRUCTURAL costs
(below), not churn.

End-to-end correctness: the `nif_perf:jiffy_encdec(200,2000)` differential
answer (`{iolist_size(Enc), Iters, crc32-fold}`) stays **byte-identical between
DREAM and the real jiffy 2.0.1** across every step (the perf-nif row is
answer-gated; a mismatch fails the row loud). All 100 `dreamvm-bif-jiffy`
tests -- including the `tests/oracle.rs` differential battery against jiffy
2.0.1 and `tests/decode_error_atoms.rs` -- stay green.

## Profile attribution

`perf record -g` on a DREAM-only harness looping the same 200-record document
(`crates/dreamvm-bif-jiffy/examples/jiffy_churn.rs`), isolating the jiffy BIF
from the VM boot / interpreter. Combined encode+decode run, cumulative shares.

### Before -- the churn the cyc-vs-ins gap was measuring

| path | self% | what |
|------|-------|------|
| `tagged::clone_boxed` (encode) | 14.4% | **encode deep-cloning the doc** |
| `tagged::boxed_alloc`          | 14.4% | boxed-cell allocation (clones + decode terms) |
| `tagged::into_owned` (encode)  | 8.5%  | `write_value` consuming the term |
| `JVal::deserialize` (decode)   | 8.4%  | building the intermediate AST tree |
| `jval_to_term` (decode)        | -     | the SECOND walk (AST -> DREAM term) |

Two findings:

- **Encode consumed (deep-cloned) the document.** `write_value` walked the term
  via `into_repr_owned()`; because the caller keeps the document alive across
  iterations, its refcount is `>= 2`, so extracting each boxed subterm
  *cloned* it. Encode-only, `into_owned` was **71% cumulative / `clone_boxed`
  40% self** -- serialisation, a read-only walk, was dominated by cloning the
  thing it was reading.
- **Decode built a full intermediate AST then walked it again.** Every JSON
  value became a `JVal` node (a `String` per number and per string) and then a
  second recursive pass (`jval_to_term`) rebuilt it as DREAM terms -- the exact
  double-tree the ETF lane had just removed for `term_to_binary`
  (`etf-term-native-codec-2026-07-10.md`, -33%). Plus `decode` copied the whole
  input binary into a fresh `Vec<u8>` before parsing.

### After

| path | before | after |
|------|--------|-------|
| `clone_boxed` / `into_owned` (encode) | 42% / 71% | **absent** (borrow walk) |
| `JVal` AST build + `jval_to_term`     | ~22%     | **absent on the hot path** (Term-native) |
| `boxed_alloc` (decode term build)     | -        | 21.6% self (the irreducible floor) |
| serde_json dispatch + arbitrary_precision number token | - | ~10-12% |

## Levers (each measured on the perf-nif meter)

1. **Encode by borrow, not consume** (`encode.rs`). The `Encoder` walks
   `&Term` via `ReprView` and never takes ownership: `write_value(&Term)`,
   cons spines and object bodies streamed straight to the output buffer (no
   intermediate `Vec<Term>` / `Vec<(Term,Term)>`), integers formatted with
   `itoa` (no `fmt`/`String`), a preallocated output buffer, and a bulk-copy
   escape scan. Removes the entire `clone_boxed` / `into_owned` cost.
2. **Decode straight to `Term`** (`decode.rs`). For the default option set
   (`jiffy:decode/1` -- what the meter runs) a `DefaultTerm: Deserialize`
   visitor builds DREAM terms directly from the serde parse events: no `JVal`
   tree, no per-number `String` (numbers resolve to immediates inline), and a
   `StreamDeserializer` still yields the `byte_offset` for the trailer split.
   The option-bearing shapes (`return_maps` / `dedupe_keys` / `null_term`) and
   **every error** fall back to the proven `JVal` AST path, which re-derives
   jiffy's byte-exact `{Pos, Atom}` taxonomy -- the fast path fails (defers) on
   exactly the inputs the AST would reject, so error semantics are unchanged.
   A single-binary decode input is borrowed (no 23 KB copy per iteration).
   - Increments 1+2 together: ins 21.842B -> 15.847B (3.04x -> 2.20x); cyc
     10.663B -> ~4.7B.
3. **`Term::tuple2` / `Term::tuple1`** for the EJSON `{K,V}` members and the
   `{[...]}` wrapper (the two new `tuple1` / existing `tuple2` inline
   constructors in `dreamvm-term`, no transient `Vec<Term>` per node): ins
   15.847B -> 15.544B -> 15.006B.
4. **Fused encode string writer** (`write_json_string`): one pass over the
   binary that bulk-copies verbatim runs, escapes ASCII specials inline and
   validates non-ASCII scalars as met -- dropping the separate `str::from_utf8`
   validation pass. (Folded into the step-3 measurement.)

## Residual attribution -- STRUCTURAL, and a shared seam

The remaining 2.09x is two costs neither of which is churn:

1. **`tagged::boxed_alloc` (21.6% self + ~6% `malloc`/`free`/`realloc`).**
   DREAM allocates one heap box PER decoded term node (each binary, tuple, cons
   cell). OTP's C NIF builds the identical term shape on the process bump-heap
   with no per-node `malloc` -- that is the entire remaining cyc gap. This is
   the **same "genuine DREAM-term-build floor" the ETF lane hit**, and it is a
   **SHARED SEAM**: `boxed_alloc` is on the hot path of ETF decode, message
   copy, `binary_to_term`, and every term-constructing BIF. A bump/arena decode
   heap (a `dreamvm-term` model change) would move all of those rows at once --
   flagged for a term-model lane, out of this lane's scope. **Breakthrough
   watch: this is the biggest cross-row lever left in the term surface.**
2. **serde_json dispatch + `arbitrary_precision` (~10-12%).** jiffy needs
   `arbitrary_precision` for bignum exactness, which routes every JSON number
   through the `$serde_json::private::Number` map-token machinery (a key
   deserialize + string compare + value deserialize per number) instead of a
   direct integer parse. Replacing serde_json with a hand-written Term-native
   JSON parser (mirroring the `decode_scan` state machine that already exists
   for the error path) would cut both the serde dispatch and the token dance --
   a larger rewrite with real risk to the byte-exact error taxonomy, flagged as
   a follow-up.

## Correctness bar

- All `dreamvm-bif-jiffy` suites green: 92 unit + `tests/oracle.rs` (the jiffy
  2.0.1 differential battery) + `tests/decode_error_atoms.rs` (6, the
  `{Pos, Atom}` taxonomy). No oracle bytes changed.
- The documented representation freedom is preserved: DREAM's `encode` returns
  a flattened binary where jiffy returns iodata -- both valid iodata, the
  perf-nif answer folds through `crc32`/`iolist_size` so the differential is
  invariant.
- Duplicate-key order, `return_maps`, `dedupe_keys`, `use_nil`/`null_term`,
  `return_trailer`, `invalid_trailing_data`, `{range, _}`, `uescape`, `pretty`,
  `escape_forward_slashes`, `force_utf8` all covered by the unchanged suites and
  routed through the (unchanged) AST fallback.
- `just gate` (fmt + clippy --workspace --all-targets + check-layers + fixture
  provenance + trace-oracle): green. `cargo test --workspace --no-run`: green.

## Follow-ups (leads, not this lane)

1. **Bump/arena decode heap** -- the `boxed_alloc` shared seam. A term-model
   lane; moves jiffy, ETF, message-copy and every term-build row.
2. **Hand-written Term-native JSON parser** -- retire serde_json for
   `jiffy:decode`, folding the `decode_scan` state machine into the happy path
   to erase the serde dispatch + `arbitrary_precision` number-token overhead.
3. **Fast decode for `return_maps`** -- the second-most-common real-world jiffy
   shape still takes the AST fallback; a `MapTerm` visitor (mirror of
   `DefaultTerm`) would give it the same win.

# binary u64 bit-field fast path

- **Lever**: extract/construct a `<=64`-bit binary integer field through a
  `u64` register instead of a per-bit `num_bigint::BigInt` accumulator.
- **Branch**: `perf/binary-u64-fastpath` -- landed on branch, ready to merge.
- **Status**: landed (on branch)
- **Current state**: `dreamvm-term`
  - Extract: `match_context::BinaryMatchContext::get_integer` now dispatches on
    width -- `get_integer_u64` (the fast `u64` path) for `1..=64` bits,
    `get_integer_bigint` (the packed arbitrary-precision path) for wider
    fields. The `u64` path gathers the touched bytes big-endian into a `u128`
    then shifts+masks (`read_big_endian_u64`), or accumulates whole bytes
    little-endian (`read_little_endian_u64`); sign extension and the
    small-vs-bignum normalisation are pure integer arithmetic.
  - Construct: `binary_builder::BinaryBuilder::push_integer` fast-paths an
    `i64` value into a `<=64`-bit field (`push_u64_big` / `push_u64_little`):
    the low `num_bits` of the value's two's complement are `(v as u64) & mask`,
    so the modular reduction and per-bit push collapse to a `u64` mask plus
    byte pushes. A bignum value (rare in a `<=64`-bit field) or a wider field
    falls through to `push_integer_bigint` (the retained reference).
  - Adjacent match readers now reuse the same `u64` kernel: `get_float` reads
    its 16/32/64-bit IEEE payload without BigInt, `match_eq` compares `<=64`-bit
    literals as `u64` magnitudes, and unaligned `match_bytes` compares 64-bit
    chunks as `u64`. Wider integer fields pack canonical bytes and construct
    one BigInt instead of shifting and combining one BigInt per source bit.
- **Hypothesis**: `<<X:8/16/32/64>>`-shaped fields dominate protocol parsing,
  ETF, and distribution, and each formerly cost one heap allocation + one
  bignum op PER BIT. A `u64` register removes all of it for the common case.
  This is a reduction-density / allocator-pressure lever on binary-heavy code
  (decode_packet, HTTP, ETF, dist wire), not on fib/sieve (immediate `i61`s).
- **Sub-chunks**:
  - S: extract `u64` readers + width dispatch. Done.
  - S: construct `u64` pushers + `i64` fast-path gate. Done.
  - S: exhaustive fast-vs-reference property tests (both crates). Done.
  - S: real `.beam` fixture `bs_u64_fastpath` (1..64 sweep) vs live OTP. Done.
  - S: `binary_bitfield` criterion bench (fast vs reference). Done.
  - S: packed arbitrary-precision extraction and wide independent properties.
    Done.
- **Attribution target**: `dreamvm-term/benches/binary_bitfield.rs` --
  extract+construct at widths 8/16/32/64, aligned + unaligned, fast public
  entry point vs a benchmark-local reproduction of the former BigInt kernel.
  Wide 72/256/1024-bit rows compare packed extraction with the same former
  algorithm. A microbench (not the app-latency rig): field accumulation is the
  isolated variable.
- **Risks**: correctness only -- the result must be byte-identical to the
  BigInt path, which is the BEAM-compat-verified oracle. Covered by (1) an
  exhaustive in-crate property sweep asserting `fast == reference` over offset
  0..16 x width 1..=64 x signed/unsigned x big/little on sign-bit / all-ones /
  alternating / mixed payloads (`bit_field_extract_matches_reference`,
  `bit_field_construct_matches_reference`), (2) the `bs_u64_fastpath` real
  `.beam` fixture pinned against OTP 29.0.1 across the same width sweep
  including the unsigned-64 bignum boundary, and (3) the pre-existing
  `bin_match` / `bin_construct` / `bin_match_bits` / `bs_float_match`
  differential oracle, unchanged and green.
- **Dependencies / sequencing**: none. Independent of the JIT and scheduler
  arcs. Wider fields use the same canonical byte packing a future refc-binary
  or `Term`-native ETF codec can supply directly.
- **Safe/unsafe**: fully safe Rust. No `unsafe`, no feature gate, no ADR-0009
  trigger. The `u64` path is the default and only production path for
  `<=64`-bit fields; wider fields use one safe packed byte buffer only when
  their source is not already an aligned byte slice.
- **Result** (2026-07-02, in-lane run on the shared box -- indicative, not a
  quiet-box gate; the orchestrator runs the final quiet A/B):

  Extract, fast `u64` vs BigInt reference (median):

  | width | aligned fast | aligned bigint |  x  | unaligned fast | unaligned bigint |  x  |
  |------:|-------------:|---------------:|:---:|---------------:|-----------------:|:---:|
  |     8 |      5.7 ns  |       107 ns   | 19x |        6.5 ns  |         142 ns   | 22x |
  |    16 |      6.3 ns  |       240 ns   | 38x |        7.3 ns  |         271 ns   | 37x |
  |    32 |      7.8 ns  |       522 ns   | 67x |        8.7 ns  |         547 ns   | 63x |
  |    64 |     23.7 ns  |      1134 ns   | 48x |       25.7 ns  |        1190 ns   | 46x |

  Construct, fast `u64` vs BigInt reference (median):

  | width | aligned fast | aligned bigint |  x  | unaligned fast | unaligned bigint |  x  |
  |------:|-------------:|---------------:|:---:|---------------:|-----------------:|:---:|
  |     8 |     38.7 ns  |       85 ns    | 2.2x|       57.2 ns  |         118 ns   | 2.1x|
  |    16 |     37.5 ns  |       97 ns    | 2.6x|       65.6 ns  |         127 ns   | 1.9x|
  |    32 |     38.9 ns  |      114 ns    | 2.9x|       82.6 ns  |         143 ns   | 1.7x|
  |    64 |     45.3 ns  |      164 ns    | 3.6x|      114.6 ns  |         208 ns   | 1.8x|

  Verdict: land. Extraction is a 19-67x kernel win with no correctness change
  (the field-accumulation cost was ~all of it -- extract has no per-op alloc
  envelope beyond the `Term`). Construction shows a smaller 1.7-3.6x because
  the bench's per-op `BinaryBuilder` alloc + `finish()` term construction is
  fixed overhead paid by BOTH arms; a real multi-segment `<<A,B,C,...>>`
  amortises that envelope, so the accumulation win is a larger share there than
  this single-segment microbench shows.

  A 2026-07-30 quick follow-up on the shared box compares packed wide
  extraction with the benchmark-local former bitwise algorithm:

  | width | aligned packed | aligned former | unaligned packed | unaligned former |
  |------:|---------------:|---------------:|-----------------:|-----------------:|
  |    72 |        43.9 ns |        1.32 us |          66.1 ns |          1.27 us |
  |   256 |        39.7 ns |        4.55 us |         135.2 ns |          4.55 us |
  |  1024 |        63.9 ns |       18.13 us |         422.7 ns |         18.06 us |

  These are indicative kernel rows, not a quiet-host acceptance gate.

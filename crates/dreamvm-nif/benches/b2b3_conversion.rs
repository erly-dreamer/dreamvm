// B2/B3 conversion regression net (NIF-2): the typed `FromTerm`/`IntoTerm`
// boundary of `dreamvm-nif`.
//
// This is TWO things in one bench binary:
//
//   1. A STANDING ALLOCATION-COUNT REGRESSION NET (the load-bearing half). A
//      counting global allocator (stats_alloc) wraps `System` and tallies heap
//      allocation events (allocs + reallocs). `alloc_asserts()` measures the
//      allocation delta around a SINGLE conversion call and asserts:
//        - the zero-copy borrowing set (`&[u8]`, `&str`) and the scalar decodes
//          (`u64`/`i64`/`bool`/`f64` off an immediate) allocate EXACTLY ZERO --
//          the NIF-2 invariant that a borrow aliases the term's backing;
//        - the owned decodes (`Vec<u8>`, `String`) allocate EXACTLY ONE (the
//          single owning copy), no hidden second buffer;
//        - flat empty iodata allocates no traversal stack, while shallow
//          nesting allocates one deferred-tail stack;
//        - the encodes hold a FIXED, pinned count (a regression net, not a perf
//          claim: an intentional term-model change re-pins them, an accidental
//          extra allocation trips them).
//      The asserts run BEFORE criterion, single-threaded, so the global counter
//      sees only the measured call.
//
//   2. A THROUGHPUT REPORT (criterion): decode/encode wall-time for the same
//      paths, so a regression in the conversion cost (not just its alloc count)
//      is visible run-to-run.
//
// The counting allocator is a `#[global_allocator]` in THIS bench binary only;
// `cargo bench` builds it, no library or non-bench build links it (ADR: the
// harness allocator must not leak into non-bench builds).
//
// Run:  cargo bench -p dreamvm-nif --bench b2b3_conversion
//       (the alloc asserts also run then; `--no-run` only compiles.)

#![allow(missing_docs)]

#[cfg(feature = "term-heap-kernel-migration")]
fn main() {}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn main() {
    legacy::run();
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
mod legacy {
    use std::alloc::System;
    use std::hint::black_box;

    use criterion::{Criterion, Throughput};
    use dreamvm_nif::{Bytes, Decode, DecodeRef, EncodeExt, IoData, TermRef};
    use dreamvm_term::Term;
    use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

    // --- counting global allocator (bench-binary-only, no `unsafe` here) --------
    //
    // stats_alloc wraps `System` and tallies allocation events; the `GlobalAlloc`
    // impl lives in that crate, so `dreamvm-nif` keeps `unsafe_code = "forbid"`.
    #[global_allocator]
    static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

    /// Count the heap allocation events (allocs + reallocs) that happen while `f`
    /// runs. `f`'s result is returned so it stays alive across the measurement (its
    /// eventual drop -- a free -- is not an allocation event).
    #[inline(never)]
    fn count_allocs<R>(f: impl FnOnce() -> R) -> (u64, R) {
        let region = Region::new(GLOBAL);
        let r = f();
        let ch = region.change();
        ((ch.allocations + ch.reallocations) as u64, r)
    }

    // --- fixture terms ---------------------------------------------------------

    const STR_INPUT: &str = "the quick brown fox jumps over the lazy dog";

    fn bin_term() -> Term {
        Term::binary(vec![0xABu8; 256])
    }
    fn str_term() -> Term {
        Term::binary(STR_INPUT.as_bytes().to_vec())
    }
    fn int_term() -> Term {
        Term::int(1_000_000)
    }
    fn bool_term() -> Term {
        true.to_term()
    }
    fn float_term() -> Term {
        Term::float(12_345.5)
    }
    fn shallow_nested_empty_iodata() -> Term {
        let inner = Term::cons(Term::nil(), Term::nil());
        Term::cons(inner, Term::nil())
    }

    // --- the allocation-count regression net -----------------------------------

    fn alloc_asserts() {
        // Warm up: arena / cons-pool / any one-cell lazy init on this thread must
        // happen OUTSIDE the measured regions. Build every input term and run every
        // conversion once, discarding the counts.
        {
            let b = bin_term();
            let s = str_term();
            let i = int_term();
            let bl = bool_term();
            let fl = float_term();
            let empty_iodata = Term::nil();
            let nested_iodata = shallow_nested_empty_iodata();
            black_box(<&[u8]>::decode_ref(TermRef::new(&b)).unwrap());
            black_box(<&str>::decode_ref(TermRef::new(&s)).unwrap());
            black_box(Bytes::decode(TermRef::new(&b)).unwrap());
            black_box(String::decode(TermRef::new(&s)).unwrap());
            black_box(u64::decode(TermRef::new(&i)).unwrap());
            black_box(i64::decode(TermRef::new(&i)).unwrap());
            black_box(bool::decode(TermRef::new(&bl)).unwrap());
            black_box(f64::decode(TermRef::new(&fl)).unwrap());
            black_box(IoData::decode(TermRef::new(&empty_iodata)).unwrap());
            black_box(IoData::decode(TermRef::new(&nested_iodata)).unwrap());
            black_box(Bytes::from(vec![1u8, 2, 3]).to_term());
            black_box(Bytes::from(vec![1u8, 2, 3]).into_term());
            black_box(1_234_567_i64.to_term());
            black_box("abc".to_owned().to_term());
            black_box("abc".to_owned().into_term());
        }

        // --- borrow decodes: the zero-copy invariant (EXACTLY ZERO allocs) ---
        let b = bin_term();
        let (n, v) = count_allocs(|| <&[u8]>::decode_ref(TermRef::new(&b)).unwrap());
        assert_eq!(n, 0, "decode &[u8] must be zero-copy (0 allocs), got {n}");
        black_box(v);

        let s = str_term();
        let (n, v) = count_allocs(|| <&str>::decode_ref(TermRef::new(&s)).unwrap());
        assert_eq!(n, 0, "decode &str must be zero-copy (0 allocs), got {n}");
        black_box(v);

        // --- scalar decodes off immediates: also zero ---
        let i = int_term();
        let (n, _) = count_allocs(|| u64::decode(TermRef::new(&i)).unwrap());
        assert_eq!(n, 0, "decode u64 off a smallint must be 0 allocs, got {n}");
        let (n, _) = count_allocs(|| i64::decode(TermRef::new(&i)).unwrap());
        assert_eq!(n, 0, "decode i64 off a smallint must be 0 allocs, got {n}");
        let bl = bool_term();
        let (n, _) = count_allocs(|| bool::decode(TermRef::new(&bl)).unwrap());
        assert_eq!(
            n, 0,
            "decode bool must be 0 allocs (content compare), got {n}"
        );
        let fl = float_term();
        let (n, _) = count_allocs(|| f64::decode(TermRef::new(&fl)).unwrap());
        assert_eq!(n, 0, "decode f64 must be 0 allocs, got {n}");

        // --- owned decodes: exactly one owning copy, no hidden second buffer ---
        // (a binary now decodes OWNED as `Bytes`, not `Vec<u8>` -- `Vec<u8>` is the
        // list container; `Bytes` is the owned byte-buffer newtype.)
        let (n, v) = count_allocs(|| Bytes::decode(TermRef::new(&b)).unwrap());
        assert_eq!(
            n, 1,
            "decode Bytes must be exactly 1 alloc (the copy), got {n}"
        );
        black_box(v);
        let (n, v) = count_allocs(|| String::decode(TermRef::new(&s)).unwrap());
        assert_eq!(
            n, 1,
            "decode String must be exactly 1 alloc (the copy), got {n}"
        );
        black_box(v);

        // --- iodata traversal scratch: flat needs none; nesting pays once ---
        // The output is empty in both fixtures, isolating traversal scratch from
        // the flattened byte buffer's own necessary allocation.
        let empty_iodata = Term::nil();
        let (n, v) = count_allocs(|| IoData::decode(TermRef::new(&empty_iodata)).unwrap());
        assert_eq!(
            n, 0,
            "decode flat empty iodata must not allocate traversal scratch, got {n}"
        );
        black_box(v);

        let nested_iodata = shallow_nested_empty_iodata();
        let (n, v) = count_allocs(|| IoData::decode(TermRef::new(&nested_iodata)).unwrap());
        assert_eq!(
            n, 1,
            "shallow nested iodata must allocate one deferred-tail stack, got {n}"
        );
        black_box(v);

        // --- encodes: FIXED pinned counts (regression net, not a perf claim) ---
        // An immediate integer encodes with no heap term at all.
        let (n, v) = count_allocs(|| 9_876_i64.to_term());
        assert_eq!(
            n, 0,
            "encode i64 (immediate smallint) must be 0 allocs, got {n}"
        );
        black_box(v);
        // Encoding an owned `Bytes` builds a heap (arc) binary term. The `&self`
        // path CLONES the buffer first; the by-value `into_term` MOVES it -- the
        // encode-legibility win, asserted as a STRICTLY smaller alloc count (the
        // elided clone), plus each side pinned to the current term model.
        // The owning buffers are built OUTSIDE the measured region so the count
        // reflects the ENCODE alone. `&self` clones the buffer; the by-value
        // `into_term` moves it -- a strictly smaller count (the elided clone).
        let payload = vec![0u8; 256];
        let bytes_ref = Bytes::from(payload.clone());
        let (n_ref, v) = count_allocs(|| bytes_ref.to_term());
        assert_eq!(
            n_ref, ENCODE_BYTES_ALLOCS,
            "encode Bytes (&self) alloc count drifted: got {n_ref}"
        );
        black_box(v);
        let bytes_owned = Bytes::from(payload.clone());
        let (n_owned, v) = count_allocs(|| bytes_owned.into_term());
        assert_eq!(
            n_owned, ENCODE_BYTES_OWNED_ALLOCS,
            "encode Bytes (owned move) alloc count drifted: got {n_owned}"
        );
        assert!(
            n_owned < n_ref,
            "the owned encode handoff must elide the &self clone: owned {n_owned} < ref {n_ref}"
        );
        black_box(v);

        // String encode is unchanged (a UTF-8 binary); its owned handoff likewise
        // moves via `into_bytes`.
        let s_ref = STR_INPUT.to_owned();
        let (n, v) = count_allocs(|| s_ref.to_term());
        assert_eq!(
            n, ENCODE_STR_ALLOCS,
            "encode String alloc count drifted: got {n}"
        );
        black_box(v);
        let s_owned = STR_INPUT.to_owned();
        let (n_owned, v) = count_allocs(|| s_owned.into_term());
        assert!(
            n_owned < n,
            "String owned encode must elide the &self copy: owned {n_owned} < ref {n}"
        );
        black_box(v);

        eprintln!("b2b3 alloc regression net: OK");
    }

    /// Pinned encode allocation counts for the current term model (`Term::binary`
    /// = `Vec<u8>` -> `Arc<[u8]>` plus the boxed-term cell). Verified by the
    /// warmed measurement in [`alloc_asserts`]; re-pin ONLY on an intentional
    /// term-construction change.
    const ENCODE_BYTES_ALLOCS: u64 = 3; // `&self` clone (1) + `Vec<u8>` -> `Arc<[u8]>` copy (1) + boxed cell (1)
    const ENCODE_BYTES_OWNED_ALLOCS: u64 = 2; // owned move: no clone -- `Arc<[u8]>` copy (1) + boxed cell (1)
    const ENCODE_STR_ALLOCS: u64 = 3; // `&str` -> owned `Vec<u8>` (1) + `Arc<[u8]>` copy (1) + boxed cell (1)

    // --- criterion throughput report -------------------------------------------

    fn bench_decode(c: &mut Criterion) {
        let b = bin_term();
        let s = str_term();
        let i = int_term();

        let mut g = c.benchmark_group("b2b3_decode");
        g.throughput(Throughput::Elements(1));
        g.bench_function("borrow_bytes", |bch| {
            bch.iter(|| black_box(<&[u8]>::decode_ref(TermRef::new(black_box(&b))).unwrap()))
        });
        g.bench_function("borrow_str", |bch| {
            bch.iter(|| black_box(<&str>::decode_ref(TermRef::new(black_box(&s))).unwrap()))
        });
        g.bench_function("owned_bytes", |bch| {
            bch.iter(|| black_box(Bytes::decode(TermRef::new(black_box(&b))).unwrap()))
        });
        g.bench_function("owned_string", |bch| {
            bch.iter(|| black_box(String::decode(TermRef::new(black_box(&s))).unwrap()))
        });
        g.bench_function("scalar_u64", |bch| {
            bch.iter(|| black_box(u64::decode(TermRef::new(black_box(&i))).unwrap()))
        });
        g.finish();
    }

    fn bench_encode(c: &mut Criterion) {
        let payload = vec![0u8; 256];

        let mut g = c.benchmark_group("b2b3_encode");
        g.throughput(Throughput::Elements(1));
        g.bench_function("int_immediate", |bch| {
            bch.iter(|| black_box(black_box(9_876_i64).to_term()))
        });
        g.bench_function("bytes_arc", |bch| {
            bch.iter(|| black_box(Bytes::from(black_box(payload.clone())).to_term()))
        });
        g.bench_function("bytes_arc_owned_move", |bch| {
            bch.iter(|| black_box(Bytes::from(black_box(payload.clone())).into_term()))
        });
        g.finish();
    }

    pub(super) fn run() {
        // The regression net runs first, single-threaded, so the global counter
        // attributes allocations to the measured call alone. A drift panics here.
        alloc_asserts();

        let mut c = Criterion::default().configure_from_args();
        bench_decode(&mut c);
        bench_encode(&mut c);
        c.final_summary();
    }
}

// Task #59 feasibility probe: the term-build ARENA ceiling.
//
// Measures the instruction cost of BUILDING a representative boxed-heavy term
// tree two ways, to adjudicate the #59 fork (pool/recycler vs bump-build arena):
//
//   mode `a` (RC): the current shipped path -- one `Rc<Boxed>` (`boxed_alloc`)
//     per boxed node (tuple, binary), through the REAL `Term` constructors under
//     `--features unsafe-arena`. This is the production per-node malloc the four
//     #59 profiles attribute (`boxed_alloc` 21.6% self in jiffy decode).
//
//   mode `b` (BUMP): OTP's `HAlloc`/`erts_produce_heap` model -- boxed payloads
//     built as flat WORD ARRAYS bump-allocated into a single `Vec<u64>` process
//     heap (a tuple = 1 bump of `arity + 1` words; a binary = a 2-word ProcBin
//     header + the shared byte `Arc`). No per-node `Rc`, no per-node malloc; the
//     whole heap is reclaimed by one `Vec::clear` (the bulk-discard a real arena
//     does at GC / decode completion). This is the CEILING of the "arena holds
//     boxes" regime change (design fork option B).
//
// Both modes build the identical logical tree and fold a checksum so the build
// is not dead-code-eliminated, include the matching FREE each iteration (mode a:
// drop the `Vec<Term>`; mode b: clear the bump heap + drop the byte `Arc`s), and
// pay the byte `Arc` identically so the delta isolates the OUTER boxed-node cost
// the arena would eliminate -- not the payload bytes (#58b's separate seam).
//
// Verdict metric is `instructions:u`, interleaved A/B (see the run doc). Build:
//   cargo build --release --example term_build_arena_probe --features unsafe-arena
// Run (boot cost is negligible -- the example does nothing but build/free):
//   perf stat -e instructions:u -- .../term_build_arena_probe a 20000
//   perf stat -e instructions:u -- .../term_build_arena_probe b 20000

#![allow(missing_docs)]

use std::hint::black_box;
use std::sync::Arc;

use dreamvm_term::Term;

// A jiffy-ish document: 200 "records", each a tuple of short-binary keys and
// integer / short-binary values plus one nested 3-tuple -- the boxed-heavy shape
// jiffy decode / gen_server envelopes / BIF results produce. Deliberately NO
// top-level cons spine (cons already bumps into the young Region in production;
// the fork is about BOXED nodes), so both modes hold the 200 roots in a plain
// `Vec` and we compare only the boxed-node allocation.
const RECORDS: usize = 200;
const KEY: &[u8] = b"name"; // 4-byte key, the common jiffy string-key length
const VAL: &[u8] = b"value00"; // 7-byte value

// ---- mode a: the real Rc<Boxed> path (production, --features unsafe-arena) ----

fn build_record_rc(i: i64) -> Term {
    // {<<"name">>, i, <<"value00">>, {i, i+1, i+2}, i*2}
    let inner = Term::tuple(vec![Term::int(i), Term::int(i + 1), Term::int(i + 2)]);
    Term::tuple(vec![
        Term::binary(KEY.to_vec()),
        Term::int(i),
        Term::binary(VAL.to_vec()),
        inner,
        Term::int(i * 2),
    ])
}

fn run_rc(iters: usize) -> u64 {
    let mut checksum: u64 = 0;
    for _ in 0..iters {
        let mut doc: Vec<Term> = Vec::with_capacity(RECORDS);
        for i in 0..RECORDS {
            doc.push(build_record_rc(i as i64));
        }
        // Fold a checksum off the built structure (tuple arities) so the build
        // is observed; then drop `doc` -> frees every Rc<Boxed> (the matching
        // free the churn actually pays).
        for t in &doc {
            checksum = checksum.wrapping_add(tuple_arity(t) as u64);
        }
        black_box(&doc);
        drop(doc);
    }
    checksum
}

fn tuple_arity(t: &Term) -> usize {
    use dreamvm_term::ReprView;
    match t.view() {
        ReprView::Tuple(elems) => elems.len(),
        _ => 0,
    }
}

// ---- mode b: OTP HAlloc bump-word-array model ----------------------------------
//
// A minimal flat-word heap. A tuple is `[arity_word, w0, w1, ...]`; a binary is
// `[BIN_HDR, arc_index]` (the byte Arc parked in `bytes` to be freed on reset,
// exactly as mode a's `Term::binary` owns its Arc). Element words are immediates
// (ints, packed as DREAM does: `(v << 3) | 0b010`) or heap offsets tagged BOXED.
// We never READ the tree back structurally -- the checksum folds the header
// words -- so the offsets need no real tag discipline; this models the ALLOC +
// FREE cost only, which is the fork question.

const TAG_SMALL: u64 = 0b010;
const HDR_TUPLE: u64 = 0x1; // synthetic header discriminants (cost model only)
const HDR_BIN: u64 = 0x2;

struct BumpHeap {
    words: Vec<u64>,
    bytes: Vec<Arc<[u8]>>,
}

impl BumpHeap {
    fn new() -> Self {
        BumpHeap {
            words: Vec::with_capacity(RECORDS * 16),
            bytes: Vec::with_capacity(RECORDS * 2),
        }
    }
    // Bump a tuple: header (arity) + element words. Returns the header offset.
    fn tuple(&mut self, elems: &[u64]) -> u64 {
        let off = self.words.len() as u64;
        self.words.push((elems.len() as u64) << 4 | HDR_TUPLE);
        self.words.extend_from_slice(elems);
        off
    }
    // Bump a binary: a 2-word ProcBin-style header + the shared byte Arc (paid
    // identically to mode a's `Term::binary`).
    fn binary(&mut self, data: &[u8]) -> u64 {
        let off = self.words.len() as u64;
        let arc: Arc<[u8]> = Arc::from(data.to_vec());
        self.bytes.push(arc);
        self.words.push(HDR_BIN);
        self.words.push(self.bytes.len() as u64); // "pointer" to the Arc
        off
    }
    fn reset(&mut self) {
        self.words.clear(); // O(1) bulk discard -- the arena's whole point
        self.bytes.clear(); // drops the byte Arcs (matches mode a's Arc free)
    }
}

#[inline]
fn imm_int(v: i64) -> u64 {
    ((v as u64) << 3) | TAG_SMALL
}

fn build_record_bump(h: &mut BumpHeap, i: i64) -> u64 {
    let inner = h.tuple(&[imm_int(i), imm_int(i + 1), imm_int(i + 2)]);
    let key = h.binary(KEY);
    let val = h.binary(VAL);
    h.tuple(&[key, imm_int(i), val, inner, imm_int(i * 2)])
}

fn run_bump(iters: usize) -> u64 {
    let mut checksum: u64 = 0;
    let mut heap = BumpHeap::new();
    for _ in 0..iters {
        heap.reset();
        let mut roots: Vec<u64> = Vec::with_capacity(RECORDS);
        for i in 0..RECORDS {
            roots.push(build_record_bump(&mut heap, i as i64));
        }
        // Fold the tuple-arity header of each root, mirroring mode a's checksum.
        for &off in &roots {
            let hdr = heap.words[off as usize];
            checksum = checksum.wrapping_add(hdr >> 4);
        }
        black_box(&roots);
    }
    checksum
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "a".to_string());
    let iters: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(20_000);
    let checksum = match mode.as_str() {
        "a" | "rc" => run_rc(iters),
        "b" | "bump" => run_bump(iters),
        other => {
            eprintln!("unknown mode {other:?}; use a|b");
            std::process::exit(2);
        }
    };
    // Print the checksum so both modes are answer-gated (must match).
    println!("mode={mode} iters={iters} checksum={checksum}");
}

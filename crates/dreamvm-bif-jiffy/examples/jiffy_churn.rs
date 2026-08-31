//! Profiling harness for the jiffy encode/decode memory-churn lane (#51).
//!
//! Replicates `scripts/perf-rigs/nif_perf.erl`'s `json_doc(200)` as a DREAM `Term`
//! and loops `jiffy:encode` + `jiffy:decode` over it, isolating the jiffy BIF
//! cost from the VM boot / interpreter so `perf record -g` attributes cleanly.
//!
//! Run: `cargo run --release --example jiffy_churn -p dreamvm-bif-jiffy -- [iters]`

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_jiffy::{bif_decode_inner, bif_encode_inner};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(s: &str) -> Term {
    let a: erly_symbols::Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bin(s: &str) -> Term {
    Term::binary(s.as_bytes().to_vec())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn list(elems: Vec<Term>) -> Term {
    elems
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

/// EJSON object `{[{K, V}, ...]}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ejson(pairs: Vec<(Term, Term)>) -> Term {
    let inner = pairs.into_iter().rev().fold(Term::nil(), |tail, (k, v)| {
        Term::cons(Term::tuple(vec![k, v]), tail)
    });
    Term::tuple(vec![inner])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn record(i: i64) -> Term {
    ejson(vec![
        (bin("id"), Term::from(i)),
        (bin("name"), bin(&format!("user-{i}"))),
        (
            bin("active"),
            atom(if i % 2 == 0 { "true" } else { "false" }),
        ),
        (bin("score"), Term::from(i * 3)),
        (
            bin("tags"),
            list(vec![bin("alpha"), bin("beta"), bin("gamma")]),
        ),
        (
            bin("meta"),
            ejson(vec![
                (bin("rank"), Term::from(i % 7)),
                (bin("note"), bin("n/a")),
            ]),
        ),
    ])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn json_doc(reps: i64) -> Term {
    let records = list((1..=reps).map(record).collect());
    ejson(vec![
        (bin("total"), Term::from(reps)),
        (bin("generated"), atom("true")),
        (bin("records"), records),
    ])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn main() {
    let mut args = std::env::args().skip(1);
    let iters: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(2000);
    let reps: i64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(200);
    let mode = args.next().unwrap_or_else(|| "both".to_string());

    let doc = json_doc(reps);
    let mut acc: u64 = 0;
    match mode.as_str() {
        "encode" => {
            for _ in 0..iters {
                let enc = bif_encode_inner(doc.clone()).expect("encode ok");
                acc = acc.wrapping_add(sink(&enc));
            }
        }
        "decode" => {
            let input = bif_encode_inner(doc.clone()).expect("decode input encodes");
            for _ in 0..iters {
                let dec = bif_decode_inner(input.clone()).expect("decode ok");
                acc = acc.wrapping_add(sink(&dec));
            }
        }
        _ => {
            for _ in 0..iters {
                let enc = bif_encode_inner(doc.clone()).expect("encode ok");
                let dec = bif_decode_inner(enc).expect("decode ok");
                acc = acc.wrapping_add(sink(&dec));
            }
        }
    }
    // Keep the result observable so the loop is not optimised away.
    std::hint::black_box(acc);
    eprintln!("iters={iters} reps={reps} mode={mode} acc={acc}");
}

#[cfg(feature = "term-heap-kernel-migration")]
fn main() {}

/// A cheap, side-effecting fold over a term so the optimiser cannot drop the
/// encode/decode work.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn sink(t: &Term) -> u64 {
    use dreamvm_term::ReprView;
    match t.view() {
        ReprView::Binary(b) => b.len() as u64,
        ReprView::Cons(h, tl) => sink(h).wrapping_add(sink(tl)).wrapping_add(1),
        ReprView::Tuple(items) => items.iter().map(sink).fold(0u64, u64::wrapping_add),
        ReprView::Int(n) => n as u64,
        _ => 1,
    }
}

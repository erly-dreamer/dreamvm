//! Fixed-work scalar ETF workloads for current-code performance comparisons.
//! Run the ignored test in a release test binary under pinned perf stat.

use std::hint::black_box;

use erly_symbols::Atom;

use super::{SelectedEtfChunkVisitor, SelectedEtfMinorVersion};

#[test]
#[ignore = "fixed-work performance driver; run explicitly under perf stat"]
fn scalar_encoding() {
    let case = std::env::var("DREAM_ETF_PERF_CASE").expect("name one scalar workload");
    let iterations: usize = std::env::var("DREAM_ETF_PERF_ITERS")
        .unwrap_or_else(|_| "1000000".to_owned())
        .parse()
        .unwrap();
    let minor = if case.ends_with("v2") {
        SelectedEtfMinorVersion::V2
    } else {
        SelectedEtfMinorVersion::V0
    };
    let mut checksum = 0usize;
    if case.starts_with("atom") {
        let text = match case.as_str() {
            "atom-first" => format!("λ{}", "x".repeat(254)),
            "atom-last" => format!("{}λ", "x".repeat(254)),
            "atom-latin" => "é".repeat(255),
            "atom-short" => "ok".to_owned(),
            "atom-v2" => format!("λ{}", "x".repeat(254)),
            _ => panic!("unknown atom workload"),
        };
        let atom = Atom::from_utf8(text.as_bytes()).unwrap();
        for _ in 0..iterations {
            let mut visitor = SelectedEtfChunkVisitor::new_with_options(usize::MAX, minor, None);
            visitor.atom(black_box(atom.clone())).unwrap();
            checksum = checksum.wrapping_add(black_box(visitor.total_len));
            black_box(visitor.finish().unwrap());
        }
    } else {
        assert!(matches!(
            case.as_str(),
            "float-size" | "float-wire" | "float-size-v2" | "float-wire-v2"
        ));
        let values = [
            0.0,
            -0.0,
            f64::from_bits(1),
            f64::MAX,
            -f64::MAX,
            1.5,
            1e-100,
            1e100,
        ];
        for iteration in 0..iterations {
            let mut visitor = SelectedEtfChunkVisitor::new_with_options(usize::MAX, minor, None);
            visitor.size_only = case.contains("size");
            visitor
                .float(black_box(values[iteration % values.len()]))
                .unwrap();
            checksum = checksum.wrapping_add(black_box(visitor.total_len));
            black_box(visitor.finish().unwrap());
        }
    }
    println!("case={case} iterations={iterations} work_digest={checksum}");
}

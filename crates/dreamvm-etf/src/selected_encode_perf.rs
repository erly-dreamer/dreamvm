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
    assert!(
        iterations > 0,
        "fixed-work comparisons need nonzero iterations"
    );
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
        assert_scalar_encoding(erly_etf::Term::Atom(atom.clone()), minor);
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
        for value in values {
            assert_scalar_encoding(
                erly_etf::Term::Float(erly_etf::EtfFloat::try_from(value).unwrap()),
                minor,
            );
        }
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut visitor = SelectedEtfChunkVisitor::new_with_options(usize::MAX, minor, None);
            visitor.size_only = case.contains("size");
            assert!(visitor.float(value).is_err());
        }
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

fn assert_scalar_encoding(term: erly_etf::Term, minor: SelectedEtfMinorVersion) {
    let generic_minor = match minor {
        SelectedEtfMinorVersion::V0 => erly_etf::MinorVersion::V0,
        SelectedEtfMinorVersion::V1 => erly_etf::MinorVersion::V1,
        SelectedEtfMinorVersion::V2 => erly_etf::MinorVersion::V2,
    };
    let expected = erly_etf::encode_with_prefix_opts(
        &term,
        erly_etf::EncodeOpts {
            minor_version: generic_minor,
        },
    );
    let mut wire = SelectedEtfChunkVisitor::new_with_options(usize::MAX, minor, None);
    let mut size = SelectedEtfChunkVisitor::new_with_options(usize::MAX, minor, None);
    size.size_only = true;
    for visitor in [&mut wire, &mut size] {
        match &term {
            erly_etf::Term::Atom(atom) => visitor.atom(atom.clone()).unwrap(),
            erly_etf::Term::Float(value) => visitor.float(value.value()).unwrap(),
            _ => unreachable!("scalar benchmark admits atoms and floats"),
        }
    }
    assert_eq!(size.total_len + 1, expected.len());
    let mut actual = vec![131];
    for chunk in wire.finish().unwrap() {
        actual.extend_from_slice(chunk.as_ref());
    }
    assert_eq!(actual, expected);
}

#[test]
fn scalar_wire_and_size_match_generic_codec_at_boundaries() {
    for minor in [
        SelectedEtfMinorVersion::V0,
        SelectedEtfMinorVersion::V1,
        SelectedEtfMinorVersion::V2,
    ] {
        for text in [
            "ok".to_owned(),
            "é".repeat(255),
            format!("λ{}", "x".repeat(254)),
            format!("{}λ", "x".repeat(254)),
        ] {
            assert_scalar_encoding(
                erly_etf::Term::Atom(Atom::from_utf8(text.as_bytes()).unwrap()),
                minor,
            );
        }
        for value in [
            0.0,
            -0.0,
            f64::from_bits(1),
            f64::MAX,
            -f64::MAX,
            1.5,
            1e-100,
            1e100,
        ] {
            assert_scalar_encoding(
                erly_etf::Term::Float(erly_etf::EtfFloat::try_from(value).unwrap()),
                minor,
            );
        }
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for size_only in [false, true] {
                let mut visitor =
                    SelectedEtfChunkVisitor::new_with_options(usize::MAX, minor, None);
                visitor.size_only = size_only;
                assert!(visitor.float(value).is_err());
            }
        }
    }
}

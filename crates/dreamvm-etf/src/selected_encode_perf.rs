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

fn binary_stream(
    bytes: &[u8],
    tail_bits: u8,
    size: bool,
) -> (usize, Vec<erly_etf::EncodedEtfChunk>) {
    use super::{
        SelectedEtfEncodeEvent as Event, SelectedEtfEncodeFinishProgress as Progress,
        SelectedEtfEncodeOptions, SelectedEtfEncodeStream,
    };
    let bit_len =
        (bytes.len() as u64) * 8 - u64::from(if tail_bits == 0 { 0 } else { 8 - tail_bits });
    let options = SelectedEtfEncodeOptions::otp_default();
    let mut stream = if size {
        SelectedEtfEncodeStream::new_external_size(options)
    } else {
        SelectedEtfEncodeStream::new(options, usize::MAX)
    };
    stream
        .push(Event::BeginBinary {
            bit_len,
            iovec_scatter: false,
        })
        .unwrap();
    for (index, chunk) in bytes.chunks(8).enumerate() {
        let mut word = [0; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        let width = if (index + 1) * 8 >= bytes.len() && tail_bits != 0 {
            (chunk.len() * 8) as u8 - (8 - tail_bits)
        } else {
            (chunk.len() * 8) as u8
        };
        stream
            .push(Event::BinaryChunk {
                bits: u64::from_be_bytes(word),
                width,
            })
            .unwrap();
    }
    stream.push(Event::EndBinary).unwrap();
    if size {
        return (stream.finish_external_size().unwrap(), Vec::new());
    }
    let mut finish = stream.finish().unwrap();
    loop {
        match finish.resume(65536) {
            Progress::Pending {
                session,
                work_charged,
            } => {
                assert!(work_charged <= 65536);
                finish = session;
            }
            Progress::Ready {
                encoded,
                work_charged,
            } => {
                assert!(work_charged <= 65536);
                let width = encoded.wire_len();
                return (width, encoded.into_parts().0);
            }
            Progress::Failed { error, .. } => panic!("binary stream failed: {error:?}"),
        }
    }
}

#[test]
fn binary_stream_matches_generic_codec_and_counted_width() {
    for len in [1, 7, 8, 9, 127, 1024] {
        for tail_bits in [0, 1, 7] {
            let mut bytes: Vec<u8> = (0..len).map(|n| (n * 17) as u8).collect();
            if tail_bits != 0 {
                *bytes.last_mut().unwrap() &= 0xff << (8 - tail_bits);
            }
            let term = if tail_bits == 0 {
                erly_etf::Term::Binary(bytes.clone())
            } else {
                erly_etf::Term::BitBinary(
                    erly_etf::BitBinary::new(bytes.clone(), tail_bits).unwrap(),
                )
            };
            let expected = erly_etf::encode_with_prefix(&term);
            let (width, chunks) = binary_stream(&bytes, tail_bits, false);
            let actual: Vec<u8> = chunks
                .iter()
                .flat_map(|chunk| chunk.as_ref().iter().copied())
                .collect();
            assert_eq!(actual, expected);
            assert_eq!(width, expected.len());
            assert_eq!(binary_stream(&bytes, tail_bits, true).0, expected.len());
        }
    }
}

#[test]
#[ignore = "fixed-work resident-event binary driver; run explicitly under pinned perf stat"]
fn binary_encoding() {
    let case = std::env::var("DREAM_ETF_BINARY_CASE").unwrap();
    let iterations: usize = std::env::var("DREAM_ETF_PERF_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(iterations > 0);
    let mut parts = case.split('-');
    let shape = parts.next().unwrap();
    let len: usize = parts.next().unwrap().parse().unwrap();
    assert!(len > 0 && len <= 1048576);
    let tail_bits = if shape == "partial" { 7 } else { 0 };
    assert!(matches!(shape, "binary" | "partial" | "size"));
    let mut bytes: Vec<u8> = (0..len).map(|n| (n * 17) as u8).collect();
    if tail_bits != 0 {
        *bytes.last_mut().unwrap() &= 0xfe;
    }
    let expected = binary_stream(&bytes, tail_bits, shape == "size");
    let generic = if tail_bits == 0 {
        erly_etf::Term::Binary(bytes.clone())
    } else {
        erly_etf::Term::BitBinary(erly_etf::BitBinary::new(bytes.clone(), tail_bits).unwrap())
    };
    let reference = erly_etf::encode_with_prefix(&generic);
    assert_eq!(expected.0, reference.len());
    if shape != "size" {
        assert_eq!(
            expected
                .1
                .iter()
                .flat_map(|chunk| chunk.as_ref().iter().copied())
                .collect::<Vec<_>>(),
            reference
        );
    }
    let mut digest = 0usize;
    for _ in 0..iterations {
        let encoded = binary_stream(black_box(&bytes), tail_bits, shape == "size");
        digest = digest.wrapping_add(black_box(encoded.0));
        black_box(encoded);
    }
    assert_eq!(digest, expected.0.wrapping_mul(iterations));
    println!("case={case} iterations={iterations} work_digest={digest}");
}

#[test]
fn binary_chunk_refusal_preserves_cursor_and_admitted_width() {
    let mut visitor = SelectedEtfChunkVisitor::new(13);
    visitor.begin_binary(96).unwrap();
    visitor.binary_chunk(0x0102030405060708, 64).unwrap();
    assert_eq!(visitor.total_len, 13);
    assert!(visitor.binary_chunk(0x090a0b0c00000000, 32).is_err());
    assert_eq!(visitor.total_len, 13);
    assert!(visitor.end_binary().is_err());

    let mut visitor = SelectedEtfChunkVisitor::new(17);
    visitor.begin_binary(96).unwrap();
    visitor.binary_chunk(0x0102030405060708, 64).unwrap();
    // Reject an overlong event without advancing the producer position.
    assert!(visitor.binary_chunk(0x090a0b0c00000000, 64).is_err());
    assert_eq!(visitor.total_len, 13);
    visitor.binary_chunk(0x090a0b0c00000000, 32).unwrap();
    visitor.end_binary().unwrap();
    let actual: Vec<u8> = visitor
        .finish()
        .unwrap()
        .iter()
        .flat_map(|chunk| chunk.as_ref().iter().copied())
        .collect();
    let mut expected = vec![109, 0, 0, 0, 12];
    expected.extend(1..=12);
    assert_eq!(actual, expected);
}

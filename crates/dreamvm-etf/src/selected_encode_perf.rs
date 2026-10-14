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
    binary_stream_mode(
        bytes,
        tail_bits,
        size,
        super::SelectedEtfEncodeOptions::otp_default(),
        false,
        None,
    )
}

fn binary_stream_mode(
    bytes: &[u8],
    tail_bits: u8,
    size: bool,
    options: super::SelectedEtfEncodeOptions,
    iovec: bool,
    retained: Option<&dreamvm_term::RetainedBinaryRange>,
) -> (usize, Vec<erly_etf::EncodedEtfChunk>) {
    let (width, payload) = binary_stream_payload(bytes, tail_bits, size, options, iovec, retained);
    (width, payload.into_chunks())
}

fn binary_stream_payload(
    bytes: &[u8],
    tail_bits: u8,
    size: bool,
    options: super::SelectedEtfEncodeOptions,
    iovec: bool,
    retained: Option<&dreamvm_term::RetainedBinaryRange>,
) -> (usize, super::SelectedEtfEncodedBytes) {
    use super::{
        SelectedEtfEncodeEvent as Event, SelectedEtfEncodeFinishProgress as Progress,
        SelectedEtfEncodeStream,
    };
    let bit_len =
        (bytes.len() as u64) * 8 - u64::from(if tail_bits == 0 { 0 } else { 8 - tail_bits });
    let mut stream = if size {
        SelectedEtfEncodeStream::new_external_size(options)
    } else if iovec {
        SelectedEtfEncodeStream::new_iovec(options, usize::MAX)
    } else {
        SelectedEtfEncodeStream::new(options, usize::MAX)
    };
    if let Some(range) = retained {
        use dreamvm_term::OwnedTermBoundedVisitor;
        let mut visitor = SelectedEtfChunkVisitor::new(usize::MAX);
        assert!(
            visitor
                .retain_binary_with_source_alignment(range.clone(), true)
                .unwrap()
        );
        stream
            .push_preencoded_owned_body(visitor.finish().unwrap())
            .unwrap();
    } else {
        stream
            .push(Event::BeginBinary {
                bit_len,
                iovec_scatter: iovec,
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
    }
    if size {
        return (
            stream.finish_external_size().unwrap(),
            super::SelectedEtfEncodedBytes::Chunks(Vec::new()),
        );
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
                let (payload, _, segments) = encoded.into_buffered_iovec_parts();
                if iovec {
                    assert_eq!(segments.len(), 2);
                    assert_eq!(
                        segments[0],
                        super::SelectedEtfIovecSegment::Copied { start: 0, len: 6 }
                    );
                    assert_eq!(
                        segments[1],
                        super::SelectedEtfIovecSegment::Scattered {
                            start: 6,
                            len: bytes.len(),
                            source_index: 0
                        }
                    );
                }
                return (width, payload);
            }
            Progress::Failed { error, .. } => panic!("binary stream failed: {error:?}"),
        }
    }
}

#[test]
fn binary_stream_matches_generic_codec_and_counted_width() {
    for len in [0, 1, 7, 8, 9, 127, 1024] {
        for tail_bits in [0, 1, 7] {
            if len == 0 && tail_bits != 0 {
                continue;
            }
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

#[test]
#[ignore = "fixed-work binary mode controls; run explicitly under pinned perf stat"]
fn binary_modes() {
    let case = std::env::var("DREAM_ETF_BINARY_CASE").unwrap();
    let iterations: usize = std::env::var("DREAM_ETF_PERF_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(iterations > 0);
    let mut parts = case.split('-');
    let mode = parts.next().unwrap();
    let len: usize = parts.next().unwrap().parse().unwrap();
    assert!(len <= 1048576);
    let bytes: Vec<u8> = (0..len).map(|n| (n * 17) as u8).collect();
    if mode == "empty" {
        assert_eq!(len, 0);
    }
    let domain = (mode == "local").then(dreamvm_term::VmIdentityDomain::new);
    let range = (mode == "retained").then(|| {
        dreamvm_term::RetainedBinaryRange::try_from_shared_bytes(std::sync::Arc::from(
            bytes.clone(),
        ))
        .unwrap()
    });
    let run = || {
        let options = super::SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            domain.clone(),
            if mode == "compressed" {
                super::SelectedEtfCompression::Level(6)
            } else {
                super::SelectedEtfCompression::Disabled
            },
        )
        .unwrap();
        binary_stream_mode(&bytes, 0, false, options, mode == "iovec", range.as_ref())
    };
    assert!(matches!(
        mode,
        "local" | "compressed" | "retained" | "iovec" | "empty"
    ));
    let expected = run();
    let actual: Vec<u8> = expected
        .1
        .iter()
        .flat_map(|chunk| chunk.as_ref().iter().copied())
        .collect();
    let reference = erly_etf::Term::Binary(bytes.clone());
    if mode == "local" {
        assert_eq!(&actual[..2], &[131, 121]);
        let mut hash = crate::SelectedBlockHash::new(
            domain.as_ref().unwrap().local_ext_seed(),
            actual.len() - 6,
        );
        hash.push(&actual[6..]);
        let expected_hash = hash.finish_with_last_iov_segment_len(None).unwrap();
        assert_eq!(&actual[2..6], &expected_hash.to_be_bytes());
        let mut ordinary = vec![131];
        ordinary.extend_from_slice(&actual[6..]);
        assert_eq!(erly_etf::decode_with_prefix(&ordinary).unwrap(), reference);
    } else {
        assert_eq!(erly_etf::decode_with_prefix(&actual).unwrap(), reference);
    }
    assert_eq!(actual.len(), expected.0);
    let mut digest = 0usize;
    for _ in 0..iterations {
        let encoded = black_box(run());
        digest = digest.wrapping_add(encoded.0);
        black_box(encoded);
    }
    println!(
        "case={case} iterations={iterations} visitor_bytes={} scalar_bytes={} work_digest={digest}",
        std::mem::size_of::<SelectedEtfChunkVisitor>(),
        std::mem::size_of::<super::SelectedEtfScalar>()
    );
}

#[test]
fn binary_declaration_does_not_reserve_beyond_the_wire_cap() {
    let mut visitor = SelectedEtfChunkVisitor::new(5);
    visitor.begin_binary(u64::from(u32::MAX) * 8).unwrap();
    assert_eq!(visitor.total_len, 5);
    assert!(visitor.binary_chunk(0, 8).is_err());
    assert_eq!(visitor.total_len, 5);
    assert!(visitor.end_binary().is_err());
}

#[test]
fn buffered_binary_payload_counts_toward_its_enclosing_fun_header() {
    let domain = dreamvm_term::VmIdentityDomain::new();
    let mut visitor = SelectedEtfChunkVisitor::new(usize::MAX);
    visitor
        .begin_fun(dreamvm_term::OwnedTermFunHeader {
            kind: dreamvm_term::FunKind::Local,
            module: Atom::known("binary_fun"),
            function: Atom::known("captured"),
            arity: 1,
            fun_label: 0,
            index: 11,
            old_index: 13,
            old_uniq: 17,
            new_uniq: Some([7; 16]),
            creator: Some(domain.mint_pid(0, 0).unwrap()),
            env_len: 1,
        })
        .unwrap();
    visitor.begin_binary(72).unwrap();
    visitor.binary_chunk(0x0102030405060708, 64).unwrap();
    visitor.binary_chunk(0x0900000000000000, 8).unwrap();
    visitor.end_binary().unwrap();
    visitor.end_frame().unwrap();
    let mut bytes = vec![131];
    for chunk in visitor.finish().unwrap() {
        bytes.extend_from_slice(chunk.as_ref());
    }
    let erly_etf::Term::NewFun(ref fun) = erly_etf::decode_with_prefix(&bytes).unwrap() else {
        panic!("expected a local fun");
    };
    assert_eq!(fun.size as usize, bytes.len() - 2);
    assert_eq!(
        fun.free_vars,
        vec![erly_etf::Term::Binary((1..=9).collect())]
    );
}

#[test]
#[ignore = "fixed-work version framing and consumer flattening; run explicitly under perf stat"]
fn terminal_sink() {
    use super::{
        SelectedEtfEncodeEvent as Event, SelectedEtfEncodeFinishProgress as Progress,
        SelectedEtfEncodeOptions, SelectedEtfEncodeStream,
    };
    let case = std::env::var("DREAM_ETF_SINK_CASE").unwrap();
    let iterations: usize = std::env::var("DREAM_ETF_PERF_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(iterations > 0);
    let mut parts = case.split('-');
    let shape = parts.next().unwrap();
    let width: usize = parts.next().unwrap().parse().unwrap();
    assert!(width > 0 && width <= 1048576);
    let bytes: Vec<u8> = (0..width).map(|n| (n * 17) as u8).collect();
    let domain = (shape == "local").then(dreamvm_term::VmIdentityDomain::new);
    let run = || {
        let payload = if matches!(shape, "binary" | "local" | "compressed" | "iovec") {
            let options = SelectedEtfEncodeOptions::new(
                SelectedEtfMinorVersion::V2,
                false,
                domain.clone(),
                if shape == "compressed" {
                    super::SelectedEtfCompression::Level(6)
                } else {
                    super::SelectedEtfCompression::Disabled
                },
            )
            .unwrap();
            binary_stream_payload(&bytes, 0, false, options, shape == "iovec", None).1
        } else {
            let mut stream =
                SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
            if shape == "tuple" {
                stream.push(Event::BeginTuple { arity: width }).unwrap();
            } else {
                assert_eq!(shape, "small");
                assert_eq!(width, 1);
            }
            for n in 0..width {
                stream.push(Event::Small((n % 31) as i64)).unwrap();
            }
            if shape == "tuple" {
                stream.push(Event::End).unwrap();
            }
            let mut finish = stream.finish().unwrap();
            loop {
                match finish.resume(4096) {
                    Progress::Pending {
                        session,
                        work_charged,
                    } => {
                        assert!(work_charged <= 4096);
                        finish = session;
                    }
                    Progress::Ready {
                        encoded,
                        work_charged,
                    } => {
                        assert!(work_charged <= 4096);
                        break encoded.into_buffered_iovec_parts().0;
                    }
                    Progress::Failed { error, .. } => panic!("terminal failed: {error:?}"),
                }
            }
        };
        let chunks = match payload {
            super::SelectedEtfEncodedBytes::Buffer(bytes) => {
                let mut offset = 0;
                while offset < bytes.len() {
                    let charged = (bytes.len() - offset).min(4096);
                    offset += charged;
                    black_box(charged);
                }
                return bytes;
            }
            super::SelectedEtfEncodedBytes::Chunks(chunks) => chunks,
        };
        // The BIF measures chunks before admission, then copies at most 4096
        // bytes and visits at most 32 chunks per scheduler slice.
        let total: usize = chunks.iter().map(|chunk| chunk.len()).sum();
        let mut queue: std::collections::VecDeque<_> = chunks.into();
        let mut flat = Vec::new();
        flat.try_reserve_exact(total).unwrap();
        let mut offset = 0;
        while !queue.is_empty() {
            let mut copied = 0;
            let mut visited = 0;
            while !queue.is_empty() && copied < 4096 && visited < 32 {
                let chunk = queue.front().unwrap();
                let take = (chunk.len() - offset).min(4096 - copied);
                flat.extend_from_slice(&chunk.as_ref()[offset..offset + take]);
                copied += take;
                offset += take;
                if offset == chunk.len() {
                    queue.pop_front();
                    offset = 0;
                    visited += 1;
                }
            }
            black_box((copied, visited));
        }
        flat
    };
    let expected = run();
    let mut ordinary = expected.clone();
    if shape == "local" {
        ordinary.drain(1..6);
    }
    let decoded = erly_etf::decode_with_prefix(&ordinary).unwrap();
    let reference = match shape {
        "tuple" => erly_etf::Term::Tuple(
            (0..width)
                .map(|n| erly_etf::Term::SmallInteger((n % 31) as u8))
                .collect(),
        ),
        "small" => erly_etf::Term::SmallInteger(0),
        _ => erly_etf::Term::Binary(bytes.clone()),
    };
    assert_eq!(decoded, reference);
    let mut digest = 0usize;
    for _ in 0..iterations {
        let result = black_box(run());
        digest = digest.wrapping_add(result.len());
        black_box(result);
    }
    println!(
        "case={case} iterations={iterations} wire_capacity={} wire_len={} work_digest={digest}",
        expected.capacity(),
        expected.len()
    );
}

#[test]
fn completed_default_buffer_moves_without_reallocation() {
    use super::{
        SelectedEtfEncodeEvent as Event, SelectedEtfEncodeFinishProgress as Progress,
        SelectedEtfEncodeFinishState as State, SelectedEtfEncodeOptions, SelectedEtfEncodeStream,
    };
    let mut stream =
        SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
    stream
        .push(Event::BeginBinary {
            bit_len: 16384 * 8,
            iovec_scatter: false,
        })
        .unwrap();
    for _ in 0..2048 {
        stream
            .push(Event::BinaryChunk {
                bits: 0x5a5a5a5a5a5a5a5a,
                width: 64,
            })
            .unwrap();
    }
    stream.push(Event::EndBinary).unwrap();
    let Progress::Pending {
        session,
        work_charged,
    } = stream.finish().unwrap().resume(16384 + 5)
    else {
        panic!("an exact body budget must yield before finalization");
    };
    assert_eq!(work_charged, 16384 + 5);
    let State::Finalize { body } = &session.state else {
        panic!("the body must be complete");
    };
    let pointer = body.as_ptr();
    let capacity = body.capacity();
    let Progress::Ready {
        encoded,
        work_charged,
    } = session.resume(1)
    else {
        panic!("finalization requires no further body work");
    };
    assert_eq!(work_charged, 0);
    assert_eq!(encoded.wire_len(), 16384 + 6);
    let (super::SelectedEtfEncodedBytes::Buffer(bytes), _, _) = encoded.into_buffered_iovec_parts()
    else {
        panic!("ordinary output must retain its contiguous buffer");
    };
    assert_eq!(bytes.as_ptr(), pointer);
    assert_eq!(bytes.capacity(), capacity);
    assert_eq!(&bytes[..6], &[131, 109, 0, 0, 64, 0]);
    assert!(bytes[6..].iter().all(|byte| *byte == 0x5a));
}

#[test]
#[ignore = "fixed-work real owned binary geometry; run explicitly under pinned perf stat"]
fn owned_binary_encoding() {
    use super::{SelectedOwnedEtfEncodeProgress as Progress, SelectedOwnedEtfEncodeSession};
    use dreamvm_gc::ProcessHeap;
    use dreamvm_term::{
        PreparedResidentBinaryMatchSource, PreparedResidentBinaryMatchValue, PreparedTermBuildPlan,
        VmIdentityDomain, VmIdentityRuntimeOwner,
    };
    use std::convert::Infallible;

    let case = std::env::var("DREAM_ETF_BINARY_CASE").unwrap();
    let iterations: usize = std::env::var("DREAM_ETF_PERF_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(iterations > 0);
    let (shape, width) = case.split_once('-').unwrap();
    let width: usize = width.parse().unwrap();
    assert!(width > 64 && width <= 1048576);
    assert!(matches!(
        shape,
        "ownedaligned" | "ownedunaligned" | "ownedpartial"
    ));
    let bit_start = u64::from(shape == "ownedunaligned");
    let bit_len = width as u64 * 8 - u64::from(shape == "ownedpartial");
    let raw: Vec<u8> = (0..=width).map(|n| (n * 17) as u8).collect();
    let mut expected: Vec<u8> = (0..width)
        .map(|n| {
            if bit_start == 0 {
                raw[n]
            } else {
                (raw[n] << 1) | (raw[n + 1] >> 7)
            }
        })
        .collect();
    if shape == "ownedpartial" {
        *expected.last_mut().unwrap() &= 0xfe;
    }
    let generic = if shape == "ownedpartial" {
        erly_etf::Term::BitBinary(erly_etf::BitBinary::new(expected, 7).unwrap())
    } else {
        erly_etf::Term::Binary(expected)
    };
    let mut reference = Vec::new();
    erly_etf::encode_term(&generic, &mut reference);
    let original_backing = raw.as_ptr();
    let prepared = PreparedResidentBinaryMatchSource::try_from_iovec_copied_bytes(raw).unwrap();
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.binary_match_value(
            &prepared,
            &PreparedResidentBinaryMatchValue::Binary { bit_start, bit_len },
        )?;
        builder.select_result(value)
    })
    .unwrap();
    let (source, incident) =
        ProcessHeap::build_off_vm_owned_plan(&lease, plan, |_| -> Result<_, Infallible> {
            unreachable!("binary geometry admits no atoms")
        })
        .unwrap();
    assert!(!incident);
    let run = || {
        let mut session = SelectedOwnedEtfEncodeSession::new(source.clone());
        let mut source_work = 0usize;
        loop {
            match session.resume(4096) {
                Progress::Pending {
                    session: next,
                    work_charged,
                } => {
                    assert!(work_charged <= 4096);
                    source_work += work_charged;
                    session = next;
                }
                Progress::NeedCapacity {
                    session: mut next,
                    required,
                    work_charged,
                } => {
                    assert!(work_charged <= 4096);
                    source_work += work_charged;
                    next.reserve_work_capacity(required).unwrap();
                    session = next;
                }
                Progress::Ready {
                    encoded,
                    work_charged,
                } => {
                    assert!(work_charged <= 4096);
                    source_work += work_charged;
                    return (encoded, source_work);
                }
                Progress::Failed { error, .. } => panic!("owned geometry failed: {error:?}"),
            }
        }
    };
    let (encoded, source_work) = run();
    let actual: Vec<_> = encoded
        .chunks()
        .iter()
        .flat_map(|chunk| chunk.as_ref().iter().copied())
        .collect();
    assert_eq!(actual, reference);
    if shape == "ownedaligned" {
        assert_eq!(encoded.chunk_count(), 2);
        assert_eq!(encoded.chunks()[1].as_ref().as_ptr(), original_backing);
        assert_eq!(source_work, 1);
    } else {
        assert_eq!(source_work, bit_len.div_ceil(64) as usize + 2);
    }
    drop(encoded);
    let mut digest = 0usize;
    for _ in 0..iterations {
        let (encoded, actual_work) = black_box(run());
        assert_eq!(actual_work, source_work);
        digest = digest.wrapping_add(black_box(encoded.wire_len()));
        black_box(encoded);
    }
    assert_eq!(digest, reference.len().wrapping_mul(iterations));
    println!("case={case} iterations={iterations} source_work={source_work} work_digest={digest}");
}

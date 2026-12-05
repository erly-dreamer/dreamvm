//! Round-trip framing and totality property tests across all 15 OTP packet
//! grammars in `erly_etf::packet`.

use erly_etf::packet::{
    ByteSlice, DecodeResult, DecodedPacket, HttpHeaderName, HttpMethod, HttpString, HttpUri,
    Options, PacketType, decode_packet,
};
use proptest::prelude::*;

const ALL_TYPES: [PacketType; 15] = [
    PacketType::Raw,
    PacketType::Sized1,
    PacketType::Sized2,
    PacketType::Sized4,
    PacketType::SunRm,
    PacketType::Asn1,
    PacketType::Cdr,
    PacketType::Fcgi,
    PacketType::Tpkt,
    PacketType::SslTls,
    PacketType::Line,
    PacketType::Http,
    PacketType::HttpBin,
    PacketType::Httph,
    PacketType::HttphBin,
];

/// Every borrowed `InputRange` in a decoded packet must lie inside the
/// consumed packet region, `bytes[..rest_offset]`, never into `Rest`
/// and never past the buffer.
fn borrowed_ranges_within(packet: &DecodedPacket, bound: usize) -> bool {
    let byte_slice = |slice: &ByteSlice| match slice {
        ByteSlice::InputRange { start, len } => start + len <= bound,
        ByteSlice::Owned(_) => true,
    };
    let http_string = |s: &HttpString| match s {
        HttpString::InputRange { start, len } => start + len <= bound,
        HttpString::Binary(_) | HttpString::Charlist(_) => true,
    };
    let method = |m: &HttpMethod| match m {
        HttpMethod::Known(_) => true,
        HttpMethod::Custom(s) => http_string(s),
    };
    let uri = |u: &HttpUri| match u {
        HttpUri::Star => true,
        HttpUri::AbsPath(s) | HttpUri::String(s) => http_string(s),
        HttpUri::Scheme { scheme, rest } => http_string(scheme) && http_string(rest),
        HttpUri::AbsoluteUri { host, path, .. } => http_string(host) && http_string(path),
    };
    match packet {
        DecodedPacket::Binary(slice) => byte_slice(slice),
        DecodedPacket::SslTls { payload, .. } => byte_slice(payload),
        DecodedPacket::HttpRequest {
            method: m, uri: u, ..
        } => method(m) && uri(u),
        DecodedPacket::HttpResponse { phrase, .. } => http_string(phrase),
        DecodedPacket::HttpHeader {
            name,
            original_name,
            value,
            ..
        } => {
            let name = match name {
                HttpHeaderName::Known(_) => true,
                HttpHeaderName::Custom(s) => http_string(s),
            };
            name && http_string(original_name) && http_string(value)
        }
        DecodedPacket::HttpEoh => true,
        DecodedPacket::HttpError(line) => http_string(line),
    }
}

proptest! {
    #[test]
    fn never_panics_and_preserves_input_bounds_across_all_grammars(
        bytes in proptest::collection::vec(any::<u8>(), 0..512),
        packet_size in proptest::option::of(0usize..256),
        line_length in proptest::option::of(1usize..128),
        delimiter in any::<u8>(),
    ) {
        let opts = Options {
            packet_size,
            line_length,
            delimiter,
        };
        for ptype in ALL_TYPES {
            let res = decode_packet(ptype, &bytes, &opts);
            if let DecodeResult::Ok { ref packet, rest_offset } = res {
                prop_assert!(rest_offset <= bytes.len());
                prop_assert!(
                    borrowed_ranges_within(packet, rest_offset),
                    "{ptype:?} produced a range outside the consumed packet region"
                );
            }
            let _ = res.into_packet_value(&bytes);
        }
    }

    #[test]
    fn sized_packets_roundtrip_and_report_exact_more_lengths(
        body in proptest::collection::vec(any::<u8>(), 0..240),
        tail in proptest::collection::vec(any::<u8>(), 0..32),
    ) {
        let opts = Options::default();

        // Sized1
        let mut frame1 = Vec::with_capacity(1 + body.len() + tail.len());
        frame1.push(body.len() as u8);
        frame1.extend_from_slice(&body);
        if !body.is_empty() {
            prop_assert_eq!(
                decode_packet(PacketType::Sized1, &frame1[..frame1.len() - 1], &opts),
                DecodeResult::More(Some(1 + body.len()))
            );
        }
        frame1.extend_from_slice(&tail);
        let DecodeResult::Ok { packet: DecodedPacket::Binary(slice), rest_offset } =
            decode_packet(PacketType::Sized1, &frame1, &opts)
        else {
            panic!("Sized1 must decode complete frame");
        };
        prop_assert_eq!(slice.as_bytes(&frame1), body.as_slice());
        prop_assert_eq!(&frame1[rest_offset..], tail.as_slice());

        // Sized2 & Sized4
        let mut frame2 = (body.len() as u16).to_be_bytes().to_vec();
        frame2.extend_from_slice(&body);
        if !body.is_empty() {
            prop_assert_eq!(
                decode_packet(PacketType::Sized2, &frame2[..frame2.len() - 1], &opts),
                DecodeResult::More(Some(2 + body.len()))
            );
        }
        frame2.extend_from_slice(&tail);
        let DecodeResult::Ok { packet: DecodedPacket::Binary(slice2), rest_offset: rest2 } =
            decode_packet(PacketType::Sized2, &frame2, &opts)
        else {
            panic!("Sized2 must decode complete frame");
        };
        prop_assert_eq!(slice2.as_bytes(&frame2), body.as_slice());
        prop_assert_eq!(&frame2[rest2..], tail.as_slice());

        let mut frame4 = (body.len() as u32).to_be_bytes().to_vec();
        frame4.extend_from_slice(&body);
        if !body.is_empty() {
            prop_assert_eq!(
                decode_packet(PacketType::Sized4, &frame4[..frame4.len() - 1], &opts),
                DecodeResult::More(Some(4 + body.len()))
            );
        }
        frame4.extend_from_slice(&tail);
        let DecodeResult::Ok { packet: DecodedPacket::Binary(slice4), rest_offset: rest4 } =
            decode_packet(PacketType::Sized4, &frame4, &opts)
        else {
            panic!("Sized4 must decode complete frame");
        };
        prop_assert_eq!(slice4.as_bytes(&frame4), body.as_slice());
        prop_assert_eq!(&frame4[rest4..], tail.as_slice());
    }
}

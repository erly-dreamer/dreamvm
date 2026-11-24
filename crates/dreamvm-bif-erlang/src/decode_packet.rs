//! `erlang:decode_packet/3`: sans-I/O packet framing and protocol decoders
//! backed by [`erly_etf::packet`].
//!
//! Covers all 15 OTP packet grammars (`raw` / `0`, `1`, `2`, `4`, `asn1`,
//! `sunrm`, `cdr`, `fcgi`, `tpkt`, `ssl_tls`, `line`, `http`, `http_bin`,
//! `httph`, and `httph_bin`) over borrowed byte slices with zero-copy
//! [`erly_etf::packet::PacketValue::InputRange`] sub-binary views.

#![forbid(unsafe_code)]

pub use erly_etf::packet::{
    Atom, ByteSlice, DecodeResult, DecodedPacket, HttpHeaderName, HttpMethod, HttpString, HttpUri,
    Options, PacketType, PacketValue, decode_packet, parse_packet,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn default_opts() -> Options {
        Options::default()
    }

    #[test]
    fn sized_line_and_http_grammars_match_otp_shapes() {
        assert_eq!(
            parse_packet(PacketType::Sized2, b"\x00\x03abcextra", &default_opts()),
            PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("ok")),
                PacketValue::InputRange { start: 2, len: 3 },
                PacketValue::InputRange { start: 5, len: 5 },
            ])
        );
        assert_eq!(
            parse_packet(PacketType::Sized4, b"\x00\x00\x00\x08ab", &default_opts()),
            PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("more")),
                PacketValue::Integer(12),
            ])
        );
        assert_eq!(
            parse_packet(PacketType::Line, b"hello\nrest", &default_opts()),
            PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("ok")),
                PacketValue::InputRange { start: 0, len: 6 },
                PacketValue::InputRange { start: 6, len: 4 },
            ])
        );
        assert_eq!(
            parse_packet(
                PacketType::HttpBin,
                b"GET http://[::1]:8080/healthz HTTP/1.1\r\nHost: [::1]\r\n\r\n",
                &default_opts()
            ),
            PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("ok")),
                PacketValue::Tuple(vec![
                    PacketValue::Atom(Atom::from_static("http_request")),
                    PacketValue::Atom(Atom::from_static("GET")),
                    PacketValue::Tuple(vec![
                        PacketValue::Atom(Atom::from_static("absoluteURI")),
                        PacketValue::Atom(Atom::from_static("http")),
                        PacketValue::InputRange { start: 11, len: 5 },
                        PacketValue::Integer(8080),
                        PacketValue::InputRange { start: 21, len: 8 },
                    ]),
                    PacketValue::Tuple(vec![PacketValue::Integer(1), PacketValue::Integer(1)]),
                ]),
                PacketValue::InputRange { start: 40, len: 15 },
            ])
        );
    }

    #[test]
    fn ssl_tls_and_custom_http_header_hyphen_normalization_match_otp() {
        assert_eq!(
            parse_packet(
                PacketType::Httph,
                b"Content--Type: text/xml\r\n\r\n",
                &default_opts()
            ),
            PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("ok")),
                PacketValue::Tuple(vec![
                    PacketValue::Atom(Atom::from_static("http_header")),
                    PacketValue::Integer(0),
                    PacketValue::ByteList(b"Content--type".to_vec()),
                    PacketValue::ByteList(b"Content--Type".to_vec()),
                    PacketValue::ByteList(b"text/xml".to_vec()),
                ]),
                PacketValue::InputRange { start: 25, len: 2 },
            ])
        );
        assert_eq!(
            parse_packet(
                PacketType::SslTls,
                &[22, 3, 3, 0, 4, 1, 0, 0, 0, 99],
                &default_opts()
            ),
            PacketValue::Tuple(vec![
                PacketValue::Atom(Atom::from_static("ok")),
                PacketValue::Tuple(vec![
                    PacketValue::Atom(Atom::from_static("ssl_tls")),
                    PacketValue::Nil,
                    PacketValue::Integer(22),
                    PacketValue::Tuple(vec![PacketValue::Integer(3), PacketValue::Integer(3)]),
                    PacketValue::InputRange { start: 5, len: 4 },
                ]),
                PacketValue::InputRange { start: 9, len: 1 },
            ])
        );
    }
}

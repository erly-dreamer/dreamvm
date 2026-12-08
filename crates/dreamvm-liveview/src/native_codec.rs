//! Native SDK codecs preserve the same structural wire values as `Field`.

use crate::{
    Component, ExternalUrl, Href, InternalRoute, KeyedRows, RowKey, SvgNumber, SvgPath, Translate,
    ViewBox,
};
use dreamvm::__private::core_heap::binary::read_binary_any_offset;
use dreamvm::__private::core_word::{
    HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, TAG_BOXED,
};
use dreamvm::codec::raw::{BrandWord, RawWord, TermSink, TurnDecoder};
use dreamvm::codec::{Decode, DecodeError, Encode, EncodeError};

impl<A: Encode> Encode for Component<A> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        self.0.encode_beam(sink)
    }
}

impl<'a, A: Decode<'a>> Decode<'a> for Component<A> {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, DecodeError> {
        A::decode_beam(dec, word).map(Self)
    }
}

impl<A: Encode> Encode for KeyedRows<A> {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        let mut tail = RawWord::nil();
        for (key, row) in self.rows().iter().rev() {
            let key_w = key.encode_beam(sink)?;
            let row_w = row.encode_beam(sink)?;
            let pair_w = sink.write_tuple(&[key_w, row_w])?;
            tail = sink.write_cons(pair_w, tail)?;
        }
        Ok(tail)
    }
}

impl<'a, A: Decode<'a>> Decode<'a> for KeyedRows<A> {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, DecodeError> {
        let max_rows = crate::Limits::default().rows;
        let mut rows = Vec::new();
        let mut cur = word;
        let mut idx = 0usize;
        while let Some((head, tail)) = dec.read().as_cons(cur) {
            if idx >= max_rows {
                return Err(DecodeError::WrongType {
                    expected: "bounded unique keyed rows",
                    actual: "excess rows",
                });
            }
            let row = <(RowKey, A) as Decode<'a>>::decode_beam(dec, head)
                .map_err(|e| dec.record_index_err(idx, head, e))?;
            rows.try_reserve(1).map_err(|_| DecodeError::WrongType {
                expected: "bounded unique keyed rows",
                actual: "allocation refused",
            })?;
            rows.push(row);
            cur = tail;
            idx += 1;
        }
        if !cur.raw().is_nil() {
            return Err(DecodeError::WrongType {
                expected: "proper list",
                actual: "improper list",
            });
        }
        Self::new(rows).map_err(|_| DecodeError::WrongType {
            expected: "bounded unique keyed rows",
            actual: "invalid collection",
        })
    }
}

impl Encode for RowKey {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        match self {
            Self::Integer(v) => v.encode_beam(sink),
            Self::Text(v) => v.encode_beam(sink),
        }
    }
}

impl<'a> Decode<'a> for RowKey {
    fn decode_beam<'turn>(
        dec: &TurnDecoder<'a, 'turn>,
        word: BrandWord<'turn>,
    ) -> Result<Self, DecodeError> {
        match i64::decode_beam(dec, word) {
            Ok(v) => return Ok(Self::Integer(v)),
            // Only a shape mismatch may fall back to the text key decoder;
            // `OutOfRange` from the integer path is already the most precise
            // diagnostic for this word.
            Err(DecodeError::WrongType { .. }) => {}
            Err(e) => return Err(e),
        }
        match String::decode_beam(dec, word) {
            Ok(v) => Ok(Self::Text(v)),
            Err(DecodeError::InvalidUtf8) => Err(DecodeError::InvalidUtf8),
            Err(_) => Err(DecodeError::WrongType {
                expected: "integer or UTF-8 key",
                actual: "other value",
            }),
        }
    }
}

fn decode_str<'a, 'turn, R>(
    dec: &TurnDecoder<'a, 'turn>,
    word: BrandWord<'turn>,
    max_bytes: Option<usize>,
    expected: &'static str,
    parse: impl FnOnce(&str) -> Result<R, crate::ViewError>,
) -> Result<R, DecodeError> {
    let raw = word.raw();
    let tail = dec
        .read()
        .object_slice(raw, TAG_BOXED)
        .ok_or(DecodeError::WrongType {
            expected: "UTF-8 binary",
            actual: "non-binary or invalid pointer",
        })?;
    let hdr = tail
        .first()
        .ok_or(DecodeError::WrongType {
            expected: "UTF-8 binary",
            actual: "invalid binary",
        })?
        .0;
    let visible_len = match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN | HDR_REFC_BIN => RawWord::header_payload(hdr),
        HDR_SUB_BIN => {
            let sub = tail.get(..4).ok_or(DecodeError::WrongType {
                expected: "UTF-8 binary",
                actual: "invalid binary",
            })?;
            let (bit_len_rem, _bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            if bit_len_rem != 0 {
                return Err(DecodeError::WrongType {
                    expected: "UTF-8 binary",
                    actual: "bitstring",
                });
            }
            sub[3].0 as usize
        }
        _ => {
            return Err(DecodeError::WrongType {
                expected: "UTF-8 binary",
                actual: "non-binary",
            });
        }
    };
    if let Some(limit) = max_bytes
        && visible_len > limit
    {
        return Err(DecodeError::WrongType {
            expected,
            actual: "oversized binary",
        });
    }
    let view = read_binary_any_offset(dec.read(), word).ok_or(DecodeError::WrongType {
        expected: "UTF-8 binary",
        actual: "non-binary",
    })?;
    let text = core::str::from_utf8(view.as_slice()).map_err(|_| DecodeError::InvalidUtf8)?;
    parse(text).map_err(|_| DecodeError::WrongType {
        expected,
        actual: "invalid text",
    })
}

macro_rules! text_codec {
    ($ty:ty, $max:expr, $parse:expr, $expected:expr) => {
        impl<'a> Decode<'a> for $ty {
            fn decode_beam<'turn>(
                dec: &TurnDecoder<'a, 'turn>,
                word: BrandWord<'turn>,
            ) -> Result<Self, DecodeError> {
                decode_str(dec, word, $max, $expected, $parse)
            }
        }
    };
}

impl Encode for InternalRoute {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        self.as_str().encode_beam(sink)
    }
}

impl Encode for ExternalUrl {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        self.as_str().encode_beam(sink)
    }
}

impl Encode for Href {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        self.as_str().encode_beam(sink)
    }
}

impl Encode for SvgNumber {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        self.to_string().encode_beam(sink)
    }
}

impl Encode for SvgPath {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        self.as_str().encode_beam(sink)
    }
}

impl Encode for ViewBox {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        self.to_string().encode_beam(sink)
    }
}

impl Encode for Translate {
    fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
        self.to_string().encode_beam(sink)
    }
}

text_codec!(
    InternalRoute,
    Some(crate::html::MAX_ROUTE_BYTES),
    |s: &str| InternalRoute::parse(s),
    "validated internal route"
);
text_codec!(
    ExternalUrl,
    Some(crate::html::MAX_ROUTE_BYTES),
    |s: &str| ExternalUrl::parse(s),
    "validated external URL"
);
text_codec!(
    Href,
    Some(crate::html::MAX_ROUTE_BYTES),
    |s: &str| Href::parse(s),
    "validated href"
);
text_codec!(
    SvgNumber,
    None,
    |s: &str| SvgNumber::new(s.parse().map_err(|_| crate::ViewError::InvalidField)?),
    "validated SVG number"
);
text_codec!(
    SvgPath,
    Some(crate::html::MAX_SVG_PATH_BYTES),
    |s: &str| SvgPath::parse(s),
    "validated SVG path"
);
// Compound geometry stays an ordinary canonical binary in both codec families;
// `parse_str` keeps the two grammars aligned.
text_codec!(
    ViewBox,
    None,
    |s: &str| crate::html::ViewBox::parse_str(s),
    "validated SVG viewBox"
);
text_codec!(
    Translate,
    None,
    |s: &str| crate::html::Translate::parse_str(s),
    "validated SVG translate"
);

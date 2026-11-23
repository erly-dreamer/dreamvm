//! Native SDK codecs preserve the same structural wire values as `Field`.

use crate::{Component, InternalRoute, KeyedRows, RowKey, SvgNumber, Translate, ViewBox};
use dreamvm_native::codec::{
    BrandWord, Decode, DecodeError, Encode, EncodeError, RawWord, TermSink, TurnDecoder,
};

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
        let rows = <Vec<(RowKey, A)> as Decode<'a>>::decode_beam(dec, word)?;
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
        if let Ok(v) = i64::decode_beam(dec, word) {
            return Ok(Self::Integer(v));
        }
        if let Ok(v) = String::decode_beam(dec, word) {
            return Ok(Self::Text(v));
        }
        Err(DecodeError::WrongType {
            expected: "integer or UTF-8 key",
            actual: "other value",
        })
    }
}

macro_rules! text_codec {
    ($ty:ty, $parse:expr) => {
        impl Encode for $ty {
            fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, EncodeError> {
                self.to_string().encode_beam(sink)
            }
        }

        impl<'a> Decode<'a> for $ty {
            fn decode_beam<'turn>(
                dec: &TurnDecoder<'a, 'turn>,
                word: BrandWord<'turn>,
            ) -> Result<Self, DecodeError> {
                let text = String::decode_beam(dec, word)?;
                ($parse)(text).map_err(|_| DecodeError::WrongType {
                    expected: "validated geometry or internal route",
                    actual: "invalid text",
                })
            }
        }
    };
}

text_codec!(InternalRoute, InternalRoute::parse);
text_codec!(SvgNumber, |s: String| SvgNumber::new(
    s.parse().map_err(|_| crate::ViewError::InvalidField)?
));
// Compound geometry stays an ordinary canonical binary in both codec families.
text_codec!(ViewBox, |s: String| {
    let mut parts = s.split_ascii_whitespace();
    let mut next = || {
        SvgNumber::new(
            parts
                .next()
                .ok_or(crate::ViewError::InvalidField)?
                .parse()
                .map_err(|_| crate::ViewError::InvalidField)?,
        )
    };
    let result = ViewBox {
        x: next()?,
        y: next()?,
        width: next()?,
        height: next()?,
    };
    if parts.next().is_some() {
        return Err(crate::ViewError::InvalidField);
    }
    Ok(result)
});
text_codec!(Translate, |s: String| {
    let s = s
        .strip_prefix("translate(")
        .and_then(|s| s.strip_suffix(')'))
        .ok_or(crate::ViewError::InvalidField)?;
    let mut parts = s.split_ascii_whitespace();
    let mut next = || {
        SvgNumber::new(
            parts
                .next()
                .ok_or(crate::ViewError::InvalidField)?
                .parse()
                .map_err(|_| crate::ViewError::InvalidField)?,
        )
    };
    let result = Translate {
        x: next()?,
        y: next()?,
    };
    if parts.next().is_some() {
        return Err(crate::ViewError::InvalidField);
    }
    Ok(result)
});

//! Shared minimal DER TLV reader for certificate and OCSP parsing.

// ---------------------------------------------------------------------------
// Minimal DER helpers for ECPrivateKey (SEC1) parsing
// ---------------------------------------------------------------------------

pub(crate) struct DerErr;

pub(crate) fn der_len(buf: &[u8]) -> Result<(usize, usize), DerErr> {
    if buf.is_empty() {
        return Err(DerErr);
    }
    let b0 = buf[0];
    if b0 < 0x80 {
        Ok((b0 as usize, 1))
    } else {
        let n = (b0 & 0x7f) as usize;
        if buf.len() < 1 + n {
            return Err(DerErr);
        }
        let mut len = 0usize;
        for &b in &buf[1..1 + n] {
            len = len.saturating_mul(256).saturating_add(b as usize);
        }
        Ok((len, 1 + n))
    }
}

/// A single DER TLV: tag byte, content slice, and total bytes consumed
/// (header + content) from the start of the input.
pub(crate) struct DerTlv<'a> {
    pub(crate) tag: u8,
    pub(crate) content: &'a [u8],
    pub(crate) total: usize,
}

/// Read one DER TLV from the front of `buf`. A length that runs past the end
/// of `buf` (including one too large to add to the header size) is an error.
pub(crate) fn der_tlv(buf: &[u8]) -> Result<DerTlv<'_>, DerErr> {
    if buf.is_empty() {
        return Err(DerErr);
    }
    let tag = buf[0];
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    let total = start.checked_add(len).filter(|end| *end <= buf.len());
    let total = total.ok_or(DerErr)?;
    Ok(DerTlv {
        tag,
        content: &buf[start..total],
        total,
    })
}

/// Read one TLV and require its tag.
fn der_tagged(buf: &[u8], tag: u8) -> Result<DerTlv<'_>, DerErr> {
    der_tlv(buf).and_then(|tlv| if tlv.tag == tag { Ok(tlv) } else { Err(DerErr) })
}

/// Read SEQUENCE body (returns content slice, does NOT include surrounding TLV).
pub(crate) fn der_seq(buf: &[u8]) -> Result<&[u8], DerErr> {
    der_tagged(buf, 0x30).map(|tlv| tlv.content)
}

/// Read INTEGER; returns (value_as_i64, total_bytes_consumed_from_buf).
pub(crate) fn der_int(buf: &[u8]) -> Result<(i64, usize), DerErr> {
    let tlv = der_tagged(buf, 0x02)?;
    let mut val: i64 = 0;
    for &b in tlv.content.iter().take(8) {
        val = (val << 8) | (b as i64);
    }
    Ok((val, tlv.total))
}

/// Read OCTET STRING; returns (content, total_consumed).
pub(crate) fn der_oct_str(buf: &[u8]) -> Result<(&[u8], usize), DerErr> {
    der_tagged(buf, 0x04).map(|tlv| (tlv.content, tlv.total))
}

/// Read OID content bytes (raw value bytes, not including tag/length).
pub(crate) fn der_oid_bytes(buf: &[u8]) -> Result<&[u8], DerErr> {
    der_tagged(buf, 0x06).map(|tlv| tlv.content)
}

/// Read BIT STRING; returns (data_after_unused_bits_byte, total_consumed).
pub(crate) fn der_bit_str(buf: &[u8]) -> Result<(&[u8], usize), DerErr> {
    let tlv = der_tagged(buf, 0x03)?;
    let data = tlv.content.get(1..).unwrap_or(&[]);
    Ok((data, tlv.total))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A long-form length of `usize::MAX` followed by two stray bytes.
    const HUGE_LEN: [u8; 10] = [0x88, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0];

    fn with_tag(tag: u8) -> Vec<u8> {
        [&[tag][..], &HUGE_LEN].concat()
    }

    #[test]
    fn oversized_length_is_an_error_for_every_reader() {
        assert!(der_seq(&with_tag(0x30)).is_err());
        assert!(der_int(&with_tag(0x02)).is_err());
        assert!(der_oct_str(&with_tag(0x04)).is_err());
        assert!(der_oid_bytes(&with_tag(0x06)).is_err());
        assert!(der_bit_str(&with_tag(0x03)).is_err());
        assert!(der_tlv(&with_tag(0x0c)).is_err());
    }

    #[test]
    fn oversized_length_does_not_panic_the_certificate_decoder() {
        let der = [
            0x30, 0x88, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0, 0,
        ];
        assert!(crate::decode_otp_certificate_deep_etf(&der).is_err());
    }

    #[test]
    fn well_formed_values_still_read() {
        assert_eq!(
            der_seq(&[0x30, 0x02, 0xaa, 0xbb]).ok(),
            Some(&[0xaa, 0xbb][..])
        );
        assert_eq!(der_int(&[0x02, 0x01, 0x05, 0xff]).ok(), Some((5, 3)));
        let tlv = der_tlv(&[0x04, 0x81, 0x01, 0x07, 0x09]).ok().unwrap();
        assert_eq!((tlv.tag, tlv.content, tlv.total), (0x04, &[7][..], 4));
    }
}

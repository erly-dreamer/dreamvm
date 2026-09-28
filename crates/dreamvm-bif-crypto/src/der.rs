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

/// Read SEQUENCE body (returns content slice, does NOT include surrounding TLV).
pub(crate) fn der_seq(buf: &[u8]) -> Result<&[u8], DerErr> {
    if buf.first() != Some(&0x30) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok(&buf[start..start + len])
}

/// Read INTEGER; returns (value_as_i64, total_bytes_consumed_from_buf).
pub(crate) fn der_int(buf: &[u8]) -> Result<(i64, usize), DerErr> {
    if buf.first() != Some(&0x02) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    let content = &buf[start..start + len];
    let mut val: i64 = 0;
    for &b in content.iter().take(8) {
        val = (val << 8) | (b as i64);
    }
    Ok((val, start + len))
}

/// Read OCTET STRING; returns (content, total_consumed).
pub(crate) fn der_oct_str(buf: &[u8]) -> Result<(&[u8], usize), DerErr> {
    if buf.first() != Some(&0x04) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok((&buf[start..start + len], start + len))
}

/// Read a context-tagged explicit TLV (e.g. `[0]` = 0xa0, `[1]` = 0xa1).
pub(crate) fn der_ctx(buf: &[u8], expected: u8) -> Result<(&[u8], usize), DerErr> {
    if buf.first() != Some(&expected) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok((&buf[start..start + len], start + len))
}

/// Read OID content bytes (raw value bytes, not including tag/length).
pub(crate) fn der_oid_bytes(buf: &[u8]) -> Result<&[u8], DerErr> {
    if buf.first() != Some(&0x06) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok(&buf[start..start + len])
}

/// Read BIT STRING; returns (data_after_unused_bits_byte, total_consumed).
pub(crate) fn der_bit_str(buf: &[u8]) -> Result<(&[u8], usize), DerErr> {
    if buf.first() != Some(&0x03) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    let content = &buf[start..start + len];
    let data = if content.is_empty() {
        &[][..]
    } else {
        &content[1..]
    };
    Ok((data, start + len))
}

/// A single DER TLV: tag byte, content slice, and total bytes consumed
/// (header + content) from the start of the input.
pub(crate) struct DerTlv<'a> {
    pub(crate) tag: u8,
    pub(crate) content: &'a [u8],
    pub(crate) total: usize,
}

/// Read one DER TLV from the front of `buf`.
pub(crate) fn der_tlv(buf: &[u8]) -> Result<DerTlv<'_>, DerErr> {
    if buf.is_empty() {
        return Err(DerErr);
    }
    let tag = buf[0];
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok(DerTlv {
        tag,
        content: &buf[start..start + len],
        total: start + len,
    })
}

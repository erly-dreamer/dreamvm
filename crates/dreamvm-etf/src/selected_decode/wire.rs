//! Checked scalar wire reads shared by streaming and resident decoding.

use super::{Atom, EtfError, SelectedEtfDecodeFailure, direct_tag};

fn malformed(error: erly_etf::DecodeError) -> SelectedEtfDecodeFailure {
    SelectedEtfDecodeFailure::Badarg(EtfError::Decode(error))
}

pub(super) struct ReadCursor {
    pub(super) pos: usize,
    pub(super) maximum_payload_bytes: usize,
}

impl ReadCursor {
    pub(super) fn new(pos: usize, maximum_payload_bytes: usize) -> Self {
        Self {
            pos,
            maximum_payload_bytes,
        }
    }
    pub(super) fn read_u8(&mut self, bytes: &[u8]) -> Result<u8, SelectedEtfDecodeFailure> {
        Ok(self.read_bytes(bytes, 1)?[0])
    }

    pub(super) fn read_u16(&mut self, bytes: &[u8]) -> Result<u16, SelectedEtfDecodeFailure> {
        let bytes: [u8; 2] = self
            .read_bytes(bytes, 2)?
            .try_into()
            .expect("two requested ETF bytes have width two");
        Ok(u16::from_be_bytes(bytes))
    }

    pub(super) fn read_u32(&mut self, bytes: &[u8]) -> Result<u32, SelectedEtfDecodeFailure> {
        let bytes: [u8; 4] = self
            .read_bytes(bytes, 4)?
            .try_into()
            .expect("four requested ETF bytes have width four");
        Ok(u32::from_be_bytes(bytes))
    }

    pub(super) fn read_u64(&mut self, bytes: &[u8]) -> Result<u64, SelectedEtfDecodeFailure> {
        let bytes: [u8; 8] = self
            .read_bytes(bytes, 8)?
            .try_into()
            .expect("eight requested ETF bytes have width eight");
        Ok(u64::from_be_bytes(bytes))
    }

    pub(super) fn read_bytes<'a>(
        &mut self,
        bytes: &'a [u8],
        len: usize,
    ) -> Result<&'a [u8], SelectedEtfDecodeFailure> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| malformed(erly_etf::DecodeError::Truncated))?;
        if end > self.maximum_payload_bytes {
            return Err(SelectedEtfDecodeFailure::Badarg(
                EtfError::SizeLimitExceeded {
                    size: end,
                    max: self.maximum_payload_bytes,
                },
            ));
        }
        let bytes = bytes
            .get(self.pos..end)
            .ok_or_else(|| malformed(erly_etf::DecodeError::Truncated))?;
        self.pos = end;
        Ok(bytes)
    }

    pub(super) fn read_atom_for_tag(
        &mut self,
        bytes: &[u8],
        tag: u8,
    ) -> Result<Atom, SelectedEtfDecodeFailure> {
        let invalid = || malformed(erly_etf::DecodeError::InvalidAtom);
        let atom = match tag {
            direct_tag::ATOM_UTF8 => {
                let len = usize::from(self.read_u16(bytes)?);
                Atom::from_utf8(self.read_bytes(bytes, len)?).map_err(|_| invalid())?
            }
            direct_tag::SMALL_ATOM_UTF8 => {
                let len = usize::from(self.read_u8(bytes)?);
                Atom::from_utf8(self.read_bytes(bytes, len)?).map_err(|_| invalid())?
            }
            direct_tag::ATOM => {
                let len = usize::from(self.read_u16(bytes)?);
                Atom::from_latin1(self.read_bytes(bytes, len)?).map_err(|_| invalid())?
            }
            direct_tag::SMALL_ATOM => {
                let len = usize::from(self.read_u8(bytes)?);
                Atom::from_latin1(self.read_bytes(bytes, len)?).map_err(|_| invalid())?
            }
            direct_tag::ATOM_INTERNAL_REF2 => {
                let index = u32::from(self.read_u16(bytes)?);
                dreamvm_term::atom_registry::resolve(index)
                    .map(|entry| entry.atom_index().atom().clone())
                    .ok_or_else(invalid)?
            }
            direct_tag::ATOM_INTERNAL_REF3 => {
                let index =
                    (u32::from(self.read_u8(bytes)?) << 16) | u32::from(self.read_u16(bytes)?);
                dreamvm_term::atom_registry::resolve(index)
                    .map(|entry| entry.atom_index().atom().clone())
                    .ok_or_else(invalid)?
            }
            direct_tag::ATOM_CACHE_REF => {
                let _ = self.read_u8(bytes)?;
                return Err(malformed(erly_etf::DecodeError::AtomCacheRef));
            }
            other => return Err(malformed(erly_etf::DecodeError::UnknownTag(other))),
        };
        Ok(atom)
    }

    pub(super) fn parse_legacy_float_field(raw: &[u8]) -> Result<f64, erly_etf::DecodeError> {
        let Some(end) = raw.iter().position(|&b| b == 0) else {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        };
        let slice = &raw[..end];
        if slice.is_empty() || slice.len() > 31 {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }
        let mut buf = [0_u8; 31];
        let mut i = 0;

        // 1. Optional '+' | '-'
        if i < slice.len() && (slice[i] == b'+' || slice[i] == b'-') {
            buf[i] = slice[i];
            i += 1;
        }

        // 2. At least one ASCII digit
        let start_digits = i;
        while i < slice.len() && slice[i].is_ascii_digit() {
            buf[i] = slice[i];
            i += 1;
        }
        if i == start_digits {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }

        // 3. Required '.' or ',' (normalized to '.')
        if i >= slice.len() || (slice[i] != b'.' && slice[i] != b',') {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }
        buf[i] = b'.';
        i += 1;

        // 4. At least one ASCII digit
        let frac_digits = i;
        while i < slice.len() && slice[i].is_ascii_digit() {
            buf[i] = slice[i];
            i += 1;
        }
        if i == frac_digits {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }

        // 5. Optional exponent: 'e' | 'E', optional '+' | '-', at least one ASCII digit
        if i < slice.len() && (slice[i] == b'e' || slice[i] == b'E') {
            buf[i] = slice[i];
            i += 1;
            if i < slice.len() && (slice[i] == b'+' || slice[i] == b'-') {
                buf[i] = slice[i];
                i += 1;
            }
            let exp_digits = i;
            while i < slice.len() && slice[i].is_ascii_digit() {
                buf[i] = slice[i];
                i += 1;
            }
            if i == exp_digits {
                return Err(erly_etf::DecodeError::InvalidLegacyFloat);
            }
        }

        // 6. Must reach end (immediate NUL terminator, no trailing chars or whitespace)
        if i != slice.len() {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }

        let text = core::str::from_utf8(&buf[..end])
            .map_err(|_| erly_etf::DecodeError::InvalidLegacyFloat)?;
        let value = text
            .parse::<f64>()
            .map_err(|_| erly_etf::DecodeError::InvalidLegacyFloat)?;
        if !value.is_finite() {
            return Err(erly_etf::DecodeError::InvalidLegacyFloat);
        }
        Ok(value)
    }
    pub(super) fn read_integer_i64(
        &mut self,
        bytes: &[u8],
    ) -> Result<i64, SelectedEtfDecodeFailure> {
        let tag = self.read_u8(bytes)?;
        match tag {
            direct_tag::SMALL_INTEGER => Ok(i64::from(self.read_u8(bytes)?)),
            direct_tag::INTEGER => Ok(i64::from(self.read_u32(bytes)? as i32)),
            direct_tag::SMALL_BIG | direct_tag::LARGE_BIG => {
                let digit_count = if tag == direct_tag::SMALL_BIG {
                    usize::from(self.read_u8(bytes)?)
                } else {
                    usize::try_from(self.read_u32(bytes)?)
                        .map_err(|_| SelectedEtfDecodeFailure::SystemLimit)?
                };
                let negative = self.read_u8(bytes)? != 0;
                let digits = self.read_bytes(bytes, digit_count)?;
                if digit_count > 8
                    || digits
                        .get(8..)
                        .is_some_and(|rest| rest.iter().any(|b| *b != 0))
                {
                    return Err(malformed(erly_etf::DecodeError::IntegerOutOfRangeI32));
                }
                let mut magnitude = [0_u8; 8];
                magnitude[..digits.len().min(8)].copy_from_slice(&digits[..digits.len().min(8)]);
                let magnitude = u64::from_le_bytes(magnitude);
                if negative {
                    i64::try_from(magnitude)
                        .ok()
                        .and_then(i64::checked_neg)
                        .ok_or_else(|| malformed(erly_etf::DecodeError::IntegerOutOfRangeI32))
                } else {
                    i64::try_from(magnitude)
                        .map_err(|_| malformed(erly_etf::DecodeError::IntegerOutOfRangeI32))
                }
            }
            _ => Err(malformed(erly_etf::DecodeError::IntegerOutOfRangeI32)),
        }
    }

    pub(super) fn read_new_fun_word(
        &mut self,
        bytes: &[u8],
    ) -> Result<u32, SelectedEtfDecodeFailure> {
        let value = self.read_integer_i64(bytes)?;
        if !(-(1_i64 << 59)..=(1_i64 << 59) - 1).contains(&value) {
            return Err(malformed(erly_etf::DecodeError::IntegerOutOfRangeI32));
        }
        Ok(value as u32)
    }
}

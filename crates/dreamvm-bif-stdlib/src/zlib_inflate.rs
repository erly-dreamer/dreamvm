//! 100% safe pure-Rust `zlib-rs` owner for OTP's stateful `inflateInit2`
//! modes and compressed-ETF decoding (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use std::os::raw::c_int;

use zlib_rs::{Inflate, InflateError, InflateFlush, Status};

/// Exact result of zlib's `inflateInit2` validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InflateInitError {
    Stream,
}

/// Exact result of one `zlib-rs` inflate or reset call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InflateStatus {
    Ok,
    StreamEnd,
    NeedDictionary,
    Buffer,
    StreamError,
    DataError,
    MemoryError,
}

/// Work completed in exactly one bounded inflate call. `adler` is the requested
/// preset dictionary checksum when `status` is `NeedDictionary`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InflateStep {
    pub(crate) consumed: usize,
    pub(crate) produced: usize,
    pub(crate) status: InflateStatus,
    pub(crate) adler: u32,
}

/// A Rust slice cannot fit in zlib's 32-bit extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InflateStepExtent;

fn decode_window_bits(window_bits: c_int) -> Option<(bool, u8, usize)> {
    if (-15..=-8).contains(&window_bits) {
        let w = (-window_bits) as u8;
        return Some((false, w, 1usize << usize::from(w)));
    }
    let valid_positive = window_bits == 0
        || (8..=15).contains(&window_bits)
        || window_bits == 16
        || (24..=31).contains(&window_bits)
        || window_bits == 32
        || (40..=47).contains(&window_bits);
    if !valid_positive {
        return None;
    }
    let w = window_bits as u8;
    let base_bits = usize::from(w & 15);
    let cap = if base_bits == 0 {
        32 * 1024
    } else {
        1usize << base_bits
    };
    Some((true, w, cap))
}

/// A live safe pure-Rust inflate stream with exclusive ownership.
pub(crate) struct RawInflate {
    inner: Inflate,
    expect_header: bool,
    window_bits: u8,
    initial_history_cap: usize,
    history_cap: usize,
    /// True when `window_bits` is `0` or `32` (automatic zlib/gzip header
    /// detection) and the stream's zlib header window size has not yet been
    /// observed.
    auto_window: bool,
    hdr_buf: [u8; 2],
    hdr_len: u8,
    history: Vec<u8>,
}

impl RawInflate {
    /// Initialise with OTP's `windowBits`, including raw, zlib, gzip, and
    /// automatic framing values.
    pub(crate) fn new(window_bits: c_int) -> Result<Self, InflateInitError> {
        let Some((expect_header, wbits, history_cap)) = decode_window_bits(window_bits) else {
            return Err(InflateInitError::Stream);
        };
        let auto_window = expect_header && (wbits == 0 || wbits == 32);
        Ok(Self {
            inner: Inflate::new(expect_header, wbits),
            expect_header,
            window_bits: wbits,
            initial_history_cap: history_cap,
            history_cap,
            auto_window,
            hdr_buf: [0u8; 2],
            hdr_len: 0,
            history: Vec::new(),
        })
    }

    fn observe_auto_header(&mut self, consumed_input: &[u8]) {
        if !self.auto_window || consumed_input.is_empty() {
            return;
        }
        let need = 2 - usize::from(self.hdr_len);
        let take = need.min(consumed_input.len());
        let start = usize::from(self.hdr_len);
        self.hdr_buf[start..start + take].copy_from_slice(&consumed_input[..take]);
        self.hdr_len += take as u8;
        if self.hdr_len == 2 {
            let [cmf, flg] = self.hdr_buf;
            let cm = cmf & 0x0F;
            let cinfo = cmf >> 4;
            let hdr_u16 = (u16::from(cmf) << 8) | u16::from(flg);
            if cm == 8 && cinfo <= 7 && hdr_u16.is_multiple_of(31) {
                let effective_cap = 1usize << usize::from(cinfo + 8);
                self.history_cap = effective_cap;
                if self.history.len() > effective_cap {
                    let drop_n = self.history.len() - effective_cap;
                    self.history.drain(..drop_n);
                }
            }
            self.auto_window = false;
        }
    }

    fn push_history(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.history_cap == 0 {
            return;
        }
        if bytes.len() >= self.history_cap {
            self.history.clear();
            self.history
                .extend_from_slice(&bytes[bytes.len() - self.history_cap..]);
            return;
        }
        let total = self.history.len() + bytes.len();
        if total > self.history_cap {
            let drop_n = total - self.history_cap;
            self.history.drain(..drop_n);
        }
        self.history.extend_from_slice(bytes);
    }

    /// Run one bounded `inflate(..., NoFlush)` invocation.
    pub(crate) fn step(
        &mut self,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<InflateStep, InflateStepExtent> {
        if u32::try_from(input.len()).is_err() || u32::try_from(output.len()).is_err() {
            return Err(InflateStepExtent);
        }
        let in_before = self.inner.total_in();
        let out_before = self.inner.total_out();
        let res = self.inner.decompress(input, output, InflateFlush::NoFlush);
        let consumed = (self.inner.total_in() - in_before) as usize;
        let produced = (self.inner.total_out() - out_before) as usize;
        self.observe_auto_header(&input[..consumed]);
        self.push_history(&output[..produced]);
        let (status, adler) = match res {
            Ok(Status::Ok) => (InflateStatus::Ok, 0),
            Ok(Status::StreamEnd) => (InflateStatus::StreamEnd, 0),
            Ok(Status::BufError) => (InflateStatus::Buffer, 0),
            Err(InflateError::NeedDict { dict_id }) => (InflateStatus::NeedDictionary, dict_id),
            Err(InflateError::StreamError) => (InflateStatus::StreamError, 0),
            Err(InflateError::DataError) => (InflateStatus::DataError, 0),
            Err(InflateError::MemError) => (InflateStatus::MemoryError, 0),
        };
        Ok(InflateStep {
            consumed,
            produced,
            status,
            adler,
        })
    }

    /// Restore the stream to its post-init state while preserving `windowBits`.
    pub(crate) fn reset(&mut self) {
        self.inner = Inflate::new(self.expect_header, self.window_bits);
        self.history_cap = self.initial_history_cap;
        self.auto_window = self.expect_header && (self.window_bits == 0 || self.window_bits == 32);
        self.hdr_len = 0;
        self.history.clear();
    }

    /// Copy up to `output.len()` bytes of the decoder sliding-window history
    /// (most recent last) into `output`, returning the copied length.
    pub(crate) fn get_dictionary(&self, output: &mut [u8; 32 * 1024]) -> usize {
        let len = self.history.len().min(output.len());
        output[..len].copy_from_slice(&self.history[self.history.len() - len..]);
        len
    }

    /// Install the preset dictionary.
    ///
    /// Wrapped (zlib/gzip) streams accept it only while the decoder is waiting
    /// for the dictionary (`NeedDictionary`); raw streams accept it any time
    /// after init/reset.
    pub(crate) fn set_dictionary(&mut self, bytes: &[u8]) -> InflateStatus {
        if u32::try_from(bytes.len()).is_err() {
            return InflateStatus::StreamError;
        }
        match self.inner.set_dictionary(bytes) {
            Ok(_) => {
                self.push_history(bytes);
                InflateStatus::Ok
            }
            Err(InflateError::StreamError) => InflateStatus::StreamError,
            Err(InflateError::DataError) => InflateStatus::DataError,
            Err(InflateError::MemError) => InflateStatus::MemoryError,
            Err(InflateError::NeedDict { .. }) => InflateStatus::NeedDictionary,
        }
    }
}

/// Decompresses `input` into a buffer prefixed with `131` (`ETF_VERSION_MAGIC`),
/// verifying exact `expected_uncompressed_len` and returning `(bytes, total_in)`.
pub(crate) fn etf_zlib_decompress(
    input: &[u8],
    expected_uncompressed_len: usize,
) -> Option<(Vec<u8>, usize)> {
    const ETF_VERSION_MAGIC: u8 = 131;
    let mut dec = Inflate::new(true, 15);
    let mut out = Vec::with_capacity(1 + expected_uncompressed_len.min(65_536));
    out.push(ETF_VERSION_MAGIC);
    let mut offset = 0usize;
    let mut buf = [0u8; 16 * 1024];
    loop {
        let in_before = dec.total_in();
        let out_before = dec.total_out();
        let status = dec
            .decompress(&input[offset..], &mut buf, InflateFlush::NoFlush)
            .ok()?;
        let consumed = (dec.total_in() - in_before) as usize;
        let produced = (dec.total_out() - out_before) as usize;
        offset += consumed;
        if out.len() - 1 + produced > expected_uncompressed_len {
            return None;
        }
        out.extend_from_slice(&buf[..produced]);
        if status == Status::StreamEnd {
            return (out.len() == 1 + expected_uncompressed_len)
                .then_some((out, dec.total_in() as usize));
        }
        if consumed == 0 && produced == 0 {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zlib_deflate::etf_zlib_compress;

    #[test]
    fn exact_window_modes_and_bounded_steps_decode_cleanly() {
        assert!(RawInflate::new(8).is_ok());
        assert!(RawInflate::new(-8).is_ok());
        assert!(RawInflate::new(47).is_ok());
        assert_eq!(RawInflate::new(48).err(), Some(InflateInitError::Stream));
        assert_eq!(RawInflate::new(7).err(), Some(InflateInitError::Stream));

        let input: Vec<u8> = (0..200).map(|index| (index * 17) as u8).collect();
        let compressed = etf_zlib_compress(&input, 6).expect("compress");
        let mut decoder = RawInflate::new(15).unwrap();
        let mut decoded = Vec::new();
        let mut offset = 0;
        let mut finished = false;
        for _ in 0..1000 {
            let end = (offset + 11).min(compressed.len());
            let mut output = [0u8; 13];
            let step = decoder
                .step(&compressed[offset..end], &mut output)
                .expect("bounded windows fit zlib extents");
            assert!(step.consumed <= end - offset);
            assert!(step.produced <= output.len());
            decoded.extend_from_slice(&output[..step.produced]);
            offset += step.consumed;
            if step.status == InflateStatus::StreamEnd {
                finished = true;
                break;
            }
            assert!(
                step.consumed != 0 || step.produced != 0 || step.status == InflateStatus::Buffer
            );
        }
        assert!(finished);
        assert_eq!(offset, compressed.len());
        assert_eq!(decoded, input);
    }

    #[test]
    fn auto_window_caps_dictionary_readback_to_zlib_header_window() {
        use crate::zlib_deflate::{DeflateFlush, RawDeflate};

        let payload = b"0123456789abcdef".repeat(200);
        let mut enc = RawDeflate::new(6, 9, 8, 0).expect("wbits=9 deflate");
        let mut comp = vec![0u8; 4096];
        let step = enc
            .step(&payload, &mut comp, DeflateFlush::Sync)
            .expect("deflate step");
        comp.truncate(step.produced);

        // Automatic zlib/gzip mode (`windowBits = 32` and `0`) must cap the
        // dictionary window to the 9-bit (512 B) window declared in the zlib header.
        for wbits in [0, 32] {
            let mut dec = RawInflate::new(wbits).expect("auto inflate");
            let mut out = vec![0u8; 4096];
            // Feed 1 byte first to exercise split-header observation across steps.
            let s1 = dec.step(&comp[..1], &mut out).expect("hdr byte 0");
            let s2 = dec.step(&comp[1..], &mut out[s1.produced..]).expect("rest");
            assert_eq!(s1.produced + s2.produced, payload.len());
            let mut dict = [0u8; 32 * 1024];
            let dlen = dec.get_dictionary(&mut dict);
            assert_eq!(dlen, 512, "wbits={wbits}");
            assert_eq!(&dict[..dlen], &payload[payload.len() - 512..]);

            // Reset restores the automatic window cap for a subsequent larger stream.
            dec.reset();
            let comp15 = etf_zlib_compress(&payload, 6).expect("wbits=15 compress");
            let s3 = dec.step(&comp15, &mut out).expect("wbits=15 inflate");
            assert_eq!(s3.produced, payload.len());
            let dlen15 = dec.get_dictionary(&mut dict);
            assert_eq!(dlen15, payload.len(), "wbits={wbits} after reset");
        }
    }
}

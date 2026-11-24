//! 100% safe pure-Rust `zlib-rs` owner for stateful `zlib:deflate*` and
//! compressed-ETF (`term_to_binary/2 [compressed]`) streams (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use std::os::raw::c_int;

use zlib_rs::{
    Deflate, DeflateConfig, DeflateError, DeflateFlush as RsFlush, Method, Status, Strategy,
};

/// Flush mode for a `deflate` call, mirroring zlib's flush constants.
#[derive(Clone, Copy)]
pub(crate) enum DeflateFlush {
    /// `Z_NO_FLUSH`: feed input while keeping the current compression block.
    None,
    /// `Z_SYNC_FLUSH`: flush to a byte boundary with a sync marker, keep open.
    Sync,
    /// `Z_FULL_FLUSH`: like sync but also resets the dictionary.
    Full,
    /// `Z_FINISH`: complete the stream (header trailer / checksum).
    Finish,
}

impl DeflateFlush {
    const fn to_zlib_rs(self) -> RsFlush {
        match self {
            DeflateFlush::None => RsFlush::NoFlush,
            DeflateFlush::Sync => RsFlush::SyncFlush,
            DeflateFlush::Full => RsFlush::FullFlush,
            DeflateFlush::Finish => RsFlush::Finish,
        }
    }
}

/// Exact zlib initialization result needed by OTP's private NIF boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeflateInitError {
    Stream,
}

/// The exact zlib result of one bounded `deflate` invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeflateStepStatus {
    Ok,
    StreamEnd,
    Buffer,
    StreamError,
    DataError,
    MemoryError,
}

impl DeflateStepStatus {
    const fn from_result(res: Result<Status, DeflateError>) -> Self {
        match res {
            Ok(Status::Ok) => Self::Ok,
            Ok(Status::StreamEnd) => Self::StreamEnd,
            Ok(Status::BufError) => Self::Buffer,
            Err(DeflateError::StreamError) => Self::StreamError,
            Err(DeflateError::DataError) => Self::DataError,
            Err(DeflateError::MemError) => Self::MemoryError,
        }
    }
}

/// Work completed in exactly one `zlib-rs` deflate call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeflateStep {
    pub(crate) consumed: usize,
    pub(crate) produced: usize,
    pub(crate) status: DeflateStepStatus,
}

/// A Rust slice cannot be represented by zlib's 32-bit extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DeflateStepExtent;

fn strategy_from_c_int(strategy: c_int) -> Option<Strategy> {
    Some(match strategy {
        0 => Strategy::Default,
        1 => Strategy::Filtered,
        2 => Strategy::HuffmanOnly,
        3 => Strategy::Rle,
        4 => Strategy::Fixed,
        _ => return None,
    })
}

fn validate_window_bits(window_bits: c_int) -> Option<c_int> {
    if (-15..=-9).contains(&window_bits)
        || (8..=15).contains(&window_bits)
        || (25..=31).contains(&window_bits)
    {
        Some(window_bits)
    } else {
        None
    }
}

/// A live pure-Rust deflate stream, owned exclusively by one `CoreZlibRes`.
pub(crate) struct RawDeflate {
    inner: Deflate,
    /// Tracks whether un-finished data was fed/emitted so `end()` matches zlib's
    /// `Z_DATA_ERROR` for streams ended before `Finish` completes.
    stream_active: bool,
}

impl RawDeflate {
    /// Initialise a deflate stream in safe pure Rust (`zlib-rs`).
    ///
    /// Pre-validates every parameter so `Deflate::new_with_config` never panics
    /// on malformed caller arguments.
    pub(crate) fn new(
        level: c_int,
        window_bits: c_int,
        mem_level: c_int,
        strategy: c_int,
    ) -> Result<Self, DeflateInitError> {
        let norm_level = if level == -1 {
            6
        } else if (0..=9).contains(&level) {
            level
        } else {
            return Err(DeflateInitError::Stream);
        };
        let Some(window_bits) = validate_window_bits(window_bits) else {
            return Err(DeflateInitError::Stream);
        };
        if !(1..=9).contains(&mem_level) {
            return Err(DeflateInitError::Stream);
        }
        let Some(strategy) = strategy_from_c_int(strategy) else {
            return Err(DeflateInitError::Stream);
        };
        let config = DeflateConfig {
            level: norm_level,
            method: Method::Deflated,
            window_bits,
            mem_level,
            strategy,
        };
        Ok(Self {
            inner: Deflate::new_with_config(config),
            stream_active: false,
        })
    }

    /// Set a preset compression dictionary (valid right after `new` or `reset`).
    pub(crate) fn set_dictionary(&mut self, dict: &[u8]) -> DeflateStepStatus {
        if u32::try_from(dict.len()).is_err() {
            return DeflateStepStatus::StreamError;
        }
        match self.inner.set_dictionary(dict) {
            Ok(_) => DeflateStepStatus::Ok,
            Err(e) => DeflateStepStatus::from_result(Err(e)),
        }
    }

    /// Run one bounded deflate step over `input` into `output`.
    pub(crate) fn step(
        &mut self,
        input: &[u8],
        output: &mut [u8],
        flush: DeflateFlush,
    ) -> Result<DeflateStep, DeflateStepExtent> {
        if u32::try_from(input.len()).is_err() || u32::try_from(output.len()).is_err() {
            return Err(DeflateStepExtent);
        }
        let in_before = self.inner.total_in();
        let out_before = self.inner.total_out();
        let res = self.inner.compress(input, output, flush.to_zlib_rs());
        let consumed = (self.inner.total_in() - in_before) as usize;
        let produced = (self.inner.total_out() - out_before) as usize;
        if matches!(res, Ok(Status::StreamEnd)) {
            self.stream_active = false;
        } else if consumed > 0 || produced > 0 {
            self.stream_active = true;
        }
        Ok(DeflateStep {
            consumed,
            produced,
            status: DeflateStepStatus::from_result(res),
        })
    }

    /// Change compression level/strategy on a live stream.
    pub(crate) fn params(&mut self, level: c_int, strategy: c_int) -> DeflateStepStatus {
        if !(level == -1 || (0..=9).contains(&level)) || strategy_from_c_int(strategy).is_none() {
            return DeflateStepStatus::StreamError;
        }
        DeflateStepStatus::from_result(self.inner.set_level(level))
    }

    /// Reset the stream to its post-`deflateInit` state.
    pub(crate) fn reset(&mut self) -> Result<(), ()> {
        self.inner.reset();
        self.stream_active = false;
        Ok(())
    }

    /// End the stream and report `DataError` if ended before completion.
    pub(crate) fn end(self) -> DeflateStepStatus {
        if self.stream_active {
            DeflateStepStatus::DataError
        } else {
            DeflateStepStatus::Ok
        }
    }
}

/// Compresses `input` with zlib framing at `level` (`1..=9`) for `term_to_binary/2 [compressed]`.
pub(crate) fn etf_zlib_compress(input: &[u8], level: u8) -> Option<Vec<u8>> {
    let lvl = i32::from(level.clamp(1, 9));
    let mut enc = Deflate::new(lvl, true, 15);
    let mut out = Vec::with_capacity(input.len().min(4096) + 32);
    let mut offset = 0usize;
    let mut buf = [0u8; 16 * 1024];
    loop {
        let in_before = enc.total_in();
        let out_before = enc.total_out();
        let flush = if offset == input.len() {
            RsFlush::Finish
        } else {
            RsFlush::NoFlush
        };
        let status = enc.compress(&input[offset..], &mut buf, flush).ok()?;
        let consumed = (enc.total_in() - in_before) as usize;
        let produced = (enc.total_out() - out_before) as usize;
        offset += consumed;
        out.extend_from_slice(&buf[..produced]);
        if status == Status::StreamEnd {
            return Some(out);
        }
        if consumed == 0 && produced == 0 && status == Status::BufError && offset == input.len() {
            // Try finishing again if buffer stalled.
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zlib_inflate::{InflateStatus, RawInflate};

    #[test]
    fn bounded_steps_keep_exact_cursors_and_roundtrip() {
        let input: Vec<u8> = (0..200).map(|index| (index * 31) as u8).collect();
        let mut encoder = RawDeflate::new(6, 15, 8, 0).expect("valid zlib stream");
        let mut compressed = Vec::new();
        let mut offset = 0;
        let mut finished = false;
        for _ in 0..1000 {
            let end = (offset + 17).min(input.len());
            let flush = if offset == input.len() {
                DeflateFlush::Finish
            } else {
                DeflateFlush::None
            };
            let mut output = [0u8; 11];
            let step = encoder
                .step(&input[offset..end], &mut output, flush)
                .expect("bounded windows fit zlib extents");
            assert!(step.consumed <= end - offset);
            assert!(step.produced <= output.len());
            compressed.extend_from_slice(&output[..step.produced]);
            offset += step.consumed;
            if step.status == DeflateStepStatus::StreamEnd {
                finished = true;
                break;
            }
            assert!(
                step.consumed != 0 || step.produced != 0,
                "bounded deflate made no progress"
            );
        }
        assert!(finished, "bounded deflate did not finish");
        assert_eq!(offset, input.len());

        let mut decoder = RawInflate::new(15).unwrap();
        let mut decoded = vec![0u8; 512];
        let step = decoder.step(&compressed, &mut decoded).unwrap();
        assert_eq!(step.status, InflateStatus::StreamEnd);
        assert_eq!(&decoded[..step.produced], input.as_slice());
        assert_eq!(encoder.end(), DeflateStepStatus::Ok);
    }

    #[test]
    fn explicit_end_reports_unfinished_stream() {
        let mut encoder = RawDeflate::new(6, 15, 8, 0).expect("valid zlib stream");
        let mut output = [0u8; 64];
        let step = encoder
            .step(b"unfinished", &mut output, DeflateFlush::None)
            .expect("bounded windows fit zlib extents");
        assert_eq!(step.consumed, b"unfinished".len());
        assert_eq!(encoder.end(), DeflateStepStatus::DataError);
    }

    #[test]
    fn invalid_init_args_and_params_return_stream_error_without_panicking() {
        assert_eq!(
            RawDeflate::new(6, 15, 8, 99).err(),
            Some(DeflateInitError::Stream)
        );
        assert_eq!(
            RawDeflate::new(6, 24, 8, 0).err(),
            Some(DeflateInitError::Stream)
        );
        assert_eq!(
            RawDeflate::new(6, 15, 0, 0).err(),
            Some(DeflateInitError::Stream)
        );
        assert_eq!(
            RawDeflate::new(99, 15, 8, 0).err(),
            Some(DeflateInitError::Stream)
        );

        let mut encoder = RawDeflate::new(6, 15, 8, 0).expect("valid zlib stream");
        assert_eq!(encoder.params(1, 0), DeflateStepStatus::Ok);
        assert_eq!(encoder.params(99, 0), DeflateStepStatus::StreamError);
        assert_eq!(encoder.params(1, 99), DeflateStepStatus::StreamError);
    }
}

//! 100% safe pure-Rust `zlib-rs` owner for stateful `zlib:deflate*` and
//! compressed-ETF (`term_to_binary/2 [compressed]`) streams (`#![forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use std::os::raw::c_int;

use zlib_rs::{
    Deflate, DeflateConfig, DeflateError, DeflateFlush as RsFlush, Method, Status, Strategy,
};

use crate::checksum::adler32_update;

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeflateFraming {
    Raw,
    Zlib,
    Gzip,
}

enum ChecksumState {
    None,
    Zlib { adler: u32 },
    Gzip { crc: crc32fast::Hasher, isize: u32 },
}

impl ChecksumState {
    fn new(framing: DeflateFraming) -> Self {
        match framing {
            DeflateFraming::Raw => Self::None,
            DeflateFraming::Zlib => Self::Zlib { adler: 1 },
            DeflateFraming::Gzip => Self::Gzip {
                crc: crc32fast::Hasher::new(),
                isize: 0,
            },
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        match self {
            Self::None => {}
            Self::Zlib { adler } => {
                *adler = adler32_update(*adler, bytes);
            }
            Self::Gzip { crc, isize } => {
                crc.update(bytes);
                *isize = isize.wrapping_add(bytes.len() as u32);
            }
        }
    }

    fn trailer(&self) -> ([u8; 8], usize) {
        let mut out = [0u8; 8];
        match self {
            Self::None => (out, 0),
            Self::Zlib { adler } => {
                out[..4].copy_from_slice(&adler.to_be_bytes());
                (out, 4)
            }
            Self::Gzip { crc, isize } => {
                let sum = crc.clone().finalize();
                out[..4].copy_from_slice(&sum.to_le_bytes());
                out[4..8].copy_from_slice(&isize.to_le_bytes());
                (out, 8)
            }
        }
    }
}

fn framing_and_abs_wbits(window_bits: c_int) -> (DeflateFraming, c_int) {
    if window_bits < 0 {
        (DeflateFraming::Raw, -window_bits)
    } else if window_bits >= 24 {
        (DeflateFraming::Gzip, window_bits - 16)
    } else {
        // zlib promotes `window_bits == 8` to a 9-bit deflate window internally.
        (DeflateFraming::Zlib, window_bits.max(9))
    }
}

/// A live pure-Rust deflate stream, owned exclusively by one `CoreZlibRes`.
pub(crate) struct RawDeflate {
    inner: Deflate,
    config: DeflateConfig,
    framing: DeflateFraming,
    abs_wbits: c_int,
    window_cap: usize,
    /// Sliding history of uncompressed input bytes (plus any preset dictionary),
    /// bounded by `1 << abs_wbits` and cleared on `Full` flush or `reset`.
    window: Vec<u8>,
    checksum: ChecksumState,
    /// Tracks whether a preset dictionary was installed since init/reset.
    has_dictionary: bool,
    /// Tracks whether un-finished data was fed/emitted so `end()` matches zlib's
    /// `Z_DATA_ERROR` for streams ended before `Finish` completes.
    stream_active: bool,
    /// True once the initial framed `Deflate` has written bytes (zlib/gzip header
    /// already emitted onto the wire).
    header_emitted: bool,
    /// True when the encoder sits at a byte-aligned `Sync`/`Full` flush boundary
    /// with no unflushed input buffered inside `inner`.
    flushed_aligned: bool,
    /// True after `params` has swapped a framed zlib/gzip stream mid-stream onto
    /// a raw deflate encoder (`window_bits = -abs_wbits`), so `Finish` must
    /// append the framing trailer (4B BE Adler-32 or 8B LE CRC32+ISIZE).
    raw_bridged: bool,
    pending_trailer: [u8; 8],
    pending_trailer_pos: usize,
    pending_trailer_len: usize,
    finished: bool,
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
        let (framing, abs_wbits) = framing_and_abs_wbits(window_bits);
        let window_cap = 1usize << (abs_wbits as usize);
        Ok(Self {
            inner: Deflate::new_with_config(config),
            config,
            framing,
            abs_wbits,
            window_cap,
            window: Vec::new(),
            checksum: ChecksumState::new(framing),
            has_dictionary: false,
            stream_active: false,
            header_emitted: false,
            flushed_aligned: false,
            raw_bridged: false,
            pending_trailer: [0u8; 8],
            pending_trailer_pos: 0,
            pending_trailer_len: 0,
            finished: false,
        })
    }

    fn push_window(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.window_cap == 0 {
            return;
        }
        if bytes.len() >= self.window_cap {
            self.window.clear();
            self.window
                .extend_from_slice(&bytes[bytes.len() - self.window_cap..]);
            return;
        }
        let total = self.window.len() + bytes.len();
        if total > self.window_cap {
            let drop_n = total - self.window_cap;
            self.window.drain(..drop_n);
        }
        self.window.extend_from_slice(bytes);
    }

    /// Set a preset compression dictionary (valid right after `new` or `reset`).
    pub(crate) fn set_dictionary(&mut self, dict: &[u8]) -> DeflateStepStatus {
        if u32::try_from(dict.len()).is_err() {
            return DeflateStepStatus::StreamError;
        }
        match self.inner.set_dictionary(dict) {
            Ok(_) => {
                self.has_dictionary = true;
                self.push_window(dict);
                DeflateStepStatus::Ok
            }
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
        if self.pending_trailer_pos < self.pending_trailer_len {
            if output.is_empty() {
                return Ok(DeflateStep {
                    consumed: 0,
                    produced: 0,
                    status: DeflateStepStatus::Buffer,
                });
            }
            let rem = self.pending_trailer_len - self.pending_trailer_pos;
            let take = rem.min(output.len());
            output[..take].copy_from_slice(
                &self.pending_trailer[self.pending_trailer_pos..self.pending_trailer_pos + take],
            );
            self.pending_trailer_pos += take;
            let status = if self.pending_trailer_pos == self.pending_trailer_len {
                self.stream_active = false;
                self.finished = true;
                DeflateStepStatus::StreamEnd
            } else {
                DeflateStepStatus::Ok
            };
            return Ok(DeflateStep {
                consumed: 0,
                produced: take,
                status,
            });
        }
        if self.finished {
            return Ok(DeflateStep {
                consumed: 0,
                produced: 0,
                status: DeflateStepStatus::StreamError,
            });
        }
        let in_before = self.inner.total_in();
        let out_before = self.inner.total_out();
        let res = self.inner.compress(input, output, flush.to_zlib_rs());
        let consumed = (self.inner.total_in() - in_before) as usize;
        let mut produced = (self.inner.total_out() - out_before) as usize;
        if consumed > 0 {
            self.push_window(&input[..consumed]);
            self.checksum.update(&input[..consumed]);
        }
        if produced > 0 {
            self.header_emitted = true;
        }
        let mut status = DeflateStepStatus::from_result(res);
        match flush {
            DeflateFlush::None => {
                if consumed > 0 || produced > 0 {
                    self.flushed_aligned = false;
                }
            }
            DeflateFlush::Sync | DeflateFlush::Full => {
                if matches!(res, Ok(Status::Ok))
                    && consumed == input.len()
                    && produced < output.len()
                {
                    self.flushed_aligned = true;
                    if matches!(flush, DeflateFlush::Full) {
                        self.window.clear();
                    }
                } else if consumed > 0 || produced > 0 {
                    self.flushed_aligned = false;
                }
            }
            DeflateFlush::Finish => {
                self.flushed_aligned = false;
                if matches!(res, Ok(Status::StreamEnd)) && self.raw_bridged {
                    let (trailer, tlen) = self.checksum.trailer();
                    let space = output.len().saturating_sub(produced);
                    let take = tlen.min(space);
                    output[produced..produced + take].copy_from_slice(&trailer[..take]);
                    produced += take;
                    if take < tlen {
                        self.pending_trailer = trailer;
                        self.pending_trailer_pos = take;
                        self.pending_trailer_len = tlen;
                        self.stream_active = true;
                        status = DeflateStepStatus::Ok;
                    } else {
                        self.stream_active = false;
                        self.finished = true;
                    }
                }
            }
        }
        if status == DeflateStepStatus::StreamEnd {
            self.stream_active = false;
            self.finished = true;
        } else if consumed > 0 || produced > 0 {
            self.stream_active = true;
        }
        Ok(DeflateStep {
            consumed,
            produced,
            status,
        })
    }

    /// Change compression level/strategy on a live stream.
    ///
    /// Before any header or dictionary has been processed, re-initialises the
    /// framed `zlib-rs` stream directly with `(level, strategy)`. After a
    /// byte-aligned `Sync`/`Full` flush (which OTP's `zlib:deflateParams/3`
    /// always performs before calling the NIF), swaps `self.inner` to a raw
    /// `Deflate` (`window_bits = -abs_wbits`, updated `level`/`strategy`,
    /// seeded with the tracked sliding input window via `set_dictionary`) and
    /// appends the framing trailer on `Finish`. Returns `Buffer` if unflushed
    /// input remains.
    pub(crate) fn params(&mut self, level: c_int, strategy: c_int) -> DeflateStepStatus {
        let norm_level = if level == -1 {
            6
        } else if (0..=9).contains(&level) {
            level
        } else {
            return DeflateStepStatus::StreamError;
        };
        let Some(strategy) = strategy_from_c_int(strategy) else {
            return DeflateStepStatus::StreamError;
        };
        if self.finished || self.pending_trailer_pos < self.pending_trailer_len {
            return DeflateStepStatus::StreamError;
        }
        if !self.header_emitted
            && !self.has_dictionary
            && self.inner.total_in() == 0
            && self.inner.total_out() == 0
        {
            self.config.level = norm_level;
            self.config.strategy = strategy;
            self.inner = Deflate::new_with_config(self.config);
            return DeflateStepStatus::Ok;
        }
        if norm_level == self.config.level && strategy == self.config.strategy {
            return DeflateStepStatus::Ok;
        }
        if self.flushed_aligned {
            let raw_config = DeflateConfig {
                level: norm_level,
                method: Method::Deflated,
                window_bits: -self.abs_wbits,
                mem_level: self.config.mem_level,
                strategy,
            };
            let mut next = Deflate::new_with_config(raw_config);
            if !self.window.is_empty() && next.set_dictionary(&self.window).is_err() {
                return DeflateStepStatus::StreamError;
            }
            self.inner = next;
            self.config.level = norm_level;
            self.config.strategy = strategy;
            if self.framing != DeflateFraming::Raw {
                self.raw_bridged = true;
            }
            return DeflateStepStatus::Ok;
        }
        // Unflushed input (or un-emitted preset-dictionary header): `zlib-rs`
        // can still update `level` directly when `Strategy::Default` is active,
        // otherwise report `Z_BUF_ERROR` until the caller flushes to a byte
        // boundary.
        if !self.raw_bridged
            && strategy == Strategy::Default
            && self.config.strategy == Strategy::Default
        {
            let status = DeflateStepStatus::from_result(self.inner.set_level(norm_level));
            if status == DeflateStepStatus::Ok {
                self.config.level = norm_level;
            }
            return status;
        }
        DeflateStepStatus::Buffer
    }

    /// Reset the stream, clearing window, checksum, dictionary, and pending
    /// framing state. Infallible; the current configuration (including any
    /// `params` level/strategy update) is retained for the reused codec.
    pub(crate) fn reset(&mut self) {
        self.inner = Deflate::new_with_config(self.config);
        self.window.clear();
        self.checksum = ChecksumState::new(self.framing);
        self.has_dictionary = false;
        self.stream_active = false;
        self.header_emitted = false;
        self.flushed_aligned = false;
        self.raw_bridged = false;
        self.pending_trailer_pos = 0;
        self.pending_trailer_len = 0;
        self.finished = false;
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
            // Finish stalled with all input consumed and zero progress: the
            // stream cannot complete, so report failure instead of looping.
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
        assert_eq!(step.consumed, compressed.len());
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

    #[test]
    fn params_applies_strategy_after_sync_flush_across_all_framings_and_dict() {
        let part1 = b"prefix dictionary seed and repeated context ".repeat(20);
        let part2 = b"hello world ".repeat(100);
        let mut full_input = Vec::new();
        full_input.extend_from_slice(&part1);
        full_input.extend_from_slice(&part2);

        // 1. Zlib (15), Gzip (31), and Raw (-15): Sync -> params(1, huffman_only) -> Finish -> Inflate.
        for wbits in [15, 31, -15] {
            let mut enc = RawDeflate::new(6, wbits, 8, 0).expect("valid stream");
            let mut compressed = Vec::new();
            let mut buf = vec![0u8; 4096];

            // Initial empty Sync flush (as OTP `zlib:deflateParams/3` performs).
            let s0 = enc.step(&[], &mut buf, DeflateFlush::Sync).expect("sync 0");
            assert_eq!(s0.status, DeflateStepStatus::Ok);
            compressed.extend_from_slice(&buf[..s0.produced]);
            assert_eq!(enc.params(1, 2), DeflateStepStatus::Ok);

            // Feed part1 with Sync, then switch back to default, then Sync -> huffman_only for part2.
            let s1 = enc
                .step(&part1, &mut buf, DeflateFlush::Sync)
                .expect("sync 1");
            assert_eq!(s1.consumed, part1.len());
            compressed.extend_from_slice(&buf[..s1.produced]);
            assert_eq!(enc.params(6, 0), DeflateStepStatus::Ok);

            // Mid-stream switch back to (1, huffman_only) after Sync, then Finish into tiny 3-byte
            // output windows so trailer staging across output boundaries is exercised.
            let s2 = enc.step(&[], &mut buf, DeflateFlush::Sync).expect("sync 2");
            compressed.extend_from_slice(&buf[..s2.produced]);
            assert_eq!(enc.params(1, 2), DeflateStepStatus::Ok);

            let mut off = 0usize;
            let mut done = false;
            for _ in 0..5000 {
                let mut tiny = [0u8; 3];
                let flush = if off == part2.len() {
                    DeflateFlush::Finish
                } else {
                    DeflateFlush::None
                };
                let st = enc
                    .step(&part2[off..], &mut tiny, flush)
                    .expect("finish step");
                off += st.consumed;
                compressed.extend_from_slice(&tiny[..st.produced]);
                if st.status == DeflateStepStatus::StreamEnd {
                    done = true;
                    break;
                }
            }
            assert!(done, "wbits={wbits} did not finish");
            assert_eq!(off, part2.len());
            assert_eq!(enc.end(), DeflateStepStatus::Ok);

            // Inflate must recover the exact concatenated payload and validate checksums.
            let mut dec = RawInflate::new(wbits).expect("inflate");
            let mut decoded = vec![0u8; full_input.len() + 64];
            let ds = dec.step(&compressed, &mut decoded).expect("inflate step");
            assert_eq!(ds.status, InflateStatus::StreamEnd, "wbits={wbits}");
            assert_eq!(
                &decoded[..ds.produced],
                full_input.as_slice(),
                "wbits={wbits}"
            );
        }

        // 2. Verify huffman_only after Sync actually disables LZ77 matching vs default.
        let mut enc_def = RawDeflate::new(6, 15, 8, 0).unwrap();
        let mut enc_huff = RawDeflate::new(6, 15, 8, 0).unwrap();
        let mut out_def = vec![0u8; 4096];
        let mut out_huff = vec![0u8; 4096];
        let d0 = enc_def.step(&[], &mut out_def, DeflateFlush::Sync).unwrap();
        let h0 = enc_huff
            .step(&[], &mut out_huff, DeflateFlush::Sync)
            .unwrap();
        assert_eq!(enc_def.params(1, 0), DeflateStepStatus::Ok);
        assert_eq!(enc_huff.params(1, 2), DeflateStepStatus::Ok);
        let d1 = enc_def
            .step(&part2, &mut out_def[d0.produced..], DeflateFlush::Finish)
            .unwrap();
        let h1 = enc_huff
            .step(&part2, &mut out_huff[h0.produced..], DeflateFlush::Finish)
            .unwrap();
        assert_eq!(d1.status, DeflateStepStatus::StreamEnd);
        assert_eq!(h1.status, DeflateStepStatus::StreamEnd);
        assert!(
            h0.produced + h1.produced > (d0.produced + d1.produced) * 4,
            "huffman_only after Sync should skip LZ77 backrefs (huff={}, def={})",
            h0.produced + h1.produced,
            d0.produced + d1.produced
        );

        // 3. Preset-dictionary zlib stream: set_dictionary -> Sync -> params(1, huffman_only) -> Finish -> inflate.
        let dict = b"shared preset dictionary payload";
        let mut d_enc = RawDeflate::new(6, 15, 8, 0).unwrap();
        assert_eq!(d_enc.set_dictionary(dict), DeflateStepStatus::Ok);
        let mut d_comp = Vec::new();
        let mut dbuf = vec![0u8; 4096];
        let ds0 = d_enc.step(&part1, &mut dbuf, DeflateFlush::Sync).unwrap();
        d_comp.extend_from_slice(&dbuf[..ds0.produced]);
        assert_eq!(d_enc.params(1, 2), DeflateStepStatus::Ok);
        let ds1 = d_enc.step(&part2, &mut dbuf, DeflateFlush::Finish).unwrap();
        assert_eq!(ds1.status, DeflateStepStatus::StreamEnd);
        d_comp.extend_from_slice(&dbuf[..ds1.produced]);

        let mut d_dec = RawInflate::new(15).unwrap();
        let mut d_out = vec![0u8; full_input.len() + 64];
        let is0 = d_dec.step(&d_comp, &mut d_out).unwrap();
        assert_eq!(is0.status, InflateStatus::NeedDictionary);
        assert_eq!(d_dec.set_dictionary(dict), InflateStatus::Ok);
        let is1 = d_dec
            .step(&d_comp[is0.consumed..], &mut d_out[is0.produced..])
            .unwrap();
        assert_eq!(is1.status, InflateStatus::StreamEnd);
        assert_eq!(&d_out[..is0.produced + is1.produced], full_input.as_slice());

        // 4. Unflushed input returns `Buffer` rather than silently discarding strategy.
        let mut unflushed = RawDeflate::new(6, 15, 8, 0).unwrap();
        let mut scratch = [0u8; 256];
        let _ = unflushed
            .step(b"unflushed bytes", &mut scratch, DeflateFlush::None)
            .unwrap();
        assert_eq!(unflushed.params(1, 2), DeflateStepStatus::Buffer);
    }
}

//! Audited libz-sys owner for OTP's stateful `inflateInit2` modes.
//!
//! Pinned OTP passes the caller's `windowBits` directly to `inflateInit2`.
//! This includes raw mode, zlib or gzip framing, automatic framing, and the
//! minimum window size. The safe flate2 constructor does not preserve every
//! one of those values. This module owns one stable-address `z_stream` and
//! exposes only bounded calls and typed zlib outcomes.
//!
//! The `z_stream` allocation is zeroed and kept in a Box so zlib's internal
//! back-pointer remains valid. We never materialise a Rust `z_stream` value:
//! its zeroed function-pointer fields would be invalid typed values. zlib
//! substitutes its allocator callbacks during init. `next_in` and `next_out`
//! point into borrowed slices only for one FFI call and are cleared on every
//! return path. `inflateEnd` runs exactly once for each successful init.
#![allow(unsafe_code)]

use std::mem::{MaybeUninit, size_of};
use std::os::raw::c_int;

use libz_sys::{
    Bytef, Z_BUF_ERROR, Z_DATA_ERROR, Z_ERRNO, Z_MEM_ERROR, Z_NEED_DICT, Z_NO_FLUSH, Z_OK,
    Z_STREAM_END, Z_STREAM_ERROR, Z_VERSION_ERROR, inflate, inflateEnd, inflateInit2_,
    inflateReset, inflateSetDictionary, uInt, z_stream, zlibVersion,
};

// libz-sys leaves this stable zlib entry point commented out in its binding.
// OTP's zlib NIF uses it to report the decoder's current history window.
unsafe extern "C" {
    #[link_name = "inflateGetDictionary"]
    fn inflate_get_dictionary(
        strm: *mut z_stream,
        dictionary: *mut Bytef,
        dict_length: *mut uInt,
    ) -> c_int;
}

/// Exact result of zlib's `inflateInit2_` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InflateInitError {
    Stream,
    Memory,
    Version,
    Other,
}

/// Exact result of one zlib `inflate` or `inflateReset` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InflateStatus {
    Ok,
    StreamEnd,
    NeedDictionary,
    Buffer,
    StreamError,
    DataError,
    MemoryError,
    VersionError,
    Errno,
    Other,
}

impl InflateStatus {
    fn from_zlib(code: c_int) -> Self {
        match code {
            Z_OK => Self::Ok,
            Z_STREAM_END => Self::StreamEnd,
            Z_NEED_DICT => Self::NeedDictionary,
            Z_BUF_ERROR => Self::Buffer,
            Z_STREAM_ERROR => Self::StreamError,
            Z_DATA_ERROR => Self::DataError,
            Z_MEM_ERROR => Self::MemoryError,
            Z_VERSION_ERROR => Self::VersionError,
            Z_ERRNO => Self::Errno,
            _ => Self::Other,
        }
    }
}

/// Work completed in exactly one bounded zlib call. `adler` is the requested
/// preset dictionary checksum when `status` is `NeedDictionary`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InflateStep {
    pub(crate) consumed: usize,
    pub(crate) produced: usize,
    pub(crate) status: InflateStatus,
    pub(crate) adler: u32,
}

/// A Rust slice cannot fit in zlib's `uInt` extent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InflateStepExtent;

/// A live inflate `z_stream` with exclusive ownership.
pub(crate) struct RawInflate {
    strm: Box<MaybeUninit<z_stream>>,
    ended: bool,
}

// SAFETY: RawInflate exclusively owns the stable-address stream. Its borrowed
// next_in/next_out pointers are NULL between calls, and zlib's inflate state
// has no thread affinity. A move transfers only the Box pointer.
unsafe impl Send for RawInflate {}

impl RawInflate {
    /// Initialise with OTP's exact `windowBits`, including raw, gzip, and
    /// automatic framing values accepted by the host zlib library.
    pub(crate) fn new(window_bits: c_int) -> Result<Self, InflateInitError> {
        let mut strm: Box<MaybeUninit<z_stream>> = Box::new(MaybeUninit::zeroed());
        let p = strm.as_mut_ptr();
        // SAFETY: `p` is a zeroed heap-stable z_stream. NULL allocation
        // callbacks make zlib install its own allocator during init.
        let rc = unsafe {
            inflateInit2_(
                p,
                window_bits,
                zlibVersion(),
                size_of::<z_stream>() as c_int,
            )
        };
        if rc == Z_OK {
            Ok(Self { strm, ended: false })
        } else {
            // Failed init did not create a live stream to end.
            Err(match rc {
                Z_STREAM_ERROR => InflateInitError::Stream,
                Z_MEM_ERROR => InflateInitError::Memory,
                Z_VERSION_ERROR => InflateInitError::Version,
                _ => InflateInitError::Other,
            })
        }
    }

    /// Run exactly one `inflate(..., Z_NO_FLUSH)` invocation. The caller owns
    /// queue advancement and output publication. This function allocates
    /// nothing and retains neither borrowed slice after the call.
    pub(crate) fn step(
        &mut self,
        input: &[u8],
        output: &mut [u8],
    ) -> Result<InflateStep, InflateStepExtent> {
        let input_len = uInt::try_from(input.len()).map_err(|_| InflateStepExtent)?;
        let output_len = uInt::try_from(output.len()).map_err(|_| InflateStepExtent)?;
        let p = self.strm.as_mut_ptr();
        // SAFETY: both slices remain borrowed for this one call; all borrowed
        // pointers are cleared before returning, including zlib error paths.
        let (rc, remaining_input, remaining_output, adler) = unsafe {
            (*p).next_in = if input.is_empty() {
                std::ptr::null_mut()
            } else {
                input.as_ptr() as *mut Bytef
            };
            (*p).avail_in = input_len;
            (*p).next_out = if output.is_empty() {
                std::ptr::null_mut()
            } else {
                output.as_mut_ptr()
            };
            (*p).avail_out = output_len;
            let rc = inflate(p, Z_NO_FLUSH);
            let remaining_input = (*p).avail_in;
            let remaining_output = (*p).avail_out;
            let adler = (*p).adler as u32;
            (*p).next_in = std::ptr::null_mut();
            (*p).avail_in = 0;
            (*p).next_out = std::ptr::null_mut();
            (*p).avail_out = 0;
            (rc, remaining_input, remaining_output, adler)
        };
        Ok(InflateStep {
            consumed: (input_len - remaining_input) as usize,
            produced: (output_len - remaining_output) as usize,
            status: InflateStatus::from_zlib(rc),
            adler,
        })
    }

    /// Restore the stream to its post-init state without losing the selected
    /// `windowBits`. OTP uses this after `EOS_BEHAVIOR_RESET` and for
    /// `inflateReset_nif/1`.
    pub(crate) fn reset(&mut self) -> InflateStatus {
        let p = self.strm.as_mut_ptr();
        // SAFETY: only successfully initialised streams reach this method;
        // no input or output borrows are active between calls.
        InflateStatus::from_zlib(unsafe { inflateReset(p) })
    }

    /// Copy the current decoder history into OTP's 32 KiB dictionary buffer.
    /// The caller owns the buffer, and libz retains no pointer to it.
    pub(crate) fn get_dictionary(
        &mut self,
        output: &mut [u8; 32 * 1024],
    ) -> Result<usize, InflateStatus> {
        let p = self.strm.as_mut_ptr();
        let mut len: uInt = 0;
        // SAFETY: `p` is a live, exclusively borrowed stream. `output` is the
        // full maximum history window and remains writable for this call.
        let status = unsafe { inflate_get_dictionary(p, output.as_mut_ptr(), &mut len) };
        if status == Z_OK {
            Ok(len as usize)
        } else {
            Err(InflateStatus::from_zlib(status))
        }
    }

    /// Install the preset dictionary after zlib reports `Z_NEED_DICT`.
    /// libz copies the borrowed bytes and retains no Rust pointer.
    pub(crate) fn set_dictionary(&mut self, bytes: &[u8]) -> InflateStatus {
        let Ok(len) = uInt::try_from(bytes.len()) else {
            return InflateStatus::StreamError;
        };
        let p = self.strm.as_mut_ptr();
        // SAFETY: `p` is the exclusively borrowed live decoder. `bytes`
        // remains valid for the call and zlib copies its dictionary window.
        InflateStatus::from_zlib(unsafe { inflateSetDictionary(p, bytes.as_ptr(), len) })
    }

    /// End the stream once and return the exact zlib status. Consuming the
    /// owner prevents a codec call after the stream has been freed.
    #[cfg(test)]
    pub(crate) fn end(mut self) -> InflateStatus {
        self.ended = true;
        let p = self.strm.as_mut_ptr();
        // SAFETY: this owner holds one successfully initialised stream, with
        // no borrowed input or output remaining between codec calls.
        InflateStatus::from_zlib(unsafe { inflateEnd(p) })
    }
}

impl Drop for RawInflate {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        let p = self.strm.as_mut_ptr();
        // SAFETY: only `new` constructs a live RawInflate, and Drop runs once.
        unsafe {
            let _ = inflateEnd(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn exact_window_modes_and_bounded_steps_clear_borrowed_pointers() {
        assert!(RawInflate::new(8).is_ok());
        assert!(RawInflate::new(-8).is_ok());
        assert!(RawInflate::new(47).is_ok());

        let input: Vec<u8> = (0..200).map(|index| (index * 17) as u8).collect();
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&input).unwrap();
        let compressed = encoder.finish().unwrap();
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
            // SAFETY: this audited module reads only pointer/extent fields
            // after `step` has cleared them.
            unsafe {
                let stream = decoder.strm.as_ptr();
                assert!((*stream).next_in.is_null());
                assert_eq!((*stream).avail_in, 0);
                assert!((*stream).next_out.is_null());
                assert_eq!((*stream).avail_out, 0);
            }
            decoded.extend_from_slice(&output[..step.produced]);
            offset += step.consumed;
            if step.status == InflateStatus::StreamEnd {
                finished = true;
                break;
            }
            assert!(
                step.consumed != 0 || step.produced != 0,
                "bounded inflate made no progress"
            );
        }
        assert!(finished, "bounded inflate did not finish");
        assert_eq!(decoded, input);
        assert_eq!(offset, compressed.len());
        assert_eq!(decoder.end(), InflateStatus::Ok);
    }

    #[test]
    fn dictionary_reads_the_live_partial_decode_window() {
        let input = b"dictionary-window-payload".repeat(2_000);
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(&input).unwrap();
        let compressed = encoder.finish().unwrap();
        let mut decoder = RawInflate::new(15).unwrap();
        let mut window = [0; 32 * 1024];
        assert_eq!(decoder.get_dictionary(&mut window), Ok(0));

        let mut decoded = Vec::new();
        let mut offset = 0;
        while decoded.is_empty() {
            let end = (offset + 40).min(compressed.len());
            let mut output = [0; 8 * 1024];
            let step = decoder.step(&compressed[offset..end], &mut output).unwrap();
            offset += step.consumed;
            decoded.extend_from_slice(&output[..step.produced]);
            assert_ne!(step.status, InflateStatus::StreamEnd);
            assert!(step.consumed != 0 || step.produced != 0);
        }
        let len = decoder.get_dictionary(&mut window).unwrap();
        assert_eq!(&window[..len], decoded.as_slice());
    }
}

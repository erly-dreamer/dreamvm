//! Coverage for the [`FprofError`] variants the inline parser
//! tests cannot reach (`Io`, `Framing`, `Etf`).
//!
//! Each variant is exercised through the public surface:
//! - `Io`: via `open` against a path that does not exist.
//! - `Framing`: via `parse` with truncated framing bytes.
//! - `Etf`: via `parse` with a valid frame header pointing
//!   at non-ETF body bytes.

use std::path::PathBuf;

use erly_trace::events::TraceError;
use erly_trace::fprof::{FprofError, open, parse};

#[test]
fn io_error_for_missing_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path: PathBuf = dir.path().join("missing-fixture.trace");
    let err = open(&path).expect_err("expected Io error for missing file");
    match err {
        FprofError::Io { path: p, source } => {
            assert_eq!(p, path);
            assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
        }
        other => panic!("expected Io, got {other:?}"),
    }
}

#[test]
fn framing_error_for_truncated_header() {
    // Op byte plus 2 of the 4 size bytes: not enough for the 5-byte
    // header. The framing layer reports a truncated header, which
    // parse wraps in FprofError::Framing.
    let bytes = vec![0x00, 0x00, 0x00];
    let err = parse(&bytes).expect_err("expected Framing error for truncated header");
    match err {
        FprofError::Framing {
            frame_index: 0,
            source,
        } => assert_eq!(*source, TraceError::TruncatedFrameHeader { remaining: 3 }),
        other => panic!("expected Framing, got {other:?}"),
    }
}

#[test]
fn etf_error_for_invalid_body() {
    // Op=0 (term frame), size=4, body = 4 bytes that are not
    // a valid ETF blob (no 131 prefix, no recognisable tag).
    let mut bytes = vec![0x00];
    bytes.extend_from_slice(&4u32.to_be_bytes());
    bytes.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    let err = parse(&bytes).expect_err("expected Etf error for invalid body");
    match err {
        FprofError::Etf {
            frame_index: 0,
            source,
        } => assert_eq!(source, erly_etf::DecodeError::BadVersionByte(0xFF)),
        other => panic!("expected Etf, got {other:?}"),
    }
}

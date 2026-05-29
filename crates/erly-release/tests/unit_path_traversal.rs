//! Path-traversal rejection tests.
//!
//! Any tarball entry containing `..` path components or an absolute path
//! must surface as `ReleaseError::PathTraversal`. This is the one
//! security-adjacent check the trust model mandates (see scope doc).
//!
//! The crate never writes to disk, but downstream consumers that treat
//! our exposed path strings as filesystem paths must not be surprised by
//! `..`. Rejecting at the parser boundary is cheap and principled.
//!
//! # Construction note
//!
//! The Rust `tar` crate's builder sanitises paths, refusing to add entries
//! with `..` components or absolute paths. To test our rejection logic we
//! bypass the builder and craft raw ustar tar bytes by hand. The format is
//! straightforward: a 512-byte header block per entry (path in the first
//! 100 bytes, metadata, checksum) followed by 512-byte-aligned data blocks.

use erly_release::{ReleaseError, from_tarball_bytes};

// ---------------------------------------------------------------------------
// Raw ustar tar builder
// ---------------------------------------------------------------------------

/// Build a minimal ustar tar containing a single entry with the given path.
/// The data is a single zero byte so the data block is 512 bytes.
fn build_raw_tar_with_path(path: &str) -> Vec<u8> {
    // ustar header is 512 bytes.
    let mut header = [0u8; 512];

    // Path: first 100 bytes (name field).
    let path_bytes = path.as_bytes();
    let copy_len = path_bytes.len().min(99);
    header[..copy_len].copy_from_slice(&path_bytes[..copy_len]);

    // Mode (octal, 8 bytes at offset 100).
    header[100..108].copy_from_slice(b"0000644\0");

    // UID (8 bytes at 108).
    header[108..116].copy_from_slice(b"0000000\0");

    // GID (8 bytes at 116).
    header[116..124].copy_from_slice(b"0000000\0");

    // Size: 1 byte (octal, 12 bytes at 124).
    header[124..136].copy_from_slice(b"00000000001\0");

    // Modification time (octal, 12 bytes at 136).
    header[136..148].copy_from_slice(b"00000000000\0");

    // Checksum placeholder: 8 spaces at 148.
    header[148..156].copy_from_slice(b"        ");

    // Type flag: '0' = regular file (at 156).
    header[156] = b'0';

    // Magic: "ustar" at 257.
    header[257..263].copy_from_slice(b"ustar ");
    header[263] = b' ';

    // Compute checksum (unsigned sum of all 512 bytes, with checksum field as spaces).
    let checksum: u32 = header.iter().map(|&b| b as u32).sum();
    // Write checksum as 6 octal digits + NUL + space at 148.
    let checksum_str = format!("{:06o}\0 ", checksum);
    let cs_bytes = checksum_str.as_bytes();
    header[148..156].copy_from_slice(&cs_bytes[..8]);

    // Data block: 512 bytes (one byte of data, padded).
    let data_block = [0u8; 512];

    // End-of-archive: two zero 512-byte blocks.
    let eof_blocks = [0u8; 1024];

    let mut out = Vec::new();
    out.extend_from_slice(&header);
    out.extend_from_slice(&data_block);
    out.extend_from_slice(&eof_blocks);
    out
}

// ---------------------------------------------------------------------------
// `..` component tests
// ---------------------------------------------------------------------------

#[test]
fn test_dotdot_at_root() {
    let tar = build_raw_tar_with_path("../etc/passwd");
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::PathTraversal { .. }),
        "expected PathTraversal, got {err}"
    );
}

#[test]
fn test_dotdot_in_lib_path() {
    let tar = build_raw_tar_with_path("lib/../etc/passwd");
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::PathTraversal { .. }),
        "expected PathTraversal, got {err}"
    );
}

#[test]
fn test_dotdot_at_end() {
    let tar = build_raw_tar_with_path("lib/myapp-1.0/..");
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::PathTraversal { .. }),
        "expected PathTraversal, got {err}"
    );
}

#[test]
fn test_dotdot_nested_deep() {
    let tar = build_raw_tar_with_path("lib/myapp-1.0/ebin/../../secret");
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::PathTraversal { .. }),
        "expected PathTraversal, got {err}"
    );
}

// ---------------------------------------------------------------------------
// Absolute path tests
// ---------------------------------------------------------------------------

#[test]
fn test_absolute_path_root() {
    let tar = build_raw_tar_with_path("/etc/passwd");
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::PathTraversal { .. }),
        "expected PathTraversal, got {err}"
    );
}

#[test]
fn test_absolute_path_lib() {
    let tar = build_raw_tar_with_path("/lib/kernel-9.0/ebin/kernel.beam");
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::PathTraversal { .. }),
        "expected PathTraversal, got {err}"
    );
}

// ---------------------------------------------------------------------------
// Non-traversal paths must NOT trigger the error
// ---------------------------------------------------------------------------

#[test]
fn test_legitimate_path_no_traversal() {
    // A clean lib/ path passes the traversal check. Because the tarball has
    // no .rel file the walker continues past the entry and ultimately returns
    // RelFileMissing -- proving the entry was accepted, not rejected.
    let tar = build_raw_tar_with_path("lib/myapp-1.0/ebin/myapp.beam");
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelFileMissing),
        "clean path should fail with RelFileMissing (walker accepted the entry), got {err}"
    );
}

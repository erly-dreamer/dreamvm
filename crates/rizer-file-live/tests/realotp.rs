//! Real-OTP integration tests for `rizer-file-live`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-file-live --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips gracefully.
//!
//! Per the scope doc Definition of done:
//! - `read_file("/etc/hostname")` returns Ok with non-empty bytes ending in `\n`.
//! - `read_file("/nonexistent/xyzzy")` returns the typed Enoent error.
//! - `list_dir("/")` returns Ok with a non-empty list containing at least "etc".
//! - `read_file_info("/etc/hostname")` returns `FileType::Regular` with size > 0.

use std::time::Duration;

use rizer_file::{FileError, FileType, PosixError};
use rizer_file_live::{FileLive, FileLiveError};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};

fn connect_to_fixture(fixture: &OtpFixture) -> FileLive {
    fixture
        .connect_live_with_retry(
            "fileclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| FileLive::connect(local, peer, cookie, opts).ok(),
            |live| match live.read_file("/etc/hostname") {
                Ok(_) => SentinelStep::Ready,
                Err(FileLiveError::NodeDown { .. }) | Err(FileLiveError::RpcTimeout { .. }) => {
                    SentinelStep::Transient
                }
                Err(FileLiveError::Codec(FileError::Posix { .. })) => {
                    // enoent or eacces means the node is up and the BIF works;
                    // just the file doesn't exist on this platform.
                    SentinelStep::Ready
                }
                Err(e) => SentinelStep::Fatal(format!("read_file sentinel: {e:?}")),
            },
        )
        .expect("warmed FileLive within 10s")
}

/// End-to-end test: read_file / list_dir / read_file_info against a real OTP node.
#[test]
fn file_live_against_real_otp() {
    let spec = OtpNodeSpec::new("filetest");
    let fixture = match OtpFixture::start(&spec) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // -- read_file("/etc/hostname") -> Ok with non-empty bytes ending in '\n' --
    let bytes = live
        .read_file("/etc/hostname")
        .expect("read_file /etc/hostname");
    eprintln!("read_file /etc/hostname: {} bytes", bytes.len());
    assert!(!bytes.is_empty(), "/etc/hostname should be non-empty");
    assert_eq!(
        bytes.last().copied(),
        Some(b'\n'),
        "/etc/hostname should end with a newline"
    );

    // -- read_file("/nonexistent/xyzzy") -> typed Enoent error --
    let err = live
        .read_file("/nonexistent/xyzzy")
        .expect_err("expected Enoent for nonexistent file");
    eprintln!("read_file /nonexistent/xyzzy error: {err:?}");
    match err {
        FileLiveError::Codec(FileError::Posix { reason, .. }) => {
            assert_eq!(reason, PosixError::Enoent, "error should be Enoent");
        }
        other => panic!("expected Codec(Posix(Enoent)), got {other:?}"),
    }

    // -- list_dir("/") -> non-empty list containing "etc" --
    let entries = live.list_dir("/").expect("list_dir /");
    eprintln!("list_dir /: {} entries", entries.len());
    assert!(
        !entries.is_empty(),
        "list_dir('/') should return at least some entries"
    );
    assert!(
        entries.iter().any(|e| e == "etc"),
        "list_dir('/') should contain 'etc'; got: {entries:?}"
    );

    // -- read_file_info("/etc/hostname") -> FileType::Regular with size > 0 --
    let info = live
        .read_file_info("/etc/hostname")
        .expect("read_file_info /etc/hostname");
    eprintln!("read_file_info /etc/hostname: {info:?}");
    assert_eq!(
        info.file_type,
        FileType::Regular,
        "/etc/hostname should be a regular file"
    );
    assert!(
        info.size > 0,
        "/etc/hostname should have size > 0 (got {})",
        info.size
    );

    live.close();
}

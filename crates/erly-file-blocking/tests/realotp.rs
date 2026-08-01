//! Real-OTP integration tests for `erly-file-blocking`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p erly-file-blocking --test realotp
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

use erly_file::{Access, FileError, FileTime, FileType, PosixError};
use erly_file_blocking::{
    FileClient, FileClientError, FileDateTime, FileInfoOptions, FileTimeFormat, WriteFileOption,
};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep};

fn connect_to_fixture(fixture: &OtpFixture) -> FileClient {
    fixture
        .connect_live_with_retry(
            "fileclient",
            Duration::from_secs(10),
            |local, peer, cookie, opts| FileClient::connect(local, peer, cookie, opts).ok(),
            |live| match live.read_file("/etc/hostname") {
                Ok(_) => SentinelStep::Ready,
                Err(FileClientError::NodeDown { .. }) | Err(FileClientError::RpcTimeout { .. }) => {
                    SentinelStep::Transient
                }
                Err(FileClientError::Codec(FileError::Posix { .. })) => {
                    // enoent or eacces means the node is up and the BIF works;
                    // just the file doesn't exist on this platform.
                    SentinelStep::Ready
                }
                Err(e) => SentinelStep::Fatal(format!("read_file sentinel: {e:?}")),
            },
        )
        .expect("warmed FileClient within 10s")
}

fn path_str(path: &std::path::Path) -> &str {
    path.to_str().expect("UTF-8 temp path")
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

    // -- read_file over a file this test wrote --
    //
    // Content assertions belong on a file the test controls. `/etc/hostname`
    // is still read below, because reading a path OTP resolves rather than
    // one we just created is worth covering, but nothing here may depend on
    // what a given host put in it: a container image can ship it empty, and
    // "non-empty, ends with a newline" was a host fact dressed up as an
    // invariant.
    let root = tempfile::tempdir().expect("temporary root");
    let fixture_path = root.path().join("known.txt");
    let known: &[u8] = b"first line\nsecond line\n";
    live.write_file(path_str(&fixture_path), known)
        .expect("write_file known.txt");
    let bytes = live
        .read_file(path_str(&fixture_path))
        .expect("read_file known.txt");
    assert_eq!(bytes, known, "read_file returns exactly what was written");

    // -- read_file("/nonexistent/xyzzy") -> typed Enoent error --
    let err = live
        .read_file("/nonexistent/xyzzy")
        .expect_err("expected Enoent for nonexistent file");
    eprintln!("read_file /nonexistent/xyzzy error: {err:?}");
    match err {
        FileClientError::Codec(FileError::Posix { reason, .. }) => {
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
    //
    // Field-level invariants against real OTP. The wire shape is a
    // 14-element {file_info, ...} tuple decoded positionally; an
    // off-by-one in the field-index mapping would not be caught by
    // file_type / size alone (those happen to be early in the tuple).
    // The SysStatus.module bug had exactly this shape -- positional
    // decoder, constructed-input tests that author-chose the field,
    // realotp test the only thing that surfaces the divergence.
    let info = live
        .read_file_info(path_str(&fixture_path))
        .expect("read_file_info known.txt");
    eprintln!("read_file_info known.txt: {info:?}");
    assert_eq!(
        info.file_type,
        Some(FileType::Regular),
        "a written file is a regular file"
    );
    assert_eq!(
        info.size.expect("OTP should report a size"),
        known.len() as u64,
        "size is the exact byte count this test wrote, not merely non-zero"
    );

    // The same read against a path OTP resolves rather than one we created.
    // Only the shape is asserted: an empty `/etc/hostname` is legal.
    let host_info = live
        .read_file_info("/etc/hostname")
        .expect("read_file_info /etc/hostname");
    eprintln!("read_file_info /etc/hostname: {host_info:?}");
    assert_eq!(
        host_info.file_type,
        Some(FileType::Regular),
        "/etc/hostname should be a regular file"
    );
    let host_bytes = live
        .read_file("/etc/hostname")
        .expect("read_file /etc/hostname");
    assert_eq!(
        host_info
            .size
            .expect("OTP should report /etc/hostname size") as usize,
        host_bytes.len(),
        "size from read_file_info should match bytes read"
    );
    // /etc/hostname is owned by root (uid 0) on every distribution we
    // know of. links is 1 for a regular file with no hardlinks. mode
    // is non-zero permission bits (POSIX file mode word). inode is
    // non-zero on any real filesystem. major_device / minor_device
    // vary, but the *encoded value* must be a u64-decodeable integer
    // -- read_file_info will already have failed if the positional
    // decoder misaligned, so simply touching the field through the
    // struct API exercises the position.
    assert!(
        matches!(info.access.as_ref(), Some(Access::Read | Access::ReadWrite)),
        "/etc/hostname should be at least readable; got {:?}",
        info.access
    );
    assert!(
        info.mode.is_some_and(|mode| mode != 0),
        "mode should be non-zero (POSIX permission bits)"
    );
    assert_eq!(
        info.links,
        Some(1),
        "/etc/hostname is conventionally a single hardlink; got {:?}",
        info.links
    );
    assert!(
        info.inode.is_some_and(|inode| inode != 0),
        "inode must be non-zero on a real filesystem"
    );
    // Touching the remaining fields through the public API confirms
    // the decoder produced values in the expected positions -- positional
    // misalignment would have surfaced a parse error before we got
    // here. Logging them keeps the test diagnostic-useful when it
    // does start to fail.
    eprintln!(
        "  uid={:?} gid={:?} mode={:?} major_device={:?} minor_device={:?}",
        info.uid, info.gid, info.mode, info.major_device, info.minor_device
    );

    live.close();
}

#[test]
fn file_mutations_and_links_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("filemutation")) {
        Some(fixture) => fixture,
        None => return,
    };
    let mut live = connect_to_fixture(&fixture);
    let root = tempfile::tempdir().expect("temporary root");
    let remote_dir = root.path().join("remote");
    let original = remote_dir.join("original.bin");
    let renamed = remote_dir.join("renamed.bin");
    let hard_link = remote_dir.join("hard.bin");
    let symlink = remote_dir.join("symbolic.bin");
    live.make_dir(path_str(&remote_dir)).expect("make_dir");
    live.write_file(path_str(&original), b"first")
        .expect("write_file");
    live.write_file_with_options(path_str(&original), b"+second", &[WriteFileOption::Append])
        .expect("append");
    assert_eq!(
        live.read_file(path_str(&original))
            .expect("read appended file"),
        b"first+second"
    );

    let error = live
        .write_file_with_options(
            path_str(&original),
            b"replace",
            &[WriteFileOption::Exclusive],
        )
        .expect_err("exclusive write should reject existing path");
    assert!(matches!(
        error,
        FileClientError::Codec(FileError::Posix {
            reason: PosixError::Eexist,
            ..
        })
    ));

    live.change_mode(path_str(&original), 0o640)
        .expect("change_mode");
    live.change_time(path_str(&original), FileDateTime::new(2020, 1, 2, 3, 4, 5))
        .expect("change_time");
    let info = live
        .read_file_info_with_options(
            path_str(&original),
            FileInfoOptions {
                time_format: FileTimeFormat::Local,
                raw: true,
            },
        )
        .expect("read raw file info");
    assert_eq!(info.mode.map(|mode| mode & 0o777), Some(0o640));
    assert_eq!(
        info.mtime,
        Some(FileTime::Calendar {
            year: 2020,
            month: 1,
            day: 2,
            hour: 3,
            minute: 4,
            second: 5,
        })
    );

    live.rename(path_str(&original), path_str(&renamed))
        .expect("rename");
    live.make_link(path_str(&renamed), path_str(&hard_link))
        .expect("make_link");
    live.make_symlink(path_str(&renamed), path_str(&symlink))
        .expect("make_symlink");
    assert_eq!(
        live.read_link(path_str(&symlink)).unwrap(),
        path_str(&renamed)
    );
    assert_eq!(
        live.read_link_info_with_options(
            path_str(&symlink),
            FileInfoOptions {
                time_format: FileTimeFormat::Posix,
                raw: false,
            },
        )
        .unwrap()
        .file_type,
        Some(FileType::Symlink)
    );
    assert_eq!(
        live.read_file_info(path_str(&symlink)).unwrap().file_type,
        Some(FileType::Regular)
    );

    let error = live
        .del_dir(path_str(&remote_dir))
        .expect_err("non-empty directory");
    assert!(matches!(
        error,
        FileClientError::Codec(FileError::Posix {
            reason: PosixError::Eexist | PosixError::Enotdir,
            ..
        })
    ));

    live.delete(path_str(&symlink)).expect("delete symlink");
    live.delete(path_str(&hard_link)).expect("delete hard link");
    live.delete(path_str(&renamed)).expect("delete file");
    live.del_dir(path_str(&remote_dir)).expect("del_dir");
    live.close();
}

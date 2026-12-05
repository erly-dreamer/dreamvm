//! Unit tests for `ReleaseError` variants triggered by malformed tarballs.
//!
//! Each test exercises exactly one error variant using a hand-constructed
//! malformed tarball (built in-process via the `tar` crate's writer).
//! Tests for path-traversal errors live in `unit_path_traversal.rs`.

use std::error::Error;

use erly_release::{
    ReleaseError, decompress_if_gzip, decompress_if_gzip_limited, from_tarball_bytes,
};

// ---------------------------------------------------------------------------
// Tarball builder helpers
// ---------------------------------------------------------------------------

fn add_entry(builder: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();
    builder
        .append_data(&mut header, path, data)
        .unwrap_or_else(|e| panic!("append {path}: {e}"));
}

fn build_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (path, data) in entries {
        add_entry(&mut b, path, data);
    }
    b.into_inner().expect("tar build")
}

/// Minimal valid Erlang source-text bytes for a .rel file with kernel + stdlib.
///
/// OTP's systools:make_tar copies .rel files verbatim from disk -- they are
/// Erlang source text in file:consult/1 format, not ETF.
fn minimal_rel_source() -> Vec<u8> {
    // {release, {"myapp", "1.0"}, {erts, "14.0"}, [{kernel, "9.0"}, {stdlib, "5.0"}]}.
    b"{release, {\"myapp\", \"1.0\"}, {erts, \"14.0\"}, [{kernel, \"9.0\"}, {stdlib, \"5.0\"}]}.\n"
        .to_vec()
}

// ---------------------------------------------------------------------------
// ReleaseError::Gzip
// ---------------------------------------------------------------------------

/// The non-gzip pass-through path returns `Cow::Borrowed` -- no allocation,
/// no copy of the caller's bytes.
#[test]
fn test_decompress_if_gzip_non_gzip_returns_borrowed() {
    let bytes: &[u8] = b"this is a plain tar archive, no gzip magic here";
    let result = decompress_if_gzip(bytes).expect("non-gzip pass-through must succeed");
    assert!(
        matches!(result, std::borrow::Cow::Borrowed(_)),
        "non-gzip input must return Cow::Borrowed (no allocation), got Owned"
    );
}

#[test]
fn test_gzip_invalid_bytes() {
    // Bytes that start with gzip magic but are not valid gzip.
    let bogus = b"\x1f\x8b\x00\x00\x00\x00\x00\x00";
    let err = decompress_if_gzip(bogus).unwrap_err();
    assert!(
        matches!(err, ReleaseError::Gzip { .. }),
        "expected Gzip, got {err}"
    );
}

/// The output ceiling is a caller policy, not something read out of the
/// stream: gzip's `ISIZE` trailer is modulo 2^32 and sits after the data.
/// A stream that inflates past the ceiling must surface
/// `GzipOutputTooLarge` rather than a silently truncated archive.
#[test]
fn test_decompress_ceiling_rejects_oversized_output() {
    use std::io::Write;

    // 64 KiB of zeros compresses to a couple of hundred bytes: the classic
    // decompression-bomb ratio in miniature.
    let payload = vec![0u8; 64 * 1024];
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&payload).expect("gzip write");
    let gzipped = encoder.finish().expect("gzip finish");
    assert!(
        gzipped.len() < payload.len(),
        "fixture must actually compress"
    );

    let err = decompress_if_gzip_limited(&gzipped, 1024).unwrap_err();
    assert!(
        matches!(err, ReleaseError::GzipOutputTooLarge { limit: 1024 }),
        "expected GzipOutputTooLarge, got {err}"
    );

    // At and above the true size the same stream decompresses cleanly.
    let out = decompress_if_gzip_limited(&gzipped, payload.len()).expect("exact ceiling fits");
    assert_eq!(out.as_ref(), payload.as_slice());
    assert_eq!(
        decompress_if_gzip(&gzipped)
            .expect("unbounded form")
            .as_ref(),
        payload.as_slice()
    );
}

/// Non-gzip input is never measured against the ceiling -- it is already in
/// the caller's memory and is returned borrowed.
#[test]
fn test_decompress_ceiling_ignores_non_gzip_input() {
    let bytes: &[u8] = b"this is a plain tar archive, no gzip magic here";
    let result = decompress_if_gzip_limited(bytes, 1).expect("non-gzip pass-through");
    assert!(matches!(result, std::borrow::Cow::Borrowed(_)));
}

#[test]
fn gzip_decodes_every_member_with_one_output_ceiling() {
    use std::io::Write;
    let mut bytes = Vec::new();
    for member in [b"first".as_slice(), b"second"] {
        let mut encoder = flate2::write::GzEncoder::new(bytes, flate2::Compression::fast());
        encoder.write_all(member).unwrap();
        bytes = encoder.finish().unwrap();
    }
    assert_eq!(
        decompress_if_gzip_limited(&bytes, 11).unwrap().as_ref(),
        b"firstsecond"
    );
    assert!(matches!(
        decompress_if_gzip_limited(&bytes, 10),
        Err(ReleaseError::GzipOutputTooLarge { .. })
    ));
}

#[test]
fn release_descriptor_identifies_application_with_hyphenated_version() {
    let rel = br#"{release, {"myapp","1"}, {erts,"17"}, [{kernel,"1.0"},{stdlib,"1.0"},{myapp,"r1-2"}]}."#;
    let tar = build_tar(&[
        (
            "lib/myapp-r1-2/ebin/myapp.app",
            b"{application,myapp,[{vsn,\"r1-2\"}]}.",
        ),
        ("lib/myapp-r1-2/ebin/myapp.beam", b"beam"),
        ("releases/1/myapp.rel", rel),
    ]);
    let release = from_tarball_bytes(&tar).unwrap();
    let app = &release.applications[&erly_symbols::Atom::known("myapp")];
    assert_eq!(app.vsn, "r1-2");
    assert!(app.app_file_bytes.is_some());
    assert_eq!(app.beams.len(), 1);
}

#[test]
fn distinct_application_directories_report_both_paths() {
    let first = "lib/myapp-1.0";
    let second = "lib/myapp-2.0";
    for second_file in [
        "lib/myapp-2.0/ebin/myapp.beam",
        "lib/myapp-2.0/ebin/other.beam",
    ] {
        let rel = minimal_rel_source();
        let tar = build_tar(&[
            ("lib/myapp-1.0/ebin/myapp.beam", b"first"),
            (second_file, b"second"),
            ("releases/1.0/myapp.rel", &rel),
        ]);
        assert!(matches!(from_tarball_bytes(&tar),
            Err(ReleaseError::DuplicatePath { role: "application directory", paths })
            if paths == [first, second]));
    }
}

/// A gzip stream truncated mid-body surfaces as `Gzip` carrying an
/// `io::Error` with kind `UnexpectedEof` -- callers can distinguish
/// "truncated download" from "malformed header" by inspecting the kind.
#[test]
fn test_gzip_truncated_stream_yields_unexpected_eof() {
    // Valid-looking gzip header (magic + deflate method + no flags +
    // zero mtime + zero xfl + unknown os) followed by two body bytes
    // that are not a complete deflate stream.
    let truncated = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03\x01\x02";
    let err = decompress_if_gzip(truncated).unwrap_err();
    let source = match &err {
        ReleaseError::Gzip { source } => source,
        other => panic!("expected Gzip, got {other}"),
    };
    assert_eq!(
        source.kind(),
        std::io::ErrorKind::UnexpectedEof,
        "truncated gzip stream must surface as UnexpectedEof; got {:?}",
        source.kind()
    );
}

/// Just the gzip magic bytes with no header bytes following also surfaces
/// as `Gzip` / `UnexpectedEof`.  `flate2` returns `UnexpectedEof` while
/// still reading the fixed-size gzip header (method, flags, mtime, xfl, os).
#[test]
fn test_gzip_empty_after_magic() {
    let magic_only = b"\x1f\x8b";
    let err = decompress_if_gzip(magic_only).unwrap_err();
    let source = match &err {
        ReleaseError::Gzip { source } => source,
        other => panic!("expected Gzip, got {other}"),
    };
    assert_eq!(
        source.kind(),
        std::io::ErrorKind::UnexpectedEof,
        "magic-only input must surface as UnexpectedEof; got {:?}",
        source.kind()
    );
}

/// The `Gzip` variant preserves the typed `io::Error` source so consumers
/// can inspect the kind without string-matching.
#[test]
fn test_gzip_error_carries_typed_source() {
    let bogus = b"\x1f\x8b\x00\x00\x00\x00\x00\x00";
    let err = decompress_if_gzip(bogus).unwrap_err();
    // The source chain is reachable via std::error::Error::source.
    let source = err
        .source()
        .expect("Gzip variant must carry a typed io::Error source");
    // The source is an io::Error; downcasting it confirms the chain is intact
    // (not a stringified copy).
    assert!(
        source.downcast_ref::<std::io::Error>().is_some(),
        "Gzip source must be a std::io::Error, got {source:?}"
    );
}

// ---------------------------------------------------------------------------
// ReleaseError::Tar -- source chain
// ---------------------------------------------------------------------------

/// The `Tar` variant preserves the typed `io::Error` source so consumers
/// can inspect the kind without string-matching.
#[test]
fn test_tar_error_carries_typed_source() {
    // Not-a-tar-archive: the tar crate will return an io::Error when it
    // fails to read a valid header block.
    let not_a_tar = b"this is not a tar archive at all, just garbage bytes padded";
    let err = from_tarball_bytes(not_a_tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::Tar { .. }),
        "expected Tar, got {err}"
    );
    let source = err
        .source()
        .expect("Tar variant must carry a typed io::Error source");
    assert!(
        source.downcast_ref::<std::io::Error>().is_some(),
        "Tar source must be a std::io::Error, got {source:?}"
    );
}

// ---------------------------------------------------------------------------
// ReleaseError::GzipNotDecompressed
// ---------------------------------------------------------------------------

/// Feeding still-gzipped bytes straight to `from_tarball_bytes` (skipping
/// the `decompress_if_gzip` step) is a common caller mistake. The function
/// cannot auto-decompress -- the returned `Release<'a>` borrows the input
/// slice -- so it detects the gzip magic header up front and returns a
/// clear, actionable `GzipNotDecompressed` error instead of letting the
/// gzip bytes fall through to the tar walker and surface as a cryptic
/// `Tar` parse failure.
/// The `Gzip` detection in `from_tarball_bytes` examines only the magic
/// prefix: these bytes carry the gzip header fields (magic + deflate
/// method + flags/mtime/xfl/os) but are not a complete stream, which is
/// fine because detection fires before any decompression or tar walking
/// is attempted.
#[test]
fn test_gzip_input_to_from_tarball_bytes_is_clear_error() {
    let gzipped = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03\x01\x02\x03\x04";
    let err = from_tarball_bytes(gzipped).unwrap_err();
    assert!(
        matches!(err, ReleaseError::GzipNotDecompressed),
        "gzip-magic input must surface as GzipNotDecompressed, not a cryptic \
         tar-parse failure; got {err}"
    );
    // The message must point the caller at the fix.
    assert!(
        err.to_string().contains("decompress_if_gzip"),
        "GzipNotDecompressed message must name decompress_if_gzip; got {err}"
    );
}

// ---------------------------------------------------------------------------
// ReleaseError::RelFileMissing
// ---------------------------------------------------------------------------

#[test]
fn test_rel_file_missing() {
    // Tarball with a lib/ entry but no releases/<vsn>/*.rel.
    let tar = build_tar(&[(
        "lib/kernel-9.0/ebin/kernel.beam",
        b"FOR1\x00\x00\x00\x08BEAM",
    )]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelFileMissing),
        "expected RelFileMissing, got {err}"
    );
}

// ---------------------------------------------------------------------------
// ReleaseError::RelFileAmbiguous
// ---------------------------------------------------------------------------

#[test]
fn test_rel_file_ambiguous() {
    let rel_bytes = minimal_rel_source();
    let tar = build_tar(&[
        ("releases/1.0/first.rel", &rel_bytes),
        ("releases/1.0/second.rel", &rel_bytes),
    ]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelFileAmbiguous { .. }),
        "expected RelFileAmbiguous, got {err}"
    );
}

// ---------------------------------------------------------------------------
// ReleaseError::RelSourceDecode
// ---------------------------------------------------------------------------

#[test]
fn test_rel_source_decode_failure() {
    // .rel file bytes that are not valid Erlang source text.
    let tar = build_tar(&[("releases/1.0/myapp.rel", b"%%%not erlang source at all")]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelSourceDecode { .. }),
        "expected RelSourceDecode, got {err}"
    );
}

// ---------------------------------------------------------------------------
// ReleaseError::RelMalformed
// ---------------------------------------------------------------------------

#[test]
fn test_rel_malformed_not_a_tuple() {
    // Erlang source for the atom `bad` -- not a 4-tuple.
    let tar = build_tar(&[("releases/1.0/myapp.rel", b"bad.\n")]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelMalformed { .. }),
        "expected RelMalformed, got {err}"
    );
}

#[test]
fn test_rel_malformed_wrong_tag() {
    // Erlang source for `{wrong_tag, {"name", "1.0"}, {erts, "14.0"}, []}`.
    let src = b"{wrong_tag, {\"name\", \"1.0\"}, {erts, \"14.0\"}, []}.\n";
    let tar = build_tar(&[("releases/1.0/myapp.rel", src)]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelMalformed { .. }),
        "expected RelMalformed, got {err}"
    );
}

// ---------------------------------------------------------------------------
// ReleaseError::RelMissingCoreApp
// ---------------------------------------------------------------------------

#[test]
fn test_rel_missing_kernel() {
    // .rel with only stdlib (no kernel) -- Erlang source text.
    let src = b"{release, {\"myapp\", \"1.0\"}, {erts, \"14.0\"}, [{stdlib, \"5.0\"}]}.\n";
    let tar = build_tar(&[("releases/1.0/myapp.rel", src)]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    match &err {
        ReleaseError::RelMissingCoreApp { app } => {
            assert_eq!(app.as_str(), "kernel", "expected missing kernel, got {app}");
        }
        other => panic!("expected RelMissingCoreApp, got {other}"),
    }
}

#[test]
fn test_rel_missing_both_core_apps_reports_kernel_first() {
    // Empty application list -- both kernel and stdlib absent. The walker
    // checks kernel first per the loop order; the error names which app
    // surfaced the violation. Documenting the deterministic choice here so
    // a future reorder doesn't silently change the diagnostic.
    let src = b"{release, {\"myapp\", \"1.0\"}, {erts, \"14.0\"}, []}.\n";
    let tar = build_tar(&[("releases/1.0/myapp.rel", src)]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    match &err {
        ReleaseError::RelMissingCoreApp { app } => {
            assert_eq!(
                app.as_str(),
                "kernel",
                "kernel must be reported first when both are absent"
            );
        }
        other => panic!("expected RelMissingCoreApp, got {other}"),
    }
}

#[test]
fn test_bad_beam_path_empty_module_name() {
    // A `.beam` filename whose stem is empty (e.g. `lib/myapp-1.0/ebin/.beam`)
    // surfaces as BadBeamPath. The walker rejects the entry rather than
    // silently dropping it.
    let rel = minimal_rel_source();
    let tar = build_tar(&[
        ("releases/1.0/myapp.rel", &rel),
        ("lib/myapp-1.0/ebin/.beam", b"FOR1\0\0\0\0BEAMxxxx"),
    ]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    match &err {
        ReleaseError::BadBeamPath { path, .. } => {
            assert!(
                path.contains(".beam"),
                "expected path to mention .beam, got {path:?}"
            );
        }
        other => panic!("expected BadBeamPath, got {other}"),
    }
}

// ---------------------------------------------------------------------------
// ReleaseError::AmbiguousReleaseVsn
// ---------------------------------------------------------------------------

#[test]
fn test_ambiguous_release_vsn() {
    let rel1 = minimal_rel_source();
    let rel2 = minimal_rel_source();
    // Two different release versions in the same tarball.
    let tar = build_tar(&[
        ("releases/1.0/myapp.rel", &rel1),
        ("releases/2.0/myapp.rel", &rel2),
    ]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::AmbiguousReleaseVsn { .. }),
        "expected AmbiguousReleaseVsn, got {err}"
    );
}

#[test]
fn test_auxiliary_releases_subdirectories_remain_extras() {
    let rel = minimal_rel_source();
    let tar = build_tar(&[
        ("releases/hooks/pre_start.sh", b"#!/bin/sh\n"),
        ("releases/plugins/custom.beam", b"plugin"),
        ("releases/1.0/myapp.rel", &rel),
    ]);

    let release = from_tarball_bytes(&tar).expect("auxiliary paths must not claim a version");
    assert_eq!(release.vsn, "1.0");
    assert_eq!(
        release.extras.get("releases/hooks/pre_start.sh"),
        Some(&b"#!/bin/sh\n".as_slice())
    );
    assert_eq!(
        release.extras.get("releases/plugins/custom.beam"),
        Some(&b"plugin".as_slice())
    );
}

// ---------------------------------------------------------------------------
// ReleaseError::DuplicatePath (same role, two entries)
// ---------------------------------------------------------------------------

#[test]
fn test_duplicate_boot_files_report_boot_role() {
    let rel = minimal_rel_source();
    // Two .boot entries collide in the boot slot.
    let tar = build_tar(&[
        ("releases/1.0/myapp.rel", &rel),
        ("releases/1.0/first.boot", b"boot1"),
        ("releases/1.0/second.boot", b"boot2"),
    ]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::DuplicatePath { role: "boot", .. }),
        "expected DuplicatePath(boot), got {err}"
    );
}

/// `DuplicatePath` must carry both the first and second path so consumers
/// can report exactly which two entries collided.  A single-element `paths`
/// vec is misleading given the field is typed `Vec<String>`.
#[test]
fn test_duplicate_boot_paths_carries_both() {
    let rel = minimal_rel_source();
    let tar = build_tar(&[
        ("releases/1.0/myapp.rel", &rel),
        ("releases/1.0/first.boot", b"boot1"),
        ("releases/1.0/second.boot", b"boot2"),
    ]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    if let ReleaseError::DuplicatePath {
        role: "boot",
        paths,
    } = &err
    {
        assert_eq!(
            paths.len(),
            2,
            "DuplicatePath(boot) must carry exactly two paths; got {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p.contains("first.boot")),
            "first path missing: {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p.contains("second.boot")),
            "second path missing: {paths:?}"
        );
    } else {
        panic!("expected DuplicatePath(boot), got {err}");
    }
}

// ---------------------------------------------------------------------------
// ReleaseError::Tar: GNU sparse entries and colliding extras
// ---------------------------------------------------------------------------

/// A GNU sparse entry stores its logical content as chunked archive data
/// interleaved with hole padding, so one raw byte range cannot represent
/// it. The walker must refuse the entry instead of exposing unrelated raw
/// bytes.
///
/// The fixture is a faithful old-GNU sparse entry: one 512-byte chunk at
/// offset 0, so `tar` accepts the entry and reports its logical extent.
#[test]
fn test_gnu_sparse_entry_is_rejected() {
    use tar::{EntryType, Header};

    let rel = minimal_rel_source();
    let mut b = tar::Builder::new(Vec::new());
    add_entry(&mut b, "releases/1.0/myapp.rel", &rel);

    let mut header = Header::new_gnu();
    header.set_entry_type(EntryType::GNUSparse);
    header.set_size(512);
    header.set_mode(0o644);
    header.set_mtime(0);
    let gnu = header.as_gnu_mut().expect("gnu header");
    gnu.sparse[0].set_offset(0);
    gnu.sparse[0].set_length(512);
    gnu.set_real_size(512);
    header.set_cksum();
    b.append_data(
        &mut header,
        "lib/app-1.0/priv/sparse.bin",
        &vec![0u8; 512][..],
    )
    .expect("append sparse entry");
    let tar = b.into_inner().expect("tar build");

    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::Tar { .. }),
        "expected Tar error for a sparse entry, got {err}"
    );
    assert!(
        err.to_string().contains("sparse"),
        "error must name the sparse entry: {err}"
    );
}

/// Two extras whose normalized paths collide (here via a leading `./`)
/// must surface `DuplicatePath` instead of the later entry silently
/// replacing the earlier one.
#[test]
fn test_duplicate_extra_paths_are_rejected() {
    let rel = minimal_rel_source();
    let tar = build_tar(&[
        ("releases/1.0/myapp.rel", &rel),
        ("extra/x", b"first"),
        ("./extra/x", b"second"),
    ]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    let ReleaseError::DuplicatePath { role, paths } = err else {
        panic!("expected DuplicatePath, got {err}");
    };
    assert_eq!(role, "extra");
    assert_eq!(
        paths,
        vec!["extra/x".to_string(), "extra/x".to_string()],
        "both colliding entries normalize to the same path"
    );
}

/// Same check for the `beam` role -- the module name that was seen first
/// (from `beams.insert`) must appear alongside the duplicate. Both entries
/// normalize to the same path, so the pair reports that path twice.
#[test]
fn test_duplicate_beam_paths_carries_both() {
    let rel = minimal_rel_source();
    let tar = build_tar(&[
        ("releases/1.0/myapp.rel", &rel),
        ("lib/myapp-1.0/ebin/foo.beam", b"beam1"),
        ("lib/myapp-1.0/ebin/foo.beam", b"beam2"), // same path, two entries
    ]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    if let ReleaseError::DuplicatePath {
        role: "beam",
        paths,
    } = &err
    {
        assert_eq!(
            paths,
            &[
                "lib/myapp-1.0/ebin/foo.beam".to_string(),
                "lib/myapp-1.0/ebin/foo.beam".to_string()
            ],
            "both colliding entries carry the same normalized path; got {paths:?}"
        );
    } else {
        panic!("expected DuplicatePath(beam), got {err}");
    }
}

// ---------------------------------------------------------------------------
// ReleaseError::BadLibPath
// ---------------------------------------------------------------------------

#[test]
fn test_bad_lib_path_no_vsn_separator() {
    let rel = minimal_rel_source();
    // lib/<something-without-hyphen-then-digit>/...
    let tar = build_tar(&[
        ("releases/1.0/myapp.rel", &rel),
        ("lib/badnamenovsn/ebin/foo.beam", b"x"),
    ]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::BadLibPath { .. }),
        "expected BadLibPath, got {err}"
    );
}

// ---------------------------------------------------------------------------
// Truncated tarball data
// ---------------------------------------------------------------------------

/// A header claiming more data than the archive contains is rejected during
/// the walk: advancing to the next entry must skip the claimed extent, and
/// the tar reader surfaces the truncated tail as `ReleaseError::Tar` before
/// assembly ever runs.
///
/// (The `slice_of` bounds check in `assemble()` guards the same lie for any
/// future classification that records a range the walk's own iteration does
/// not traverse; it is not reachable through `from_tarball_bytes` today
/// because this skip fires first.)
#[test]
fn test_oversized_header_rejected_during_walk() {
    let rel_bytes = minimal_rel_source();

    // Build a tar where the header claims 1 MB of data but only real bytes follow.
    let mut header = tar::Header::new_gnu();
    header.set_size(1_000_000); // lie: claim 1 MB
    header.set_mode(0o644);
    header.set_mtime(0);
    header.set_cksum();

    let mut b = tar::Builder::new(Vec::new());
    // append_data writes the header then the actual data; the header size field
    // is what the walker reads back via entry.size().
    b.append_data(&mut header, "releases/1.0/myapp.rel", rel_bytes.as_slice())
        .expect("append");
    let tar_bytes = b.into_inner().expect("tar build");

    let err = from_tarball_bytes(&tar_bytes).unwrap_err();
    assert!(
        matches!(err, ReleaseError::Tar { .. }),
        "expected Tar on oversized-header entry, got {err}"
    );
}

// ---------------------------------------------------------------------------
// Happy-path smoke test: well-formed tarball parses OK
// ---------------------------------------------------------------------------

#[test]
fn test_minimal_valid_tarball_parses_ok() {
    let rel = minimal_rel_source();
    let kernel_beam = b"FOR1\x00\x00\x00\x08BEAM";
    let stdlib_beam = b"FOR1\x00\x00\x00\x10BEAM";
    let kernel_app = b"{application, kernel, [{vsn, \"9.0\"}, {modules, [kernel]}]}.\n";
    let stdlib_app = b"{application, stdlib, [{vsn, \"5.0\"}, {modules, [stdlib]}]}.\n";

    let tar = build_tar(&[
        ("lib/kernel-9.0/ebin/kernel.beam", kernel_beam),
        ("lib/kernel-9.0/ebin/kernel.app", kernel_app),
        ("lib/stdlib-5.0/ebin/stdlib.beam", stdlib_beam),
        ("lib/stdlib-5.0/ebin/stdlib.app", stdlib_app),
        ("releases/1.0/myapp.rel", &rel),
    ]);

    let release = from_tarball_bytes(&tar).expect("should parse ok");
    assert_eq!(release.name, "myapp");
    assert_eq!(release.vsn, "1.0");

    // Both supplied application directories are retained with their
    // descriptor versions, their own descriptor file bytes, and their own
    // (distinct) module bytes: swapped slices or a missing stdlib
    // descriptor must fail here.
    let kernel_atom = erly_symbols::Atom::from_utf8(b"kernel").unwrap();
    let stdlib_atom = erly_symbols::Atom::from_utf8(b"stdlib").unwrap();
    let kernel = release
        .applications
        .get(&kernel_atom)
        .expect("kernel directory retained");
    let stdlib = release
        .applications
        .get(&stdlib_atom)
        .expect("stdlib directory retained");
    assert_eq!(kernel.vsn, "9.0");
    assert_eq!(stdlib.vsn, "5.0");
    assert_eq!(kernel.app_file_bytes, Some(kernel_app.as_slice()));
    assert_eq!(stdlib.app_file_bytes, Some(stdlib_app.as_slice()));
    assert_eq!(
        kernel.beams.get(&kernel_atom),
        Some(&kernel_beam.as_slice())
    );
    assert_eq!(
        stdlib.beams.get(&stdlib_atom),
        Some(&stdlib_beam.as_slice())
    );
}

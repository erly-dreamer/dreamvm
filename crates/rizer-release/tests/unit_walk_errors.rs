//! Unit tests for `ReleaseError` variants triggered by malformed tarballs.
//!
//! Each test exercises exactly one error variant using a hand-constructed
//! malformed tarball (built in-process via the `tar` crate's writer).
//! Tests for path-traversal errors live in `unit_path_traversal.rs`.

use rizer_release::{ReleaseError, decompress_if_gzip, from_tarball_bytes};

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

/// Minimal valid ETF bytes for a .rel file with kernel + stdlib.
fn minimal_rel_etf() -> Vec<u8> {
    // {release, {"myapp", "1.0"}, {erts, "14.0"}, [{kernel, "9.0"}, {stdlib, "5.0"}]}
    // Encoded by hand in ETF.
    fn string_etf(s: &str) -> Vec<u8> {
        let bytes = s.as_bytes();
        let mut out = vec![107];
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(bytes);
        out
    }
    fn atom_etf(s: &str) -> Vec<u8> {
        let bytes = s.as_bytes();
        let mut out = vec![119, bytes.len() as u8];
        out.extend_from_slice(bytes);
        out
    }
    fn tuple_etf(elems: Vec<Vec<u8>>) -> Vec<u8> {
        let mut out = vec![104, elems.len() as u8];
        for e in elems {
            out.extend(e);
        }
        out
    }
    fn list_etf(elems: Vec<Vec<u8>>) -> Vec<u8> {
        if elems.is_empty() {
            return vec![106];
        }
        let mut out = vec![108];
        out.extend_from_slice(&(elems.len() as u32).to_be_bytes());
        for e in elems {
            out.extend(e);
        }
        out.push(106);
        out
    }

    let apps = list_etf(vec![
        tuple_etf(vec![atom_etf("kernel"), string_etf("9.0")]),
        tuple_etf(vec![atom_etf("stdlib"), string_etf("5.0")]),
    ]);
    let body = tuple_etf(vec![
        atom_etf("release"),
        tuple_etf(vec![string_etf("myapp"), string_etf("1.0")]),
        tuple_etf(vec![atom_etf("erts"), string_etf("14.0")]),
        apps,
    ]);
    let mut out = vec![131];
    out.extend(body);
    out
}

// ---------------------------------------------------------------------------
// ReleaseError::Gzip
// ---------------------------------------------------------------------------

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
    let rel_bytes = minimal_rel_etf();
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
// ReleaseError::RelEtfDecode
// ---------------------------------------------------------------------------

#[test]
fn test_rel_etf_decode_failure() {
    // .rel file bytes that are not valid ETF.
    let tar = build_tar(&[("releases/1.0/myapp.rel", b"not etf bytes at all")]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelEtfDecode { .. }),
        "expected RelEtfDecode, got {err}"
    );
}

// ---------------------------------------------------------------------------
// ReleaseError::RelMalformed
// ---------------------------------------------------------------------------

#[test]
fn test_rel_malformed_not_a_tuple() {
    // ETF for the atom `bad` -- not a 4-tuple.
    let mut etf = vec![131, 119, 3]; // SMALL_ATOM_UTF8_EXT, len=3
    etf.extend_from_slice(b"bad");
    let tar = build_tar(&[("releases/1.0/myapp.rel", &etf)]);
    let err = from_tarball_bytes(&tar).unwrap_err();
    assert!(
        matches!(err, ReleaseError::RelMalformed { .. }),
        "expected RelMalformed, got {err}"
    );
}

#[test]
fn test_rel_malformed_wrong_tag() {
    // ETF for `{wrong_tag, {"name", "1.0"}, {erts, "14.0"}, []}`.
    let mut etf = vec![131]; // prefix
    // SMALL_TUPLE_EXT(4)
    etf.extend_from_slice(&[104, 4]);
    // atom "wrong_tag"
    etf.extend_from_slice(&[119, 9]);
    etf.extend_from_slice(b"wrong_tag");
    // tuple {"name", "1.0"}
    etf.extend_from_slice(&[104, 2]);
    etf.extend_from_slice(&[107, 0, 4]);
    etf.extend_from_slice(b"name");
    etf.extend_from_slice(&[107, 0, 3]);
    etf.extend_from_slice(b"1.0");
    // tuple {erts, "14.0"}
    etf.extend_from_slice(&[104, 2]);
    etf.extend_from_slice(&[119, 4]);
    etf.extend_from_slice(b"erts");
    etf.extend_from_slice(&[107, 0, 4]);
    etf.extend_from_slice(b"14.0");
    // NIL (empty app list)
    etf.push(106);

    let tar = build_tar(&[("releases/1.0/myapp.rel", &etf)]);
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
    // .rel with only stdlib (no kernel).
    fn string_etf(s: &str) -> Vec<u8> {
        let bytes = s.as_bytes();
        let mut out = vec![107];
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(bytes);
        out
    }
    fn atom_etf(s: &str) -> Vec<u8> {
        let bytes = s.as_bytes();
        let mut out = vec![119, bytes.len() as u8];
        out.extend_from_slice(bytes);
        out
    }
    fn tuple4(a: Vec<u8>, b: Vec<u8>, c: Vec<u8>, d: Vec<u8>) -> Vec<u8> {
        let mut out = vec![104, 4];
        out.extend(a);
        out.extend(b);
        out.extend(c);
        out.extend(d);
        out
    }
    fn tuple2(a: Vec<u8>, b: Vec<u8>) -> Vec<u8> {
        let mut out = vec![104, 2];
        out.extend(a);
        out.extend(b);
        out
    }
    fn list1(e: Vec<u8>) -> Vec<u8> {
        let mut out = vec![108, 0, 0, 0, 1];
        out.extend(e);
        out.push(106);
        out
    }

    let body = tuple4(
        atom_etf("release"),
        tuple2(string_etf("myapp"), string_etf("1.0")),
        tuple2(atom_etf("erts"), string_etf("14.0")),
        list1(tuple2(atom_etf("stdlib"), string_etf("5.0"))),
    );
    let mut etf = vec![131];
    etf.extend(body);

    let tar = build_tar(&[("releases/1.0/myapp.rel", &etf)]);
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
    fn string_etf(s: &str) -> Vec<u8> {
        let bytes = s.as_bytes();
        let mut out = vec![107];
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(bytes);
        out
    }
    fn atom_etf(s: &str) -> Vec<u8> {
        let bytes = s.as_bytes();
        let mut out = vec![119, bytes.len() as u8];
        out.extend_from_slice(bytes);
        out
    }
    fn tuple4(a: Vec<u8>, b: Vec<u8>, c: Vec<u8>, d: Vec<u8>) -> Vec<u8> {
        let mut out = vec![104, 4];
        out.extend(a);
        out.extend(b);
        out.extend(c);
        out.extend(d);
        out
    }
    fn tuple2(a: Vec<u8>, b: Vec<u8>) -> Vec<u8> {
        let mut out = vec![104, 2];
        out.extend(a);
        out.extend(b);
        out
    }

    let body = tuple4(
        atom_etf("release"),
        tuple2(string_etf("myapp"), string_etf("1.0")),
        tuple2(atom_etf("erts"), string_etf("14.0")),
        vec![106], // empty list (just NIL)
    );
    let mut etf = vec![131];
    etf.extend(body);

    let tar = build_tar(&[("releases/1.0/myapp.rel", &etf)]);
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
    let rel = minimal_rel_etf();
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
    let rel1 = minimal_rel_etf();
    let rel2 = minimal_rel_etf();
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

// ---------------------------------------------------------------------------
// ReleaseError::DuplicatePath (same role, two entries)
// ---------------------------------------------------------------------------

#[test]
fn test_duplicate_rel_file_different_role() {
    let rel = minimal_rel_etf();
    // script_bytes: two .boot files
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
    let rel = minimal_rel_etf();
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

/// Same check for the `beam` role -- the module name that was seen first
/// (from `beams.insert`) must appear alongside the duplicate.
#[test]
fn test_duplicate_beam_paths_carries_both() {
    let rel = minimal_rel_etf();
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
            paths.len(),
            2,
            "DuplicatePath(beam) must carry exactly two paths; got {paths:?}"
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
    let rel = minimal_rel_etf();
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
// Happy-path smoke test: well-formed tarball parses OK
// ---------------------------------------------------------------------------

#[test]
fn test_minimal_valid_tarball_parses_ok() {
    let rel = minimal_rel_etf();
    let beam = b"FOR1\x00\x00\x00\x08BEAM";
    let app = b"{application, kernel, [{vsn, \"9.0\"}, {modules, [kernel]}]}.\n";

    let tar = build_tar(&[
        ("lib/kernel-9.0/ebin/kernel.beam", beam),
        ("lib/kernel-9.0/ebin/kernel.app", app),
        ("lib/stdlib-5.0/ebin/stdlib.beam", beam),
        (
            "lib/stdlib-5.0/ebin/stdlib.app",
            b"{application, stdlib, [{vsn, \"5.0\"}, {modules, [stdlib]}]}.\n",
        ),
        ("releases/1.0/myapp.rel", &rel),
    ]);

    let release = from_tarball_bytes(&tar).expect("should parse ok");
    assert_eq!(release.name, "myapp");
    assert_eq!(release.vsn, "1.0");
    assert!(
        release
            .applications
            .contains_key(&rizer_symbols::Atom::from_utf8(b"kernel").unwrap())
    );
}

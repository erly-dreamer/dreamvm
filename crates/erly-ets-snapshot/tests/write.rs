//! Writer tests for the ETS snapshot encoder.
//!
//! Three proof layers, strongest last:
//!
//! 1. **Round-trip via our own reader** -- build a header + objects, encode,
//!    [`parse`] back, assert the header, objects, and trailer match. Covers
//!    the no-trailer case and the `[object_count, md5sum]` trailer case
//!    (including that `verify_md5` / `verify_count` accept the written
//!    digest).
//! 2. **Read -> write -> read on a C-BEAM fixture** -- open a committed
//!    OTP-produced `.ets`, re-encode it from its parsed header + objects,
//!    and confirm the re-encoded bytes parse back to an equivalent snapshot,
//!    preserving the runtime `extras` (id / owner / node / ...) verbatim.
//! 3. **GOLD: live OTP `ets:file2tab/1`** -- erly writes a `.ets`, real
//!    `escript` on the pinned OTP loads it with `ets:file2tab/1` and prints
//!    the rows back; the test asserts OTP read exactly what we wrote. This
//!    is the authoritative OTP-compat proof. Skipped (not failed) when
//!    `escript` is absent from `PATH`.

use std::path::PathBuf;
use std::process::Command;

use erly_etf::Term;
use erly_ets_snapshot::{
    EtsExtendedInfo, EtsHeader, EtsKind, EtsProtection, encode_snapshot, open, parse,
};
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// A minimal header with only the mandatory keys, no extras, no trailer.
fn header_no_trailer(name: &str, kind: EtsKind) -> EtsHeader {
    EtsHeader {
        name: atom(name),
        kind,
        protection: EtsProtection::Protected,
        named_table: false,
        keypos: 1,
        size: 0,
        major_version: 1,
        minor_version: 0,
        extended_info: Vec::new(),
        extras: Vec::new(),
    }
}

/// `{Int, Atom}` object, the shape the fixtures use.
fn obj(key: u8, val: &str) -> Term {
    Term::Tuple(vec![Term::SmallInteger(key), Term::Atom(atom(val))])
}

#[test]
fn round_trip_no_trailer() {
    let header = header_no_trailer("set_typical_table", EtsKind::Set);
    let objects = vec![obj(1, "alpha"), obj(2, "beta"), obj(3, "gamma")];

    let bytes = encode_snapshot(&header, objects.clone());
    let snap = parse(&bytes).expect("written snapshot parses");

    assert_eq!(snap.header().name.as_str(), "set_typical_table");
    assert_eq!(snap.header().kind, EtsKind::Set);
    assert_eq!(snap.header().keypos, 1);
    assert!(snap.header().extended_info.is_empty());
    assert_eq!(snap.objects(), objects.as_slice());
    assert!(snap.trailer().is_none(), "no extended_info -> no trailer");
    // No md5sum requested -> verify_md5 is None.
    assert_eq!(snap.verify_md5(), None);
}

#[test]
fn round_trip_with_count_and_md5_trailer() {
    let mut header = header_no_trailer("ordered_set_typical_table", EtsKind::OrderedSet);
    header.size = 3;
    header.extended_info = vec![EtsExtendedInfo::ObjectCount, EtsExtendedInfo::Md5Sum];

    let objects = vec![obj(1, "alpha"), obj(2, "beta"), obj(3, "gamma")];
    let bytes = encode_snapshot(&header, objects.clone());
    let snap = parse(&bytes).expect("written snapshot parses");

    assert_eq!(snap.objects(), objects.as_slice());

    let trailer = snap.trailer().expect("extended_info -> trailer present");
    assert_eq!(trailer.object_count, Some(3));
    assert!(trailer.md5.is_some());

    // The written digest must verify against the written header + objects.
    assert!(snap.verify_count(), "count trailer must match object count");
    assert_eq!(
        snap.verify_md5(),
        Some(true),
        "written md5 must verify against the written items"
    );
}

#[test]
fn count_only_trailer_has_no_md5() {
    let mut header = header_no_trailer("count_only_table", EtsKind::Set);
    header.extended_info = vec![EtsExtendedInfo::ObjectCount];
    let objects = vec![obj(1, "a")];

    let bytes = encode_snapshot(&header, objects);
    let snap = parse(&bytes).unwrap();
    let trailer = snap.trailer().expect("trailer present");
    assert_eq!(trailer.object_count, Some(1));
    assert_eq!(
        trailer.md5, None,
        "md5sum not requested -> no md5 in trailer"
    );
    assert_eq!(snap.verify_md5(), None);
}

#[test]
fn empty_table_round_trips() {
    let header = header_no_trailer("empty_set_table", EtsKind::Set);
    let bytes = encode_snapshot(&header, Vec::<Term>::new());
    let snap = parse(&bytes).unwrap();
    assert_eq!(snap.objects().len(), 0);
    assert!(snap.trailer().is_none());
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Read a committed C-BEAM fixture, re-encode it from its parsed header +
/// objects, and confirm the re-encoded snapshot parses back equivalent --
/// preserving the runtime `extras` (id / owner / node / ...) the writer
/// echoes verbatim. This exercises the writer against real OTP-shaped
/// headers, not just hand-built minimal ones.
#[test]
fn reencode_cbeam_fixtures_round_trips() {
    for fixture in [
        "set-typical",
        "ordered-set-typical",
        "bag-typical",
        "named-table",
    ] {
        let path = fixtures_dir().join(fixture).join("snapshot.ets");
        let orig = open(&path).unwrap_or_else(|e| panic!("opening {fixture}: {e}"));

        let bytes = encode_snapshot(orig.header(), orig.objects().iter().cloned());
        let re = parse(&bytes).unwrap_or_else(|e| panic!("reparse {fixture}: {e}"));

        assert_eq!(re.header(), orig.header(), "{fixture}: header preserved");
        assert_eq!(re.objects(), orig.objects(), "{fixture}: objects preserved");

        // ordered-set-typical carries md5sum; the re-encoded digest must
        // verify (the writer recomputes it over the re-encoded items).
        if orig
            .header()
            .extended_info
            .contains(&EtsExtendedInfo::Md5Sum)
        {
            assert_eq!(
                re.verify_md5(),
                Some(true),
                "{fixture}: re-encoded md5 must verify"
            );
        }
        if orig
            .header()
            .extended_info
            .contains(&EtsExtendedInfo::ObjectCount)
        {
            assert!(re.verify_count(), "{fixture}: re-encoded count must verify");
        }
    }
}

/// GOLD differential test: erly writes a `.ets`, OTP `ets:file2tab/1` reads
/// it back. The escript loads the file, sorts the rows, and prints them; the
/// test asserts OTP recovered exactly the objects erly wrote.
///
/// Skipped (not failed) when `escript` is not on `PATH`, so the suite still
/// runs in a BEAM-less environment; the fixture round-trip and byte-equality
/// tests remain the floor of proof in that case.
#[test]
fn gold_otp_file2tab_reads_erly_written_snapshot() {
    if which_escript().is_none() {
        eprintln!("skipping GOLD test: escript not found on PATH");
        return;
    }

    // Build a named-table snapshot so file2tab can load it by name and so the
    // rows are deterministic.
    let mut header = header_no_trailer("erly_gold_table", EtsKind::Set);
    header.named_table = true;
    header.size = 3;
    header.extended_info = vec![EtsExtendedInfo::ObjectCount, EtsExtendedInfo::Md5Sum];
    let objects = vec![obj(1, "alpha"), obj(2, "beta"), obj(3, "gamma")];
    let bytes = encode_snapshot(&header, objects);

    let tmp = std::env::temp_dir().join(format!("erly_gold_{}.ets", std::process::id()));
    std::fs::write(&tmp, &bytes).expect("write temp .ets");

    let script = r#"
main([File]) ->
    %% verify => true forces OTP to honour the md5sum/object_count trailer,
    %% so a bad digest or wrong count fails the load.
    {ok, Tab} = ets:file2tab(File, [{verify, true}]),
    Rows = lists:sort(ets:tab2list(Tab)),
    io:format("~p~n", [Rows]),
    halt(0).
"#;
    let script_path =
        std::env::temp_dir().join(format!("erly_gold_{}.escript", std::process::id()));
    std::fs::write(&script_path, script).expect("write escript");

    let out = Command::new("mise")
        .args(["exec", "--", "escript"])
        .arg(&script_path)
        .arg(&tmp)
        .output()
        .expect("run escript via mise");

    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_file(&script_path);

    assert!(
        out.status.success(),
        "ets:file2tab/1 on erly-written file failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let printed = stdout.trim();
    assert_eq!(
        printed, "[{1,alpha},{2,beta},{3,gamma}]",
        "OTP file2tab must recover exactly the objects erly wrote (got {printed:?})"
    );
}

fn which_escript() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let has_escript = std::env::split_paths(&path)
        .map(|p| p.join("escript"))
        .any(|p| p.is_file());
    let has_mise = std::env::split_paths(&path)
        .map(|p| p.join("mise"))
        .find(|p| p.is_file());
    has_escript.then_some(has_mise).flatten()
}

//! Integration tests verifying third-party attribution bundling in `dreamvm-build`.

#![forbid(unsafe_code)]

use dreamvm_build::{
    NOTICE_FILENAME, THIRD_PARTY_NOTICES_FILENAME, pack_application_to_dir,
    third_party_notices_text, write_third_party_notices,
};
use dreamvm_core_code::validate_application_archive;

#[test]
fn third_party_notices_cover_all_upstream_attributions() {
    let text = third_party_notices_text();
    for expected in [
        "Erlang/OTP",
        "Ericsson AB",
        "Elixir",
        "Plataformatec",
        "Gleam",
        "Louis Pilfold",
        "jiffy",
        "Paul J. Davis",
        "rustler",
        "serde_rustler",
        "Rustler Contributors",
    ] {
        assert!(
            text.contains(expected),
            "THIRD-PARTY-NOTICES must contain attribution for {expected:?}"
        );
    }
}

#[test]
fn pack_application_to_dir_bundles_notices_alongside_archive() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let app_root = tmp.path().join("notice_probe-0.1.0");
    std::fs::create_dir_all(app_root.join("ebin")).expect("mkdir ebin");
    std::fs::write(
        app_root.join("ebin/notice_probe.app"),
        b"{application, notice_probe, [{vsn, \"0.1.0\"}, {modules, []}]}.\n",
    )
    .expect("write .app");

    let out_dir = tmp.path().join("dist");
    let packaged = pack_application_to_dir("notice_probe", "0.1.0", &app_root, &out_dir)
        .expect("pack_application_to_dir");

    assert_eq!(
        packaged.archive_path,
        out_dir.join("notice_probe-0.1.0.zip")
    );
    assert_eq!(packaged.notices.notice_path, out_dir.join(NOTICE_FILENAME));
    assert_eq!(
        packaged.notices.third_party_notices_path,
        out_dir.join(THIRD_PARTY_NOTICES_FILENAME)
    );
    assert!(packaged.archive_path.is_file());
    assert!(packaged.notices.notice_path.is_file());
    assert!(packaged.notices.third_party_notices_path.is_file());
    // The colocated notice files must carry their role-specific content, not merely exist.
    assert_eq!(
        std::fs::read_to_string(&packaged.notices.notice_path).expect("read colocated NOTICE"),
        dreamvm_build::ROOT_NOTICE,
        "colocated NOTICE must equal the root notice text"
    );
    assert_eq!(
        std::fs::read_to_string(&packaged.notices.third_party_notices_path)
            .expect("read colocated THIRD-PARTY-NOTICES"),
        third_party_notices_text(),
        "colocated THIRD-PARTY-NOTICES must equal the rendered bundle"
    );

    let archive_on_disk = std::fs::read(&packaged.archive_path).expect("read archive");
    assert_eq!(archive_on_disk, packaged.archive_bytes);
    validate_application_archive("notice_probe", "0.1.0", &archive_on_disk)
        .expect("packaged archive passes validation");

    let standalone = write_third_party_notices(tmp.path().join("standalone")).expect("write");
    assert!(
        std::fs::read_to_string(standalone.third_party_notices_path)
            .unwrap()
            .contains("Paul J. Davis")
    );
}

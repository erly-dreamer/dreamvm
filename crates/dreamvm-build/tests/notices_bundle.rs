//! Integration tests verifying third-party attribution bundling in `dreamvm-build`.

#![forbid(unsafe_code)]

use dreamvm_build::notices::{
    NOTICE_FILENAME, ROOT_NOTICE, THIRD_PARTY_NOTICES_FILENAME, third_party_notices_text,
    write_third_party_notices,
};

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
fn write_third_party_notices_writes_both_attribution_files() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let out_dir = tmp.path().join("dist");
    let notices = write_third_party_notices(&out_dir).expect("write notices");

    assert_eq!(notices.notice_path, out_dir.join(NOTICE_FILENAME));
    assert_eq!(
        notices.third_party_notices_path,
        out_dir.join(THIRD_PARTY_NOTICES_FILENAME)
    );
    assert_eq!(
        std::fs::read_to_string(&notices.notice_path).expect("read NOTICE"),
        ROOT_NOTICE,
        "NOTICE must equal the root notice text"
    );
    assert_eq!(
        std::fs::read_to_string(&notices.third_party_notices_path)
            .expect("read THIRD-PARTY-NOTICES"),
        third_party_notices_text(),
        "THIRD-PARTY-NOTICES must equal the rendered bundle"
    );
}

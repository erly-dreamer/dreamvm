//! Unit tests for the rebar.lock parser.
//!
//! All inputs are hand-constructed source bytes covering the shapes
//! described in the scope doc's Definition of done.

use rizer_project_lock::{LockfileError, PackageSource, parse_rebar_lock};

// ---------------------------------------------------------------------------
// Empty / degenerate cases
// ---------------------------------------------------------------------------

#[test]
fn empty_bare_list_parses_to_empty_lockfile() {
    // rebar3 writes `[].` when there are no dependencies.
    let lf = parse_rebar_lock(b"[].").expect("should parse");
    assert_eq!(lf.format_version, None);
    assert!(lf.packages.is_empty());
}

#[test]
fn empty_tuple_with_empty_list() {
    let lf = parse_rebar_lock(br#"{"1.2.0", []}."#).expect("should parse");
    assert_eq!(lf.format_version.as_deref(), Some("1.2.0"));
    assert!(lf.packages.is_empty());
}

// ---------------------------------------------------------------------------
// Single hex package
// ---------------------------------------------------------------------------

#[test]
fn single_hex_package() {
    let input = br#"{"1.2.0",
[{<<"recon">>,{pkg,<<"recon">>,<<"2.5.6">>},0}]}."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    assert_eq!(lf.format_version.as_deref(), Some("1.2.0"));
    assert_eq!(lf.packages.len(), 1);
    let pkg = &lf.packages[0];
    assert_eq!(pkg.name, "recon");
    assert_eq!(pkg.level, Some(0));
    assert!(
        pkg.checksum_outer.is_none(),
        "rebar checksums not parsed at v0.1"
    );
    match &pkg.source {
        PackageSource::Hex {
            package,
            version,
            build_tools,
            repo,
        } => {
            assert_eq!(package, "recon");
            assert_eq!(version, "2.5.6");
            assert!(build_tools.is_empty());
            assert!(repo.is_none());
        }
        other => panic!("expected Hex, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Multiple hex packages
// ---------------------------------------------------------------------------

#[test]
fn multiple_hex_packages() {
    let input = br#"{"1.2.0",
[{<<"cowboy">>,{pkg,<<"cowboy">>,<<"2.10.0">>},0},
 {<<"cowlib">>,{pkg,<<"cowlib">>,<<"2.12.1">>},1},
 {<<"ranch">>,{pkg,<<"ranch">>,<<"1.8.0">>},1}]}."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    assert_eq!(lf.packages.len(), 3);
    assert_eq!(lf.packages[0].name, "cowboy");
    assert_eq!(lf.packages[1].name, "cowlib");
    assert_eq!(lf.packages[2].name, "ranch");
    assert_eq!(lf.packages[1].level, Some(1));
}

// ---------------------------------------------------------------------------
// Git package
// ---------------------------------------------------------------------------

#[test]
fn git_package() {
    let input = br#"{"1.2.0",
[{<<"mylib">>,{git,<<"https://github.com/example/mylib.git">>,<<"abc1234">>},0}]}."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    assert_eq!(lf.packages.len(), 1);
    match &lf.packages[0].source {
        PackageSource::Git {
            url,
            reference,
            sub_dir,
        } => {
            assert_eq!(url, "https://github.com/example/mylib.git");
            assert_eq!(reference, "abc1234");
            assert!(sub_dir.is_none());
        }
        other => panic!("expected Git, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// git_subdir package
// ---------------------------------------------------------------------------

#[test]
fn git_subdir_package() {
    let input = br#"{"1.2.0",
[{<<"plug">>,{git_subdir,<<"https://github.com/elixir-plug/plug.git">>,<<"v1.15.0">>,<<"lib">>},0}]}."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    assert_eq!(lf.packages.len(), 1);
    match &lf.packages[0].source {
        PackageSource::Git {
            url: _,
            reference,
            sub_dir,
        } => {
            assert_eq!(reference, "v1.15.0");
            assert_eq!(sub_dir.as_deref(), Some("lib"));
        }
        other => panic!("expected Git with sub_dir, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Unknown source tag -- surfaces as Unrecognised, not an error
// ---------------------------------------------------------------------------

#[test]
fn unknown_source_tag_tolerated() {
    let input = br#"{"1.2.0",
[{<<"mypkg">>,{path,<<"../mypkg">>},0}]}."#;
    let lf = parse_rebar_lock(input).expect("unknown source tag must not error");
    assert_eq!(lf.packages.len(), 1);
    match &lf.packages[0].source {
        PackageSource::Unrecognised { tag, .. } => {
            assert_eq!(tag, "path");
        }
        other => panic!("expected Unrecognised, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Order preservation
// ---------------------------------------------------------------------------

#[test]
fn order_is_preserved() {
    let input = br#"{"1.2.0",
[{<<"aaa">>,{pkg,<<"aaa">>,<<"1.0.0">>},0},
 {<<"bbb">>,{pkg,<<"bbb">>,<<"2.0.0">>},1},
 {<<"ccc">>,{pkg,<<"ccc">>,<<"3.0.0">>},2}]}."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    let names: Vec<_> = lf.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["aaa", "bbb", "ccc"]);
}

// ---------------------------------------------------------------------------
// Error variants
// ---------------------------------------------------------------------------

#[test]
fn error_not_lockfile_tuple_on_atom() {
    // Pass an atom as the top-level term.
    let err = parse_rebar_lock(b"ok.").expect_err("should error");
    assert!(
        matches!(err, LockfileError::NotLockfileTuple { .. }),
        "expected NotLockfileTuple, got {err:?}"
    );
}

#[test]
fn error_parse_on_invalid_erlang() {
    let err = parse_rebar_lock(b"{{{{not valid erlang").expect_err("should error");
    assert!(
        matches!(err, LockfileError::Parse { .. }),
        "expected Parse, got {err:?}"
    );
}

#[test]
fn error_bad_dep_entry_on_short_tuple() {
    // Dep entry with only 2 elements instead of 3.
    let input = br#"{"1.2.0",
[{<<"pkg">>,{pkg,<<"pkg">>,<<"1.0.0">>}}]}."#;
    let err = parse_rebar_lock(input).expect_err("should error on malformed dep entry");
    assert!(
        matches!(err, LockfileError::BadDepEntry { .. }),
        "expected BadDepEntry, got {err:?}"
    );
}

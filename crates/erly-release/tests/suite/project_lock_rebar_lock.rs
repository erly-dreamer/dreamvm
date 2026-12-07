//! Unit tests for the rebar.lock parser.
//!
//! All inputs are hand-constructed source bytes covering the shapes
//! described in the scope doc's Definition of done.

use erly_release::project_lock::{LockfileError, PackageSource, parse_rebar_lock};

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
        "no second term present -- checksum_outer must be None"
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
    // Per rebar_git_resource.erl, rebar3 lock-resolves git deps to the
    // {ref, Sha} tuple form regardless of the original spec.
    let input = br#"{"1.2.0",
[{<<"mylib">>,{git,"https://github.com/example/mylib.git",{ref,"abc1234"}},0}]}."#;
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

#[test]
fn git_package_with_branch_and_tag_tuple_shapes() {
    // Defensively support {branch, _} and {tag, _} too -- rebar3's
    // pre-resolution forms can technically appear in custom workflows.
    // The wrapper tag is dropped; only the inner string surfaces.
    let input = br#"{"1.2.0",
[{<<"a">>,{git,"u1",{branch,"main"}},0},
 {<<"b">>,{git,"u2",{tag,"v1.0"}},0}]}."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    assert_eq!(lf.packages.len(), 2);
    match &lf.packages[0].source {
        PackageSource::Git { reference, .. } => assert_eq!(reference, "main"),
        other => panic!("expected Git, got {other:?}"),
    }
    match &lf.packages[1].source {
        PackageSource::Git { reference, .. } => assert_eq!(reference, "v1.0"),
        other => panic!("expected Git, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// git_subdir package
// ---------------------------------------------------------------------------

#[test]
fn git_subdir_package() {
    // Per rebar_git_subdir_resource.erl, git_subdir locks resolve to
    // {ref, Sha} as well.
    let input = br#"{"1.2.0",
[{<<"plug">>,{git_subdir,"https://github.com/elixir-plug/plug.git",{ref,"abc1234"},"lib"},0}]}."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    assert_eq!(lf.packages.len(), 1);
    match &lf.packages[0].source {
        PackageSource::Git {
            url: _,
            reference,
            sub_dir,
        } => {
            assert_eq!(reference, "abc1234");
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
    // The input order is deliberately not alphabetical: a parser that
    // sorted package names would satisfy an alphabetically ordered
    // expectation, so this test pins source order specifically.
    let input = br#"{"1.2.0",
[{<<"mmm">>,{pkg,<<"mmm">>,<<"3.0.0">>},0},
 {<<"aaa">>,{pkg,<<"aaa">>,<<"1.0.0">>},1},
 {<<"zzz">>,{pkg,<<"zzz">>,<<"2.0.0">>},2}]}."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    let names: Vec<_> = lf.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["mmm", "aaa", "zzz"]);
}

// ---------------------------------------------------------------------------
// pkg_hash / pkg_hash_ext second-term parsing
// ---------------------------------------------------------------------------

#[test]
fn second_term_checksums_populated() {
    // Both terms present: first term has one hex dep, second term has both
    // pkg_hash and pkg_hash_ext entries for it.
    let input = br#"{"1.2.0",
[{<<"recon">>,{pkg,<<"recon">>,<<"2.5.6">>},0}]}.
[
 {pkg_hash,[
  {<<"recon">>, <<"9052588E83BFEDFD9B72E1034532AEE2A5369D9D9343B61AEB7FBCE761010741">>}]},
 {pkg_hash_ext,[
  {<<"recon">>, <<"96C6799792D735CC0F0FD0F86267E9D351E63339CBE03DF9D162010CEFC26BB0">>}]}
]."#;
    let lf = parse_rebar_lock(input).expect("should parse with second term");
    assert_eq!(lf.packages.len(), 1);
    let pkg = &lf.packages[0];
    assert_eq!(pkg.name, "recon");
    assert_eq!(
        pkg.checksum_inner.as_deref(),
        Some("9052588E83BFEDFD9B72E1034532AEE2A5369D9D9343B61AEB7FBCE761010741"),
        "pkg_hash supplies the inner checksum"
    );
    assert_eq!(
        pkg.checksum_outer.as_deref(),
        Some("96C6799792D735CC0F0FD0F86267E9D351E63339CBE03DF9D162010CEFC26BB0"),
        "pkg_hash_ext supplies the outer checksum"
    );
}

#[test]
fn no_second_term_checksums_are_none() {
    // Only the first term present: checksums must stay None.
    let input = br#"{"1.2.0",
[{<<"recon">>,{pkg,<<"recon">>,<<"2.5.6">>},0}]}."#;
    let lf = parse_rebar_lock(input).expect("should parse without second term");
    assert_eq!(lf.packages.len(), 1);
    let pkg = &lf.packages[0];
    assert!(
        pkg.checksum_outer.is_none(),
        "no second term -- checksum_outer must be None"
    );
    assert!(
        pkg.checksum_inner.is_none(),
        "no second term -- checksum_inner must be None"
    );
}

#[test]
fn checksums_attach_only_to_hex_packages() {
    // rebar3 expands hashes into `pkg` locks only, so a git dep named in the
    // hash proplists still has no checksum.
    let input = br#"{"1.2.0",
[{<<"mylib">>,{git,"https://example.invalid/mylib.git",{ref,"abc1234"}},0}]}.
[{pkg_hash,[{<<"mylib">>,<<"AAAA">>}]},{pkg_hash_ext,[{<<"mylib">>,<<"BBBB">>}]}]."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    let pkg = &lf.packages[0];
    assert!(matches!(pkg.source, PackageSource::Git { .. }));
    assert!(pkg.checksum_inner.is_none());
    assert!(pkg.checksum_outer.is_none());
}

#[test]
fn repeated_hash_metadata_keeps_the_first_entry() {
    // rebar3 reads both the tag and the per-name hash with
    // `proplists:get_value`, which returns the first match.
    let input = br#"{"1.2.0",
[{<<"recon">>,{pkg,<<"recon">>,<<"2.5.6">>},0}]}.
[{pkg_hash,[{<<"recon">>,<<"INNER1">>},{<<"recon">>,<<"INNER2">>}]},
 {pkg_hash_ext,[{<<"recon">>,<<"OUTER1">>}]},
 {pkg_hash_ext,[{<<"recon">>,<<"OUTER2">>}]}]."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    let pkg = &lf.packages[0];
    assert_eq!(pkg.checksum_inner.as_deref(), Some("INNER1"));
    assert_eq!(pkg.checksum_outer.as_deref(), Some("OUTER1"));

    // The first entry wins even when its checksum is not a string.
    let input = br#"{"1.2.0",
[{<<"p">>,{pkg,<<"p">>,<<"1.0.0">>},0}]}.
[{pkg_hash,[{<<"p">>,undefined},{<<"p">>,<<"ABCD">>}]}]."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    assert_eq!(lf.packages[0].checksum_inner, None);
}

#[test]
fn a_malformed_first_hash_tag_shadows_a_later_valid_one() {
    // `proplists:get_value(pkg_hash, ...)` stops at the first tuple keyed
    // `pkg_hash` and returns the default for any shape but `{Key, Value}`, so
    // the later well-formed entry is never reached. A bare atom ends the
    // lookup the same way.
    for shadow in ["{pkg_hash,ignored,ignored}", "pkg_hash"] {
        let input = format!(
            r#"{{"1.2.0",
[{{<<"p">>,{{pkg,<<"p">>,<<"1.0.0">>}},0}}]}}.
[{shadow},{{pkg_hash,[{{<<"p">>,<<"LATER">>}}]}},{{pkg_hash_ext,[{{<<"p">>,<<"OUTER">>}}]}}]."#
        );
        let lf = parse_rebar_lock(input.as_bytes()).expect("should parse");
        assert_eq!(lf.packages[0].checksum_inner, None, "{shadow}");
        assert_eq!(
            lf.packages[0].checksum_outer.as_deref(),
            Some("OUTER"),
            "{shadow}"
        );
    }
}

#[test]
fn hash_keys_match_by_term_identity_not_decoded_text() {
    // `proplists:get_value/3` compares keys with `=:=`: the charlist `"p"` is
    // not the binary `<<"p">>`, so it neither shadows nor supplies the hash.
    let input = br#"{"1.2.0",
[{<<"p">>,{pkg,<<"p">>,<<"1.0.0">>},0}]}.
[{pkg_hash,[{"p",ignored,ignored},{"p",<<"WRONG">>},{<<"p">>,<<"GOOD">>}]},
 {pkg_hash_ext,[{"p",<<"WRONG">>},{<<"p">>,<<"OUTER">>}]}]."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    assert_eq!(lf.packages[0].checksum_inner.as_deref(), Some("GOOD"));
    assert_eq!(lf.packages[0].checksum_outer.as_deref(), Some("OUTER"));

    // A charlist dependency name is served only by a charlist key.
    let input = br#"{"1.2.0",
[{"p",{pkg,<<"p">>,<<"1.0.0">>},0}]}.
[{pkg_hash,[{<<"p">>,<<"WRONG">>},{"p",<<"GOOD">>}]}]."#;
    let lf = parse_rebar_lock(input).expect("should parse");
    assert_eq!(lf.packages[0].checksum_inner.as_deref(), Some("GOOD"));
}

#[test]
fn malformed_second_term_is_tolerated() {
    // Second term is an atom, not a list -- parse must not fail; checksums
    // must be None (best-effort enrichment).
    let input = br#"{"1.2.0",
[{<<"recon">>,{pkg,<<"recon">>,<<"2.5.6">>},0}]}.
ok."#;
    let lf = parse_rebar_lock(input).expect("malformed second term must not fail parse");
    assert_eq!(lf.packages.len(), 1);
    let pkg = &lf.packages[0];
    assert!(pkg.checksum_outer.is_none());
    assert!(pkg.checksum_inner.is_none());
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
fn error_rebar_parse_on_invalid_erlang() {
    let err = parse_rebar_lock(b"{{{{not valid erlang").expect_err("should error");
    assert!(
        matches!(err, LockfileError::RebarParse { .. }),
        "expected RebarParse, got {err:?}"
    );
    // The typed source chain must survive: callers downcast through
    // Error::source() to erly_etf::consult::ParseError, not a String.
    let src = std::error::Error::source(&err)
        .and_then(|s| s.downcast_ref::<erly_etf::consult::ParseError>());
    assert!(
        src.is_some(),
        "RebarParse source must downcast to erly_etf::consult::ParseError"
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

// ---------------------------------------------------------------------------
// Dependency level range
// ---------------------------------------------------------------------------

/// `LockedPackage::level` is a `u32`, so every level up to `u32::MAX` must
/// parse even though the consult parser carries values above `i32::MAX` as a
/// big integer; anything outside the field's range is a typed error.
#[test]
fn level_covers_the_whole_u32_range_and_rejects_the_rest() {
    let lock = |level: &str| {
        let input =
            format!(r#"{{"1.2.0",[{{<<"recon">>,{{pkg,<<"recon">>,<<"2.5.6">>}},{level}}}]}}."#);
        parse_rebar_lock(input.as_bytes())
    };
    for (level, expected) in [
        ("0", 0u32),
        ("255", 255),
        ("2147483647", 2_147_483_647),
        ("2147483648", 2_147_483_648),
        ("3000000000", 3_000_000_000),
        ("4294967295", u32::MAX),
        ("16#FFFFFFFF", u32::MAX),
    ] {
        let lf = lock(level).unwrap_or_else(|e| panic!("level {level}: {e:?}"));
        assert_eq!(lf.packages[0].level, Some(expected), "level {level}");
    }
    for level in ["4294967296", "99999999999999999999", "-1", "1.5", "foo"] {
        assert!(
            matches!(lock(level), Err(LockfileError::BadDepEntry { .. })),
            "level {level} must be a BadDepEntry"
        );
    }
}

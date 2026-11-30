//! Unit tests for the mix.lock parser.
//!
//! All inputs are hand-constructed source bytes covering the shapes
//! described in the scope doc's Definition of done.

use erly_release::project_lock::{LockfileError, PackageSource, parse_mix_lock};

// ---------------------------------------------------------------------------
// Empty map
// ---------------------------------------------------------------------------

#[test]
fn empty_map_parses_to_empty_lockfile() {
    let lf = parse_mix_lock(b"%{}").expect("should parse");
    assert_eq!(lf.format_version, None);
    assert!(lf.packages.is_empty());
}

#[test]
fn empty_map_with_whitespace() {
    let lf = parse_mix_lock(b"%{\n}").expect("should parse");
    assert!(lf.packages.is_empty());
}

// ---------------------------------------------------------------------------
// Single hex entry
// ---------------------------------------------------------------------------

#[test]
fn single_hex_entry() {
    let input = br#"%{
  "decimal": {:hex, :decimal, "2.3.0", "3ad6255aa77b4a3c4f818171b12d237500e63525c2fd056699967a3e7ea20f62", [:mix], [], "hexpm", "a4d66355cb29cb47c3cf30e71329e58361cfcb37c34235ef3bf1d7bf3773aeac"},
}"#;
    let lf = parse_mix_lock(input).expect("should parse");
    assert_eq!(lf.format_version, None);
    assert_eq!(lf.packages.len(), 1);
    let pkg = &lf.packages[0];
    assert_eq!(pkg.name, "decimal");
    assert!(pkg.level.is_none());
    assert_eq!(
        pkg.checksum_inner.as_deref(),
        Some("3ad6255aa77b4a3c4f818171b12d237500e63525c2fd056699967a3e7ea20f62"),
        "position 3 is the inner checksum"
    );
    assert_eq!(
        pkg.checksum_outer.as_deref(),
        Some("a4d66355cb29cb47c3cf30e71329e58361cfcb37c34235ef3bf1d7bf3773aeac"),
        "position 7 is the outer checksum"
    );
    match &pkg.source {
        PackageSource::Hex {
            package,
            version,
            build_tools,
            repo,
        } => {
            assert_eq!(package, "decimal");
            assert_eq!(version, "2.3.0");
            assert_eq!(build_tools, &["mix"]);
            assert_eq!(repo.as_deref(), Some("hexpm"));
        }
        other => panic!("expected Hex, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Git entry
// ---------------------------------------------------------------------------

#[test]
fn git_entry() {
    let input = br#"%{
  "db_connection": {:git, "https://github.com/elixir-ecto/db_connection.git", "ce227e06605b77540c6b27bc94acddaf4e7ae027", [branch: "master"]},
}"#;
    let lf = parse_mix_lock(input).expect("should parse");
    assert_eq!(lf.packages.len(), 1);
    let pkg = &lf.packages[0];
    assert_eq!(pkg.name, "db_connection");
    match &pkg.source {
        PackageSource::Git {
            url,
            reference,
            sub_dir,
        } => {
            assert_eq!(url, "https://github.com/elixir-ecto/db_connection.git");
            assert_eq!(reference, "ce227e06605b77540c6b27bc94acddaf4e7ae027");
            assert!(sub_dir.is_none());
        }
        other => panic!("expected Git, got {other:?}"),
    }
    assert!(pkg.checksum_outer.is_none());
}

// ---------------------------------------------------------------------------
// Multiple entries
// ---------------------------------------------------------------------------

#[test]
fn multiple_hex_entries() {
    let input = br#"%{
  "benchee": {:hex, :benchee, "1.5.0", "4d812c31d54b0ec0167e91278e7de3f596324a78a096fd3d0bea68bb0c513b10", [:mix], [], "hexpm", "5b075393aea81b8ae74eadd1c28b1d87e8a63696c649d8293db7c4df3eb67535"},
  "decimal": {:hex, :decimal, "2.3.0", "3ad6255aa77b4a3c4f818171b12d237500e63525c2fd056699967a3e7ea20f62", [:mix], [], "hexpm", "a4d66355cb29cb47c3cf30e71329e58361cfcb37c34235ef3bf1d7bf3773aeac"},
  "telemetry": {:hex, :telemetry, "1.3.0", "fedebbae410d715cf8e7062c96a1ef32ec22e764197f70cda73d82778d61e7a2", [:rebar3], [], "hexpm", "7015fc8919dbe63764f4b4b87a95b7c0996bd539e0d499be6ec9d7f3875b79e6"},
}"#;
    let lf = parse_mix_lock(input).expect("should parse");
    assert_eq!(lf.packages.len(), 3);
    assert_eq!(lf.packages[0].name, "benchee");
    assert_eq!(lf.packages[1].name, "decimal");
    assert_eq!(lf.packages[2].name, "telemetry");

    // Check rebar3 build tool
    match &lf.packages[2].source {
        PackageSource::Hex { build_tools, .. } => {
            assert_eq!(build_tools, &["rebar3"]);
        }
        other => panic!("expected Hex, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Unknown source tag -- surfaces as Unrecognised, not an error
// ---------------------------------------------------------------------------

#[test]
fn unknown_source_tag_tolerated() {
    let input = br#"%{
  "local_dep": {:path, "../local_dep"},
}"#;
    let lf = parse_mix_lock(input).expect("unknown source tag must not error");
    assert_eq!(lf.packages.len(), 1);
    match &lf.packages[0].source {
        PackageSource::Unrecognised { tag, .. } => {
            assert_eq!(tag, "path");
        }
        other => panic!("expected Unrecognised, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Legacy hex tuple arities
//
// The `:hex` tuple grew: `repo` was appended at position 6 and
// `outer_checksum` at position 7. Hex reads shorter entries via
// `Kernel.destructure/2` and only warns at `tuple_size >= 9`, so a
// lock file that has not been regenerated since is still valid input.
// Verified by running Hex 2.5.1's `Hex.Utils.lock/1` on each arity.
// ---------------------------------------------------------------------------

#[test]
fn legacy_six_element_hex_tuple() {
    // No repo, no outer checksum.
    let input = br#"%{
  "old_dep": {:hex, :old_dep, "0.1.0", "DEADBEEF", [:mix], []},
}"#;
    let lf = parse_mix_lock(input).expect("6-element hex tuple must parse");
    assert_eq!(lf.packages.len(), 1);
    let pkg = &lf.packages[0];
    assert_eq!(pkg.name, "old_dep");
    assert_eq!(
        pkg.checksum_inner.as_deref(),
        Some("DEADBEEF"),
        "position 3 is the inner checksum in every arity"
    );
    assert!(
        pkg.checksum_outer.is_none(),
        "no outer checksum in the 6-element form"
    );
    match &pkg.source {
        PackageSource::Hex {
            version,
            build_tools,
            repo,
            ..
        } => {
            assert_eq!(version, "0.1.0");
            assert_eq!(build_tools, &["mix"]);
            assert!(
                repo.is_none(),
                "no repo in the 6-element form; we report absence rather \
                 than synthesising Hex's \"hexpm\" default"
            );
        }
        other => panic!("expected Hex, got {other:?}"),
    }
}

#[test]
fn legacy_seven_element_hex_tuple() {
    // Repo present, outer checksum still absent. A non-hexpm repo proves
    // the value is read from the file rather than defaulted.
    let input = br#"%{
  "mid_dep": {:hex, :mid_dep, "1.0.0", "CAFEBABE", [:rebar3], [], "myorg"},
}"#;
    let lf = parse_mix_lock(input).expect("7-element hex tuple must parse");
    assert_eq!(lf.packages.len(), 1);
    let pkg = &lf.packages[0];
    assert_eq!(pkg.name, "mid_dep");
    assert_eq!(pkg.checksum_inner.as_deref(), Some("CAFEBABE"));
    assert!(pkg.checksum_outer.is_none());
    match &pkg.source {
        PackageSource::Hex {
            build_tools, repo, ..
        } => {
            assert_eq!(build_tools, &["rebar3"]);
            assert_eq!(repo.as_deref(), Some("myorg"));
        }
        other => panic!("expected Hex, got {other:?}"),
    }
}

#[test]
fn hex_tuple_shorter_than_six_rejected() {
    // Below 6 the tuple no longer carries build tools and deps; there is
    // no format revision that short, so it is malformed input and gets a
    // typed error rather than a padded-with-None decode.
    let input = br#"%{
  "tiny": {:hex, :tiny, "0.1.0", "AAAA"},
}"#;
    let err = parse_mix_lock(input).expect_err("5-element hex tuple must be rejected");
    match err {
        LockfileError::BadMixEntry { name, detail } => {
            assert_eq!(name, "tiny");
            assert!(
                detail.contains("at least 6"),
                "detail should name the minimum arity, got {detail:?}"
            );
        }
        other => panic!("expected BadMixEntry, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Map with and without trailing comma
// ---------------------------------------------------------------------------

#[test]
fn map_with_trailing_comma() {
    let input = br#"%{
  "telemetry": {:hex, :telemetry, "1.3.0", "fedebbae410d715cf8e7062c96a1ef32ec22e764197f70cda73d82778d61e7a2", [:rebar3], [], "hexpm", "7015fc8919dbe63764f4b4b87a95b7c0996bd539e0d499be6ec9d7f3875b79e6"},
}"#;
    let lf = parse_mix_lock(input).expect("trailing comma must parse");
    assert_eq!(lf.packages.len(), 1);
}

#[test]
fn map_without_trailing_comma() {
    let input = br#"%{
  "telemetry": {:hex, :telemetry, "1.3.0", "fedebbae410d715cf8e7062c96a1ef32ec22e764197f70cda73d82778d61e7a2", [:rebar3], [], "hexpm", "7015fc8919dbe63764f4b4b87a95b7c0996bd539e0d499be6ec9d7f3875b79e6"}
}"#;
    let lf = parse_mix_lock(input).expect("no trailing comma must also parse");
    assert_eq!(lf.packages.len(), 1);
}

// ---------------------------------------------------------------------------
// Order preservation
// ---------------------------------------------------------------------------

#[test]
fn order_is_preserved() {
    let input = br#"%{
  "aaa": {:hex, :aaa, "1.0.0", "0000000000000000000000000000000000000000000000000000000000000001", [:mix], [], "hexpm", "0000000000000000000000000000000000000000000000000000000000000002"},
  "bbb": {:hex, :bbb, "2.0.0", "0000000000000000000000000000000000000000000000000000000000000003", [:mix], [], "hexpm", "0000000000000000000000000000000000000000000000000000000000000004"},
  "ccc": {:hex, :ccc, "3.0.0", "0000000000000000000000000000000000000000000000000000000000000005", [:mix], [], "hexpm", "0000000000000000000000000000000000000000000000000000000000000006"},
}"#;
    let lf = parse_mix_lock(input).expect("should parse");
    let names: Vec<_> = lf.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["aaa", "bbb", "ccc"]);
}

// ---------------------------------------------------------------------------
// Error variants
// ---------------------------------------------------------------------------

#[test]
fn error_not_mix_map_on_plain_string() {
    // A plain Elixir string is not a map literal.
    let err = parse_mix_lock(br#""hello""#).expect_err("should error");
    assert!(
        matches!(err, LockfileError::NotMixMap { .. }),
        "expected NotMixMap, got {err:?}"
    );
}

#[test]
fn error_mix_utf8_on_invalid_utf8() {
    // Invalid UTF-8 bytes.
    let err = parse_mix_lock(b"\xff\xfe").expect_err("should error");
    assert!(
        matches!(err, LockfileError::MixUtf8 { .. }),
        "expected MixUtf8, got {err:?}"
    );
    // The typed Utf8Error must survive for callers to downcast.
    let src = std::error::Error::source(&err).and_then(|s| s.downcast_ref::<std::str::Utf8Error>());
    assert!(
        src.is_some(),
        "MixUtf8 source must downcast to std::str::Utf8Error"
    );
}

#[test]
fn error_mix_syntax_on_garbage_input() {
    // A map literal with an incomplete entry: tree-sitter flags a syntax
    // error (missing value after `=>`).
    let err = parse_mix_lock(b"%{ \"a\" => }").expect_err("should error");
    assert!(
        matches!(err, LockfileError::MixSyntax { .. }),
        "expected MixSyntax, got {err:?}"
    );
    // The typed MixSyntaxError must survive for callers to downcast.
    let src = std::error::Error::source(&err)
        .and_then(|s| s.downcast_ref::<erly_release::project_lock::MixSyntaxError>());
    assert!(
        src.is_some(),
        "MixSyntax source must downcast to MixSyntaxError"
    );
}

#[test]
fn error_bad_mix_entry_on_non_tuple_value() {
    // Map entry whose value is not a tuple.
    let input = br#"%{
  "bad": "not_a_tuple",
}"#;
    let err = parse_mix_lock(input).expect_err("non-tuple value should error");
    assert!(
        matches!(err, LockfileError::BadMixEntry { .. }),
        "expected BadMixEntry, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Map keys: Mix reads the lock by dependency app atom
// ---------------------------------------------------------------------------

const DECIMAL_HEX: &str = r#"{:hex, :decimal, "2.3.0", "3ad6255aa77b4a3c4f818171b12d237500e63525c2fd056699967a3e7ea20f62", [:mix], [], "hexpm", "a4d66355cb29cb47c3cf30e71329e58361cfcb37c34235ef3bf1d7bf3773aeac"}"#;

#[test]
fn atom_arrow_key_is_the_same_package_as_the_keyword_form() {
    let keyword = parse_mix_lock(format!("%{{\"decimal\": {DECIMAL_HEX}}}").as_bytes())
        .expect("keyword form parses");
    for spelling in ["decimal:", ":decimal =>", ":\"decimal\" =>"] {
        let input = format!("%{{{spelling} {DECIMAL_HEX}}}");
        let lf = parse_mix_lock(input.as_bytes()).expect("atom key parses");
        assert_eq!(lf, keyword, "{spelling}");
    }
    let pkg = &keyword.packages[0];
    assert_eq!(pkg.name, "decimal");
    match &pkg.source {
        PackageSource::Hex {
            package,
            version,
            build_tools,
            repo,
        } => {
            assert_eq!(package, "decimal");
            assert_eq!(version, "2.3.0");
            assert_eq!(build_tools, &["mix"]);
            assert_eq!(repo.as_deref(), Some("hexpm"));
        }
        other => panic!("expected Hex, got {other:?}"),
    }
}

#[test]
fn string_keyed_entries_are_skipped_as_mix_skips_them() {
    // `"decimal" => ...` is the string key "decimal", which Mix never looks
    // up; `"telemetry": ...` is the atom key :telemetry. Elixir requires the
    // keyword entries to come last.
    let input = format!(
        "%{{\n  \"decimal\" => {DECIMAL_HEX},\n  \"bad\" => :not_a_tuple,\n  \"telemetry\": {{:hex, :telemetry, \"1.3.0\", \"112233\", [:rebar3], [], \"hexpm\", \"445566\"}},\n}}"
    );
    let lf = parse_mix_lock(input.as_bytes()).expect("mixed keys parse");
    let names: Vec<_> = lf.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["telemetry"]);
}

#[test]
fn repeated_key_keeps_its_first_position_and_last_value() {
    // Elixir evaluates `%{"a": x, a: y}` to `%{a: y}`, so an earlier
    // malformed value is replaced, not reported.
    let input = br#"%{
  "a": :broken,
  "b": {:hex, :b, "1.0.0", "", [:mix], []},
  a: {:hex, :a, "2.0.0", "", [:mix], []},
}"#;
    let lf = parse_mix_lock(input).expect("repeated key parses");
    let versions: Vec<_> = lf
        .packages
        .iter()
        .map(|p| match &p.source {
            PackageSource::Hex { version, .. } => (p.name.as_str(), version.as_str()),
            other => panic!("expected Hex, got {other:?}"),
        })
        .collect();
    assert_eq!(versions, [("a", "2.0.0"), ("b", "1.0.0")]);
}

#[test]
fn git_entry_with_atom_arrow_key_parses() {
    let input = br#"%{
  :db_connection => {:git, "https://github.com/elixir-ecto/db_connection.git", "ce227e06605b77540c6b27bc94acddaf4e7ae027", [branch: "master"]},
}"#;
    let lf = parse_mix_lock(input).expect("=> git syntax must parse");
    assert_eq!(lf.packages.len(), 1);
    let pkg = &lf.packages[0];
    assert_eq!(pkg.name, "db_connection");
    assert_eq!(
        pkg.source,
        PackageSource::Git {
            url: "https://github.com/elixir-ecto/db_connection.git".to_string(),
            reference: "ce227e06605b77540c6b27bc94acddaf4e7ae027".to_string(),
            sub_dir: None,
        }
    );
}

// ---------------------------------------------------------------------------
// Git lock options
// ---------------------------------------------------------------------------

#[test]
fn git_subdir_option_sets_sub_dir() {
    // Mix records `:subdir` (and `:depth`) among a git dep's lock options.
    let input = br#"%{
  "mono": {:git, "https://example.com/mono.git", "abc123", [branch: "main", subdir: "pkgs/mono", depth: 1]},
}"#;
    let lf = parse_mix_lock(input).expect("git options parse");
    assert_eq!(
        lf.packages[0].source,
        PackageSource::Git {
            url: "https://example.com/mono.git".to_string(),
            reference: "abc123".to_string(),
            sub_dir: Some("pkgs/mono".to_string()),
        }
    );
}

#[test]
fn git_subdir_option_of_the_wrong_type_errors() {
    let input = br#"%{
  "mono": {:git, "https://example.com/mono.git", "abc123", [subdir: :pkgs]},
}"#;
    let err = parse_mix_lock(input).expect_err("atom subdir must error");
    assert!(
        matches!(&err, LockfileError::BadMixEntry { name, detail } if name == "mono" && detail.contains("subdir")),
        "{err:?}"
    );
}

#[test]
fn git_options_that_are_not_a_list_error() {
    let input = br#"%{
  "mono": {:git, "https://example.com/mono.git", "abc123", :main},
}"#;
    let err = parse_mix_lock(input).expect_err("non-list options must error");
    assert!(matches!(err, LockfileError::BadMixEntry { .. }), "{err:?}");
}

// ---------------------------------------------------------------------------
// Hex fields present with the wrong type
// ---------------------------------------------------------------------------

#[test]
fn hex_fields_of_the_wrong_type_error() {
    for (tuple, field) in [
        (
            r#"{:hex, :d, "1.0.0", :sum, [:mix], [], "hexpm", "aa"}"#,
            "inner checksum",
        ),
        (
            r#"{:hex, :d, "1.0.0", "aa", :mix, [], "hexpm", "aa"}"#,
            "build tools",
        ),
        (
            r#"{:hex, :d, "1.0.0", "aa", [:mix, "rebar3"], [], "hexpm", "aa"}"#,
            "build tools",
        ),
        (
            r#"{:hex, :d, "1.0.0", "aa", [:mix], [], :hexpm, "aa"}"#,
            "repository",
        ),
        (
            r#"{:hex, :d, "1.0.0", "aa", [:mix], [], "hexpm", :bb}"#,
            "outer checksum",
        ),
    ] {
        let input = format!("%{{\"d\": {tuple}}}");
        let err = parse_mix_lock(input.as_bytes()).expect_err(tuple);
        match &err {
            LockfileError::BadMixEntry { name, detail } => {
                assert_eq!(name, "d");
                assert!(detail.contains(field), "{tuple}: {detail}");
            }
            other => panic!("{tuple}: expected BadMixEntry, got {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Literal grammar and nesting
// ---------------------------------------------------------------------------

#[test]
fn number_literals_follow_elixir_grammar() {
    for number in [
        "1", "-1", "1_000", "0xFF", "0o17", "0b101", "1.5", "1.5e-3", "2.0E10",
    ] {
        let input = format!("%{{\"u\": {{:other, {number}}}}}");
        assert!(parse_mix_lock(input.as_bytes()).is_ok(), "{number}");
    }
    for number in ["1abc", "1_", "1__0", "0x", "0xZ", "1e5", "1.5e", "2@a"] {
        let input = format!("%{{\"u\": {{:other, {number}}}}}");
        let err = parse_mix_lock(input.as_bytes()).expect_err(number);
        assert!(
            matches!(err, LockfileError::MixSyntax { .. }),
            "{number}: {err:?}"
        );
    }
}

#[test]
fn nesting_limit_counts_each_container_once() {
    // 128 containers in all, the top-level map included, is the limit. A
    // keyword item is the 2-tuple it builds, so it counts as one too.
    let nested = |lists: usize| {
        format!(
            "%{{\"u\": {{:other, {}{}}}}}",
            "[".repeat(lists),
            "]".repeat(lists)
        )
    };
    // map + tuple + 126 lists = 128 containers.
    assert!(parse_mix_lock(nested(126).as_bytes()).is_ok());
    let err = parse_mix_lock(nested(127).as_bytes()).expect_err("129 containers");
    assert!(matches!(err, LockfileError::MixSyntax { .. }), "{err:?}");

    let keywords = |pairs: usize| format!("%{{p: {{:custom, [{}0]}}}}", "a: ".repeat(pairs));
    // map + tuple + list + 125 keyword pairs = 128 containers.
    assert!(parse_mix_lock(keywords(125).as_bytes()).is_ok());
    for pairs in [126, 129, 100_000] {
        let err = parse_mix_lock(keywords(pairs).as_bytes()).expect_err("too deep");
        assert!(matches!(err, LockfileError::MixSyntax { .. }), "{err:?}");
    }
}

#[test]
fn unset_hex_and_git_fields_are_absent() {
    // Mix and Hex read `nil` and `false` in these positions as unset.
    let input = br#"%{
  "d": {:hex, :d, "1.0.0", nil, nil, [], false, nil},
  "e": {:hex, :e, "1.0.0", false, false, [], nil, false},
  "g": {:git, "https://example.com/g.git", "abc", [subdir: nil]},
  "h": {:git, "https://example.com/h.git", "abc", [subdir: false]},
}"#;
    let lf = parse_mix_lock(input).expect("unset fields parse");
    for pkg in &lf.packages[..2] {
        assert_eq!(pkg.checksum_inner, None);
        assert_eq!(pkg.checksum_outer, None);
        match &pkg.source {
            PackageSource::Hex {
                build_tools, repo, ..
            } => {
                assert!(build_tools.is_empty());
                assert_eq!(*repo, None);
            }
            other => panic!("expected Hex, got {other:?}"),
        }
    }
    for pkg in &lf.packages[2..] {
        assert!(
            matches!(&pkg.source, PackageSource::Git { sub_dir: None, .. }),
            "{:?}",
            pkg.source
        );
    }
}

#[test]
fn quoted_atom_keys_are_compared_after_unescaping() {
    // Elixir evaluates `%{:"\u0061" => x, a: y}` to `%{a: y}`.
    let input = br#"%{:"\u0061" => {:first}, :"\x62\u{63}" => {:third}, a: {:second}}"#;
    let lf = parse_mix_lock(input).expect("escaped keys parse");
    let names: Vec<_> = lf
        .packages
        .iter()
        .map(|p| match &p.source {
            PackageSource::Unrecognised { tag, .. } => (p.name.as_str(), tag.as_str()),
            other => panic!("expected Unrecognised, got {other:?}"),
        })
        .collect();
    assert_eq!(names, [("a", "second"), ("bc", "third")]);
}

#[test]
fn string_escapes_follow_elixir() {
    let input = b"%{\"p\": {:git, \"a\\sb\\tc\\q\\#d\\u{1F600}\\\n\\x41\", \"r\", []}}";
    let lf = parse_mix_lock(input).expect("escapes parse");
    match &lf.packages[0].source {
        PackageSource::Git { url, .. } => assert_eq!(url, "a b\tcq#d\u{1F600}A"),
        other => panic!("expected Git, got {other:?}"),
    }
    for bad in [
        &br#"%{"p": {:path, "\xZZ"}}"#[..],
        br#"%{"p": {:path, "\xE9"}}"#,
        br#"%{"p": {:path, "\u{D800}"}}"#,
        br#"%{"p": {:path, "\u12"}}"#,
    ] {
        let err = parse_mix_lock(bad).expect_err("bad escape");
        assert!(matches!(err, LockfileError::MixSyntax { .. }), "{err:?}");
    }
}

#[test]
fn unrecognised_payload_joins_element_source_text() {
    let input = br#"%{"p": {:path, "../p",   [in_umbrella: true]}}"#;
    let lf = parse_mix_lock(input).expect("parses");
    assert_eq!(
        lf.packages[0].source,
        PackageSource::Unrecognised {
            tag: "path".to_string(),
            payload: r#""../p", [in_umbrella: true]"#.to_string(),
        }
    );
}

// ---------------------------------------------------------------------------
// Git entry element-kind validation
// ---------------------------------------------------------------------------

#[test]
fn git_entry_url_not_string_errors() {
    // elements[1] is an atom, not a string -- must produce BadMixEntry.
    let input = br#"%{
  "bad_git": {:git, :not_a_url, "abc123def456", []},
}"#;
    let err = parse_mix_lock(input).expect_err("atom url must error");
    match &err {
        LockfileError::BadMixEntry { name, detail } => {
            assert_eq!(name, "bad_git");
            assert!(
                detail.contains("url") || detail.contains("tuple[1]"),
                "detail must mention field: {detail:?}"
            );
        }
        other => panic!("expected BadMixEntry, got {other:?}"),
    }
}

#[test]
fn git_entry_ref_not_string_errors() {
    // elements[2] is an atom, not a string -- must produce BadMixEntry.
    let input = br#"%{
  "bad_git": {:git, "https://example.com/repo.git", :not_a_ref, []},
}"#;
    let err = parse_mix_lock(input).expect_err("atom ref must error");
    match &err {
        LockfileError::BadMixEntry { name, detail } => {
            assert_eq!(name, "bad_git");
            assert!(
                detail.contains("ref") || detail.contains("tuple[2]"),
                "detail must mention field: {detail:?}"
            );
        }
        other => panic!("expected BadMixEntry, got {other:?}"),
    }
}

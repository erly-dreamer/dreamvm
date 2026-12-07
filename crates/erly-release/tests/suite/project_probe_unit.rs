//! Unit tests for per-parser happy paths, error variants, latin1_escape
//! decoder, and ANSI stripper. All use constructed inputs -- no subprocess,
//! no oracle files.

use erly_release::project_probe::{
    ParseError, ProbeError, SourceTag, ToolKind, VersionSpec, parse_gleam_deps_list,
    parse_gleam_deps_tree, parse_mix_deps_tree, parse_rebar3_tree,
};

// ---------------------------------------------------------------------------
// Mix parser: happy path
// ---------------------------------------------------------------------------

#[test]
fn mix_parse_simple_tree() {
    let input = "my_app\n|-- jason ~> 1.4 (Hex package)\n`-- plug ~> 1.16 (Hex package)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    assert_eq!(tree.roots[0].name, "my_app");
    assert_eq!(tree.roots[0].children.len(), 2);

    let jason = &tree.roots[0].children[0];
    assert_eq!(jason.name, "jason");
    assert_eq!(jason.version, VersionSpec::Requirement("~> 1.4".into()));
    assert!(matches!(jason.source, SourceTag::Hex));

    let plug = &tree.roots[0].children[1];
    assert_eq!(plug.name, "plug");
    assert_eq!(plug.version, VersionSpec::Requirement("~> 1.16".into()));
    assert!(matches!(plug.source, SourceTag::Hex));
}

#[test]
fn mix_parse_with_transitives() {
    let input = concat!(
        "my_app\n",
        "`-- plug ~> 1.16 (Hex package)\n",
        "    |-- mime ~> 1.0 or ~> 2.0 (Hex package)\n",
        "    `-- telemetry ~> 0.4.3 or ~> 1.0 (Hex package)\n",
    );
    let tree = parse_mix_deps_tree(input).expect("should parse");
    assert_eq!(tree.roots[0].children.len(), 1);
    let plug = &tree.roots[0].children[0];
    assert_eq!(plug.name, "plug");
    assert_eq!(plug.children.len(), 2);
    assert_eq!(plug.children[0].name, "mime");
    assert_eq!(plug.children[1].name, "telemetry");
}

#[test]
fn mix_parse_latin1_escaped_input_with_ascii_dashes_errors() {
    // \x{251C} decodes to ├, but mix plain format uses `|-- ` (ASCII pipe +
    // two dashes + space), not UTF-8 box chars with ASCII dashes. The decoder
    // produces `├--` which is not a recognized branch prefix; parsing should
    // fail rather than silently fabricate a node.
    let input = "my_app\n\
\\x{251C}-- jason ~> 1.4 (Hex package)\n\
\\x{2514}-- plug ~> 1.16 (Hex package)\n";
    parse_mix_deps_tree(input).expect_err("non-mix branch prefix should not parse");
}

// ---------------------------------------------------------------------------
// Mix parser: error paths
// ---------------------------------------------------------------------------

#[test]
fn mix_parse_empty_input_errors() {
    let err = parse_mix_deps_tree("").expect_err("empty input should error");
    assert!(format!("{err}").contains("mix"));
}

#[test]
fn mix_root_has_no_version_or_source_tag() {
    // Mix's root line emits no version and no source tag; we synthesise
    // VersionSpec::None and SourceTag::ProjectApp.
    let input = "my_app\n|-- jason ~> 1.4 (Hex package)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    assert_eq!(tree.roots[0].name, "my_app");
    assert_eq!(tree.roots[0].version, VersionSpec::None);
    assert!(matches!(tree.roots[0].source, SourceTag::ProjectApp));
}

#[test]
fn mix_git_dep_with_rev_classified_as_git() {
    // Mix.SCM.Git.format/1 emits `<uri> - <rev>` when a rev/branch/tag is
    // pinned. See Elixir `lib/mix/lib/mix/scm/git.ex:15-21`.
    let input = "my_app\n|-- gleam (https://github.com/foo/bar.git - main)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    assert_eq!(dep.name, "gleam");
    match &dep.source {
        SourceTag::Git { url, ref_ } => {
            assert_eq!(url.as_deref(), Some("https://github.com/foo/bar.git"));
            assert_eq!(ref_.as_deref(), Some("main"));
        }
        other => panic!("expected Git, got {other:?}"),
    }
}

#[test]
fn mix_git_dep_without_rev_classified_as_git() {
    // Mix.SCM.Git.format/1 emits the bare redacted URI when no rev is pinned.
    let input = "my_app\n|-- gleam (https://github.com/foo/bar.git)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    match &dep.source {
        SourceTag::Git { url, ref_ } => {
            assert_eq!(url.as_deref(), Some("https://github.com/foo/bar.git"));
            assert!(ref_.is_none(), "expected no ref, got {ref_:?}");
        }
        other => panic!("expected Git, got {other:?}"),
    }
}

#[test]
fn mix_git_dep_with_userinfo_redacted_preserved() {
    // Mix already redacts user:password via redact_uri/1; we keep it verbatim.
    let input = "my_app\n|-- gleam (https://****:****@gitlab.com/foo/bar.git - v1)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    match &dep.source {
        SourceTag::Git { url, ref_ } => {
            assert_eq!(
                url.as_deref(),
                Some("https://****:****@gitlab.com/foo/bar.git")
            );
            assert_eq!(ref_.as_deref(), Some("v1"));
        }
        other => panic!("expected Git, got {other:?}"),
    }
}

#[test]
fn mix_relative_path_dep_still_classified_as_path() {
    // Mix.SCM.Path.format/1 emits opts[:path] verbatim. Relative paths
    // (no URI scheme, contains `/` or `.`) classify as Path.
    let input = "my_app\n|-- local (./deps/local)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    assert_eq!(dep.name, "local");
    match &dep.source {
        SourceTag::Path(p) => assert_eq!(p.to_str(), Some("./deps/local")),
        other => panic!("expected Path, got {other:?}"),
    }
}

#[test]
fn mix_uri_scheme_outside_scm_set_stays_unknown() {
    // `Mix.SCM.Git.format/1` prints its `:git` URL and
    // `Mix.SCM.Path.format/1` prints its `:path` verbatim, so a URI-shaped
    // tag outside the recognized SCM schemes could come from either
    // producer; the tree label alone must not assert Git or Path.
    // The label is the original local-file capture, constructed from its
    // scheme and path so this source carries no file-scheme URI literal:
    // restoring recognition of that specific scheme must flip this test.
    let scheme = "file";
    let path = "/tmp/local_dep";
    let label = format!("{scheme}://{path}");
    let input = format!("my_app\n|-- local ({label})\n");
    let tree = parse_mix_deps_tree(&input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    match &dep.source {
        SourceTag::Unknown(tag) => assert_eq!(tag, &label),
        other => panic!("expected Unknown, got {other:?}"),
    }

    // A different unrecognized scheme stays Unknown the same way.
    let input = "my_app\n|-- local (mirror://host/local_dep)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    match &dep.source {
        SourceTag::Unknown(tag) => assert_eq!(tag, "mirror://host/local_dep"),
        other => panic!("expected Unknown, got {other:?}"),
    }
}

#[test]
fn rebar3_hg_repo_classified_as_hg_not_git() {
    let input = "└─ my_app─0.1.0 (project app)\n   └─ hg_dep─1.0.0 (hg repo)\n";
    let tree = parse_rebar3_tree(input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    assert!(
        matches!(dep.source, SourceTag::Hg { .. }),
        "expected Hg, got {:?}",
        dep.source
    );
}

#[test]
fn rebar3_git_subdir_repo_classified_as_git() {
    // `rebar_prv_deps_tree:type/2` prints `io_lib:format("~ts repo", [Kind])`
    // for every non-package source; a `git_subdir` dependency is a Git source.
    let input = "└─ my_app─0.1.0 (project app)\n   └─ sub_dep─1.0.0 (git_subdir repo)\n";
    let tree = parse_rebar3_tree(input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    assert_eq!(
        dep.source,
        SourceTag::Git {
            url: None,
            ref_: None
        }
    );
}

#[test]
fn rebar3_verbose_git_url_populates_source_url() {
    // `rebar3 tree --verbose` replaces the `git repo` marker with the bare
    // source URL (`rebar_prv_deps_tree:type/2` prints `element(2, Source)`).
    // The URL populates `SourceTag::Git.url`; the ref is not emitted in verbose
    // output, so `ref_` stays `None`.
    let input = "└─ my_app─0.1.0 (project app)\n   \
        └─ cowboy─2.10.0 (https://github.com/ninenines/cowboy.git)\n";
    let tree = parse_rebar3_tree(input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    match &dep.source {
        SourceTag::Git { url, ref_ } => {
            assert_eq!(
                url.as_deref(),
                Some("https://github.com/ninenines/cowboy.git")
            );
            assert_eq!(*ref_, None);
        }
        other => panic!("expected Git with url, got {other:?}"),
    }
}

#[test]
fn rebar3_verbose_scp_style_git_url_populates_source_url() {
    // SCP-style git URLs (`git@host:path`) are recognised too.
    let input = "└─ my_app─0.1.0 (project app)\n   \
        └─ dep─1.0.0 (git@github.com:foo/bar.git)\n";
    let tree = parse_rebar3_tree(input).expect("should parse");
    let dep = &tree.roots[0].children[0];
    match &dep.source {
        SourceTag::Git { url, ref_ } => {
            assert_eq!(url.as_deref(), Some("git@github.com:foo/bar.git"));
            assert_eq!(*ref_, None);
        }
        other => panic!("expected Git with url, got {other:?}"),
    }
}

#[test]
fn mix_parse_no_source_tag_errors() {
    // A line without a source tag in parentheses.
    let input = "my_app\n|-- broken_line_no_tag\n";
    let result = parse_mix_deps_tree(input);
    // Root parses fine but child line should error.
    assert!(result.is_err(), "expected parse error, got: {result:?}");
}

// ---------------------------------------------------------------------------
// rebar3 parser: happy path
// ---------------------------------------------------------------------------

#[test]
fn rebar3_parse_simple_tree() {
    // Using already-decoded UTF-8 box-drawing chars.
    let input = "└─ probe_demo─0.1.0 (project app)\n   └─ cowboy─2.12.0 (hex package)\n";
    let tree = parse_rebar3_tree(input).expect("should parse");
    assert_eq!(tree.roots[0].name, "probe_demo");
    assert_eq!(tree.roots[0].version, VersionSpec::Pinned("0.1.0".into()));
    assert!(matches!(tree.roots[0].source, SourceTag::ProjectApp));
    assert_eq!(tree.roots[0].children.len(), 1);

    let cowboy = &tree.roots[0].children[0];
    assert_eq!(cowboy.name, "cowboy");
    assert_eq!(cowboy.version, VersionSpec::Pinned("2.12.0".into()));
    assert!(matches!(cowboy.source, SourceTag::Hex));
}

#[test]
fn rebar3_parse_with_transitives() {
    let input = concat!(
        "└─ probe_demo─0.1.0 (project app)\n",
        "   └─ cowboy─2.12.0 (hex package)\n",
        "      ├─ cowlib─2.13.0 (hex package)\n",
        "      └─ ranch─1.8.0 (hex package)\n",
    );
    let tree = parse_rebar3_tree(input).expect("should parse");
    assert_eq!(tree.roots[0].name, "probe_demo");
    let cowboy = &tree.roots[0].children[0];
    assert_eq!(cowboy.name, "cowboy");
    assert_eq!(cowboy.children.len(), 2);
    assert_eq!(cowboy.children[0].name, "cowlib");
    assert_eq!(cowboy.children[1].name, "ranch");
}

#[test]
fn rebar3_parse_latin1_escaped_input() {
    // The canonical runtime form: \x{NNNN} sequences.
    let input = concat!(
        "\\x{2514}\\x{2500} probe_demo\\x{2500}0.1.0 (project app)\n",
        "   \\x{2514}\\x{2500} cowboy\\x{2500}2.12.0 (hex package)\n",
    );
    let tree = parse_rebar3_tree(input).expect("should parse latin1-escaped input");
    assert_eq!(tree.roots[0].name, "probe_demo");
    assert_eq!(tree.roots[0].children.len(), 1);
    assert_eq!(tree.roots[0].children[0].name, "cowboy");
}

#[test]
fn rebar3_parse_with_progress_lines_stripped() {
    let input = concat!(
        "===> Verifying dependencies...\n",
        "└─ probe_demo─0.1.0 (project app)\n",
    );
    let tree = parse_rebar3_tree(input).expect("should parse");
    assert_eq!(tree.roots[0].name, "probe_demo");
}

// ---------------------------------------------------------------------------
// rebar3 parser: error paths
// ---------------------------------------------------------------------------

#[test]
fn rebar3_parse_empty_after_stripping_errors() {
    let input = "===> Verifying dependencies...\n";
    let err = parse_rebar3_tree(input).expect_err("empty after stripping should error");
    assert!(format!("{err}").contains("rebar3"));
}

#[test]
fn rebar3_parse_malformed_line_errors() {
    // No source tag in parens.
    let input = "└─ probe_demo─0.1.0 project app\n";
    let err = parse_rebar3_tree(input).expect_err("should error on missing parens");
    assert!(format!("{err}").contains("rebar3"));
}

#[test]
fn rebar3_malformed_branch_prefix_errors_without_stripping_content() {
    let input = "└3probe_demo─0.1.0 (project app)\n";
    let err = parse_rebar3_tree(input).expect_err("malformed branch prefix should error");
    assert!(
        err.to_string().contains("branch prefix"),
        "expected branch-prefix error, got {err}"
    );
}

// ---------------------------------------------------------------------------
// Gleam deps tree parser: happy path
// ---------------------------------------------------------------------------

#[test]
fn gleam_tree_parse_simple() {
    let input = "probe_demo v1.0.0\n├── gleam_stdlib v0.71.0\n└── gleeunit v1.9.0\n";
    let tree = parse_gleam_deps_tree(input).expect("should parse");
    assert_eq!(tree.roots[0].name, "probe_demo");
    assert_eq!(tree.roots[0].version, VersionSpec::Pinned("1.0.0".into()));
    assert_eq!(tree.roots[0].children.len(), 2);

    let stdlib = &tree.roots[0].children[0];
    assert_eq!(stdlib.name, "gleam_stdlib");
    assert_eq!(stdlib.version, VersionSpec::Pinned("0.71.0".into()));
    // `gleam deps tree` prints no source; a Gleam dep may be Hex, git, or path.
    assert!(matches!(stdlib.source, SourceTag::Unreported));
}

#[test]
fn gleam_tree_parse_with_transitives() {
    let input = concat!(
        "probe_demo v1.0.0\n",
        "└── wisp v1.8.0\n",
        "    └── gleam_stdlib v0.71.0\n",
    );
    let tree = parse_gleam_deps_tree(input).expect("should parse");
    let wisp = &tree.roots[0].children[0];
    assert_eq!(wisp.name, "wisp");
    assert_eq!(wisp.children.len(), 1);
    assert_eq!(wisp.children[0].name, "gleam_stdlib");
}

// ---------------------------------------------------------------------------
// Gleam deps tree parser: error paths
// ---------------------------------------------------------------------------

#[test]
fn gleam_tree_parse_empty_errors() {
    let err = parse_gleam_deps_tree("").expect_err("empty input should error");
    assert!(format!("{err}").contains("gleam"));
}

#[test]
fn gleam_tree_parse_bad_dep_line_errors() {
    // Dep line without `v` version marker.
    let input = "probe_demo v1.0.0\n├── gleam_stdlib BADVERSION\n";
    let err = parse_gleam_deps_tree(input).expect_err("should error on bad dep line");
    assert!(format!("{err}").contains("gleam"));
}

// ---------------------------------------------------------------------------
// Gleam deps list parser: happy path
// ---------------------------------------------------------------------------

#[test]
fn gleam_list_parse_basic() {
    let input = "Package        Version\n-------        -------\ngleam_stdlib   0.71.0\ngleeunit       1.9.0\n";
    let deps = parse_gleam_deps_list(input).expect("should parse");
    assert_eq!(deps.len(), 2);
    assert_eq!(deps[0].name, "gleam_stdlib");
    assert_eq!(deps[0].version, "0.71.0");
    assert_eq!(deps[1].name, "gleeunit");
    assert_eq!(deps[1].version, "1.9.0");
}

#[test]
fn gleam_list_parse_empty_table() {
    let input = "Package        Version\n-------        -------\n";
    let deps = parse_gleam_deps_list(input).expect("should parse");
    assert!(deps.is_empty());
}

// ---------------------------------------------------------------------------
// Gleam deps list parser: error paths
// ---------------------------------------------------------------------------

#[test]
fn gleam_list_parse_malformed_line_errors() {
    // A data line without double-space separator.
    let input = "Package        Version\n-------        -------\nbadline\n";
    let err = parse_gleam_deps_list(input).expect_err("should error on single-column line");
    assert!(format!("{err}").contains("gleam"));
}

// ---------------------------------------------------------------------------
// latin1_escape decoder (internal, tested via public parsers above and
// directly here for edge cases).
// ---------------------------------------------------------------------------

// The bulk of latin1_escape unit tests live in the module itself (private
// tests). The public-surface tests above exercise the decoder end-to-end.

// ---------------------------------------------------------------------------
// ANSI stripper (internal, tested via rebar3 wrapper above and directly).
// ---------------------------------------------------------------------------

// ANSI tests live in rebar3.rs module-level tests. Covered there.

// ---------------------------------------------------------------------------
// ParseError: error trait
// ---------------------------------------------------------------------------

#[test]
fn parse_error_display() {
    let e = ParseError {
        tool: ToolKind::Mix,
        line: 5,
        detail: "something wrong".into(),
    };
    let msg = format!("{e}");
    assert!(msg.contains("mix"));
    assert!(msg.contains("5"));
    assert!(msg.contains("something wrong"));
}

// ---------------------------------------------------------------------------
// ProbeError: Display smoke tests
// ---------------------------------------------------------------------------

#[test]
fn probe_error_spawn_display() {
    let e = ProbeError::Spawn {
        tool: ToolKind::Rebar3,
        source: std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
    };
    let msg = format!("{e}");
    assert!(msg.contains("rebar3"), "expected tool name in: {msg}");
}

#[test]
fn probe_error_non_zero_exit_display_with_code() {
    let e = ProbeError::NonZeroExit {
        tool: ToolKind::Mix,
        code: Some(1),
        stdout: "partial tree".into(),
        stderr: "compilation failed".into(),
    };
    let msg = format!("{e}");
    assert!(msg.contains("mix"), "expected tool name in: {msg}");
    assert!(msg.contains("1"), "expected exit code in: {msg}");
}

#[test]
fn probe_error_non_zero_exit_display_with_signal() {
    // code=None means terminated by signal.
    let e = ProbeError::NonZeroExit {
        tool: ToolKind::Gleam,
        code: None,
        stdout: String::new(),
        stderr: String::new(),
    };
    let msg = format!("{e}");
    assert!(msg.contains("gleam"), "expected tool name in: {msg}");
    assert!(msg.contains("signal"), "expected signal in: {msg}");
}

#[test]
fn probe_error_not_a_rebar3_project_display() {
    let e = ProbeError::NotARebar3Project {
        root: std::path::PathBuf::from("/some/path"),
    };
    let msg = format!("{e}");
    assert!(
        msg.contains("rebar3") || msg.contains("/some/path"),
        "expected path in: {msg}"
    );
}

#[test]
fn probe_error_parse_display() {
    let e = ProbeError::Parse {
        tool: ToolKind::Rebar3,
        line: 3,
        detail: "bad line".into(),
    };
    let msg = format!("{e}");
    assert!(msg.contains("rebar3"), "expected tool name in: {msg}");
    assert!(msg.contains("3"), "expected line number in: {msg}");
    assert!(msg.contains("bad line"), "expected detail in: {msg}");
}

// ---------------------------------------------------------------------------
// rebar3: │ continuation depth and parse
// ---------------------------------------------------------------------------

#[test]
fn rebar3_parse_with_continuation_glyph() {
    // A tree with two siblings at depth 1 (cowboy, ranch) so that cowboy
    // has a vertical-bar continuation glyph alongside its child (cowlib).
    // After latin1 decoding the continuation is │  (U+2502 + 2 spaces).
    // Layout:
    //   └─ probe_demo─0.1.0 (project app)   [depth 0]
    //      ├─ cowboy─2.12.0 (hex package)    [depth 1, has siblings]
    //   │  └─ cowlib─2.13.0 (hex package)   [depth 2, under cowboy; │ marks cowboy still has sibling]
    //      └─ ranch─1.8.0 (hex package)     [depth 1]
    let input = concat!(
        "└─ probe_demo─0.1.0 (project app)\n",
        "   ├─ cowboy─2.12.0 (hex package)\n",
        "   │  └─ cowlib─2.13.0 (hex package)\n",
        "   └─ ranch─1.8.0 (hex package)\n",
    );
    let tree = parse_rebar3_tree(input).expect("should parse tree with │ continuation");
    assert_eq!(tree.roots[0].name, "probe_demo");
    assert_eq!(tree.roots[0].children.len(), 2);

    let cowboy = &tree.roots[0].children[0];
    assert_eq!(cowboy.name, "cowboy");
    assert_eq!(cowboy.children.len(), 1);
    assert_eq!(cowboy.children[0].name, "cowlib");

    let ranch = &tree.roots[0].children[1];
    assert_eq!(ranch.name, "ranch");
    assert!(ranch.children.is_empty());
}

#[test]
fn rebar3_parse_with_continuation_glyph_latin1_escaped() {
    // Same tree, but with latin1 \x{NNNN} escapes as rebar3 emits.
    let input = concat!(
        "\\x{2514}\\x{2500} probe_demo\\x{2500}0.1.0 (project app)\n",
        "   \\x{251C}\\x{2500} cowboy\\x{2500}2.12.0 (hex package)\n",
        "   \\x{2502}  \\x{2514}\\x{2500} cowlib\\x{2500}2.13.0 (hex package)\n",
        "   \\x{2514}\\x{2500} ranch\\x{2500}1.8.0 (hex package)\n",
    );
    let tree = parse_rebar3_tree(input).expect("should parse latin1-escaped tree with │");
    assert_eq!(tree.roots[0].children.len(), 2);
    assert_eq!(tree.roots[0].children[0].name, "cowboy");
    assert_eq!(tree.roots[0].children[0].children.len(), 1);
    assert_eq!(tree.roots[0].children[0].children[0].name, "cowlib");
    assert_eq!(tree.roots[0].children[1].name, "ranch");
}

// ---------------------------------------------------------------------------
// Mix: ANSI-decorated override flag
// ---------------------------------------------------------------------------

#[test]
fn mix_parse_ansi_override_dep_sets_flag() {
    // Mix's interactive output wraps *override* in ANSI bright sequences via
    // IO.ANSI.format([:bright, " *override*"]): ESC[1m *override*ESC[0m.
    // parse_mix_deps_tree must strip ANSI before checking the suffix so that
    // is_override is detected regardless of whether the caller pre-stripped.
    let ansi_override = "\x1b[1m *override*\x1b[0m";
    let input = format!("my_app\n|-- jason ~> 1.4 (Hex package){ansi_override}\n");
    let tree = parse_mix_deps_tree(&input).expect("should parse ANSI-decorated override dep");
    let jason = &tree.roots[0].children[0];
    assert_eq!(jason.name, "jason");
    assert!(
        jason.is_override,
        "is_override should be true for ANSI-decorated *override* dep"
    );
}

// ---------------------------------------------------------------------------
// rebar3: no-─ separator errors
// ---------------------------------------------------------------------------

#[test]
fn rebar3_parse_no_dash_separator_errors() {
    // Line has a source tag but no ─ (U+2500) between name and version.
    let input = "└─ probe_demo 0.1.0 (project app)\n";
    parse_rebar3_tree(input).expect_err("missing ─ separator should error");
}

// ---------------------------------------------------------------------------
// Mix: override flag
// ---------------------------------------------------------------------------

#[test]
fn mix_parse_override_dep_sets_flag() {
    let input = "my_app\n|-- jason ~> 1.4 (Hex package) *override*\n";
    let tree = parse_mix_deps_tree(input).expect("should parse override dep");
    let jason = &tree.roots[0].children[0];
    assert_eq!(jason.name, "jason");
    assert!(
        jason.is_override,
        "is_override should be true for *override* dep"
    );
}

#[test]
fn mix_parse_non_override_dep_flag_is_false() {
    let input = "my_app\n|-- jason ~> 1.4 (Hex package)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    assert!(
        !tree.roots[0].children[0].is_override,
        "non-override dep should have is_override=false"
    );
}

#[test]
fn mix_root_is_override_false() {
    let input = "my_app\n|-- jason ~> 1.4 (Hex package)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    assert!(
        !tree.roots[0].is_override,
        "root node is_override should be false"
    );
}

// ---------------------------------------------------------------------------
// Gleam: malformed root line errors
// ---------------------------------------------------------------------------

#[test]
fn gleam_root_line_no_version_errors() {
    // A root line with no ` v` separator should be a parse error, not Ok with
    // empty version.
    let input = "probe_demo\n├── gleam_stdlib v0.71.0\n";
    parse_gleam_deps_tree(input).expect_err("root line without version should error");
}

// ---------------------------------------------------------------------------
// Gleam: empty version after ` v` errors
// ---------------------------------------------------------------------------

#[test]
fn gleam_dep_empty_version_errors() {
    // `foo v` -- the ` v` marker is present but version string is empty.
    let input = "probe_demo v1.0.0\n├── gleam_stdlib v\n";
    parse_gleam_deps_tree(input).expect_err("empty version after v should error");
}

// ---------------------------------------------------------------------------
// Depth-gap errors: mix, rebar3, gleam
// ---------------------------------------------------------------------------

#[test]
fn mix_depth_gap_errors() {
    // Line 3 is at depth 3 but no parent at depth 2 was introduced.
    // Mix uses 4-char continuation units; 8 spaces = depth 3.
    let input = concat!(
        "my_app\n",
        "|-- plug ~> 1.16 (Hex package)\n",
        // depth 3: 2 continuation units (8 spaces) + |-- branch prefix
        "        |-- buried ~> 1.0 (Hex package)\n",
    );
    parse_mix_deps_tree(input).expect_err("depth gap should error");
}

#[test]
fn rebar3_depth_gap_errors() {
    // Depth 0 root, then a line at depth 2 with no depth-1 parent.
    let input = concat!(
        "└─ probe_demo─0.1.0 (project app)\n",
        "      └─ buried─1.0.0 (hex package)\n", // 6 leading spaces = depth 2
    );
    parse_rebar3_tree(input).expect_err("depth gap should error");
}

#[test]
fn gleam_depth_gap_errors() {
    // Root at depth 0, then a line at depth 3 with no depth-1 or depth-2 parent.
    let input = "probe_demo v1.0.0\n\
│   │   └── gleam_stdlib v0.71.0\n";
    parse_gleam_deps_tree(input).expect_err("depth gap should error");
}

// ---------------------------------------------------------------------------
// Depth-cap errors: mix, rebar3, gleam
// ---------------------------------------------------------------------------

#[test]
fn mix_depth_cap_errors() {
    // Build a chain 130 levels deep.  Mix uses 4-char continuation units;
    // each level N (1-based) starts with (N-1) units before the branch prefix.
    // The parser starts recursing with parent_depth=0; at level 128 the cap
    // fires and returns a ParseError before attempting the 129th level.
    let mut input = String::from("my_app\n");
    for n in 1usize..=130 {
        let indent = "    ".repeat(n - 1);
        input.push_str(&format!("{indent}|-- dep{n} ~> 1.0 (Hex package)\n"));
    }
    let err = parse_mix_deps_tree(&input).expect_err("depth cap should error");
    assert!(
        err.to_string().contains("depth"),
        "error should mention depth: {err}"
    );
}

#[test]
fn rebar3_depth_cap_errors() {
    // Build a chain 130 levels deep.  rebar3 uses 3-char indent units;
    // depth N = N * 3 spaces before the branch prefix.
    let mut input = String::from("\u{2514}\u{2500} probe_demo\u{2500}0.1.0 (project app)\n");
    for n in 1usize..=130 {
        let indent = "   ".repeat(n);
        input.push_str(&format!(
            "{indent}\u{2514}\u{2500} dep{n}\u{2500}1.0.0 (hex package)\n"
        ));
    }
    let err = parse_rebar3_tree(&input).expect_err("depth cap should error");
    assert!(
        err.to_string().contains("depth"),
        "error should mention depth: {err}"
    );
}

#[test]
fn gleam_depth_cap_errors() {
    // Build a chain 130 levels deep.  Gleam uses 6-byte continuation units
    // (U+2502 + 3 spaces) per nesting level; depth N (1-based) has (N-1)
    // continuation units before the branch prefix.
    let mut input = String::from("probe_demo v1.0.0\n");
    for n in 1usize..=130 {
        let cont = "\u{2502}   ".repeat(n - 1);
        input.push_str(&format!("{cont}\u{251C}\u{2500}\u{2500} dep{n} v1.0.0\n"));
    }
    let err = parse_gleam_deps_tree(&input).expect_err("depth cap should error");
    assert!(
        err.to_string().contains("depth"),
        "error should mention depth: {err}"
    );
}

// ---------------------------------------------------------------------------
// Parse errors report the line number the tool printed
// ---------------------------------------------------------------------------

#[test]
fn mix_error_line_counts_skipped_lines() {
    let input =
        "Resolving Hex dependencies...\n\nmy_app\n|-- jason ~> 1.4 (Hex package)\n|-- broken\n";
    let err = parse_mix_deps_tree(input).expect_err("row without a source tag");
    assert_eq!(err.line, 5);
    // A decoded `\x{000A}` escape on a progress row adds no physical line.
    let escaped = "Resolving Hex\\x{000A}dependencies...\nmy_app\n|-- jason ~> 1.4 (Hex package)\n|-- broken\n";
    let err = parse_mix_deps_tree(escaped).expect_err("row without a source tag");
    assert_eq!(err.line, 4);
}

#[test]
fn rebar3_error_line_counts_skipped_lines() {
    let input = "===> Verifying dependencies...\n\u{2514}\u{2500} app\u{2500}0.1.0 (project app)\n\n   \u{2514}\u{2500} broken\n";
    let err = parse_rebar3_tree(input).expect_err("malformed row");
    assert_eq!(err.line, 4);
    // A decoded `\x{000A}` escape on a progress row adds no physical line.
    let escaped = "===> fetching\\x{000A}more\n\u{2514}\u{2500} app\u{2500}0.1.0 (project app)\n   \u{2514}\u{2500} broken\n";
    let err = parse_rebar3_tree(escaped).expect_err("malformed row");
    assert_eq!(err.line, 3);
}

#[test]
fn gleam_error_line_counts_skipped_lines() {
    let input = "probe_demo v1.0.0\n\n\u{251C}\u{2500}\u{2500} broken\n";
    let err = parse_gleam_deps_tree(input).expect_err("row without a version");
    assert_eq!(err.line, 3);
}

#[test]
fn gleam_rows_need_a_name_and_a_version() {
    parse_gleam_deps_tree("probe_demo v\n").expect_err("root without a version");
    parse_gleam_deps_tree("probe_demo v1.0.0\n\u{251C}\u{2500}\u{2500}  v1.0.0\n")
        .expect_err("dependency without a name");
}

// ---------------------------------------------------------------------------
// Several project apps: one root per app
// ---------------------------------------------------------------------------

#[test]
fn rebar3_multi_app_project_has_one_root_per_app() {
    // `rebar3 tree` output for a project with `apps/bar` and `apps/foo`; the
    // project's own dependencies follow the last app row.
    let input = concat!(
        "===> Verifying dependencies...\n",
        "\u{251C}\u{2500} bar\u{2500}0.1.0 (project app)\n",
        "\u{2514}\u{2500} foo\u{2500}0.1.0 (project app)\n",
        "   \u{2514}\u{2500} cowboy\u{2500}2.12.0 (hex package)\n",
    );
    let tree = parse_rebar3_tree(input).expect("should parse");
    let names: Vec<&str> = tree.roots.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["bar", "foo"]);
    assert!(tree.roots.iter().all(|r| r.source == SourceTag::ProjectApp));
    assert!(tree.roots[0].children.is_empty());
    assert_eq!(tree.roots[1].children[0].name, "cowboy");
}

#[test]
fn rebar3_dependency_only_project_roots_are_its_dependencies() {
    // `rebar3 tree` for a project with no app of its own and a single
    // `_checkouts` dependency.
    let input = concat!(
        "\x1b[0;32m===> Verifying dependencies...\n",
        "\x1b[0m\x1b[0;32m===> App demo_dep is a checkout dependency and cannot be locked.\n",
        "\x1b[0m   \u{2514}\u{2500} demo_dep\u{2500}0.1.0 (checkout app)\n",
    );
    let tree = parse_rebar3_tree(input).expect("should parse");
    assert_eq!(tree.roots.len(), 1);
    assert_eq!(tree.roots[0].name, "demo_dep");
    assert_eq!(tree.roots[0].source, SourceTag::CheckoutApp);
}

#[test]
fn rebar3_dependency_row_before_the_project_app_errors() {
    let input = concat!(
        "   \u{2514}\u{2500} cowboy\u{2500}2.12.0 (hex package)\n",
        "\u{2514}\u{2500} app\u{2500}0.1.0 (project app)\n",
    );
    let err = parse_rebar3_tree(input).expect_err("dependency row above the app row");
    assert_eq!(err.line, 1);
}

#[test]
fn mix_umbrella_has_one_root_per_child_app() {
    // `mix deps.tree --format=plain` in an umbrella prints a `==> app`
    // header before each child's tree.
    let input = "==> bar\nbar\n==> foo\nfoo\n`-- jason ~> 1.4 (Hex package)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    let names: Vec<&str> = tree.roots.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["bar", "foo"]);
    assert!(tree.roots[0].children.is_empty());
    assert_eq!(tree.roots[1].children[0].name, "jason");
}

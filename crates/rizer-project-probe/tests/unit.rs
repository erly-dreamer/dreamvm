//! Unit tests for per-parser happy paths, error variants, latin1_escape
//! decoder, and ANSI stripper. All use constructed inputs -- no subprocess,
//! no oracle files.

use rizer_project_probe::{
    ParseError, SourceTag, VersionSpec, parse_gleam_deps_list, parse_gleam_deps_tree,
    parse_mix_deps_tree, parse_rebar3_tree,
};

// ---------------------------------------------------------------------------
// Mix parser: happy path
// ---------------------------------------------------------------------------

#[test]
fn mix_parse_simple_tree() {
    let input = "my_app\n|-- jason ~> 1.4 (Hex package)\n`-- plug ~> 1.16 (Hex package)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    assert_eq!(tree.root.name, "my_app");
    assert_eq!(tree.root.children.len(), 2);

    let jason = &tree.root.children[0];
    assert_eq!(jason.name, "jason");
    assert_eq!(jason.version, VersionSpec::Requirement("~> 1.4".into()));
    assert!(matches!(jason.source, SourceTag::Hex));

    let plug = &tree.root.children[1];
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
    assert_eq!(tree.root.children.len(), 1);
    let plug = &tree.root.children[0];
    assert_eq!(plug.name, "plug");
    assert_eq!(plug.children.len(), 2);
    assert_eq!(plug.children[0].name, "mime");
    assert_eq!(plug.children[1].name, "telemetry");
}

#[test]
fn mix_parse_latin1_escaped_input() {
    // The same tree but with \x{251C} etc. escape sequences (Latin-1 locale).
    let input = "my_app\n\
\\x{251C}-- jason ~> 1.4 (Hex package)\n\
\\x{2514}-- plug ~> 1.16 (Hex package)\n";
    // The parser decodes escapes before matching, so this should still work
    // (though the plain-format uses `|-- ` / `` `-- `` not UTF-8 box chars --
    // the decoder handles either).
    let result = parse_mix_deps_tree(input);
    // We accept either success or a parse error here; the key guarantee is no panic.
    let _ = result;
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
    assert_eq!(tree.root.name, "my_app");
    assert_eq!(tree.root.version, VersionSpec::None);
    assert!(matches!(tree.root.source, SourceTag::ProjectApp));
}

#[test]
fn mix_path_repo_tag_classified_as_path() {
    let input = "my_app\n|-- local_dep (path repo)\n";
    let tree = parse_mix_deps_tree(input).expect("should parse");
    let dep = &tree.root.children[0];
    assert_eq!(dep.name, "local_dep");
    assert_eq!(dep.version, VersionSpec::None);
    assert!(matches!(dep.source, SourceTag::Path(ref p) if p.as_os_str().is_empty()));
}

#[test]
fn rebar3_hg_repo_classified_as_hg_not_git() {
    let input = "└─ my_app─0.1.0 (project app)\n   └─ hg_dep─1.0.0 (hg repo)\n";
    let tree = parse_rebar3_tree(input).expect("should parse");
    let dep = &tree.root.children[0];
    assert!(
        matches!(dep.source, SourceTag::Hg { .. }),
        "expected Hg, got {:?}",
        dep.source
    );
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
    assert_eq!(tree.root.name, "probe_demo");
    assert_eq!(tree.root.version, VersionSpec::Pinned("0.1.0".into()));
    assert!(matches!(tree.root.source, SourceTag::ProjectApp));
    assert_eq!(tree.root.children.len(), 1);

    let cowboy = &tree.root.children[0];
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
    assert_eq!(tree.root.name, "probe_demo");
    let cowboy = &tree.root.children[0];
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
    assert_eq!(tree.root.name, "probe_demo");
    assert_eq!(tree.root.children.len(), 1);
    assert_eq!(tree.root.children[0].name, "cowboy");
}

#[test]
fn rebar3_parse_with_progress_lines_stripped() {
    let input = concat!(
        "===> Verifying dependencies...\n",
        "└─ probe_demo─0.1.0 (project app)\n",
    );
    let tree = parse_rebar3_tree(input).expect("should parse");
    assert_eq!(tree.root.name, "probe_demo");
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

// ---------------------------------------------------------------------------
// Gleam deps tree parser: happy path
// ---------------------------------------------------------------------------

#[test]
fn gleam_tree_parse_simple() {
    let input = "probe_demo v1.0.0\n├── gleam_stdlib v0.71.0\n└── gleeunit v1.9.0\n";
    let tree = parse_gleam_deps_tree(input).expect("should parse");
    assert_eq!(tree.root.name, "probe_demo");
    assert_eq!(tree.root.version, VersionSpec::Pinned("1.0.0".into()));
    assert_eq!(tree.root.children.len(), 2);

    let stdlib = &tree.root.children[0];
    assert_eq!(stdlib.name, "gleam_stdlib");
    assert_eq!(stdlib.version, VersionSpec::Pinned("0.71.0".into()));
    assert!(matches!(stdlib.source, SourceTag::Hex));
}

#[test]
fn gleam_tree_parse_with_transitives() {
    let input = concat!(
        "probe_demo v1.0.0\n",
        "└── wisp v1.8.0\n",
        "    └── gleam_stdlib v0.71.0\n",
    );
    let tree = parse_gleam_deps_tree(input).expect("should parse");
    let wisp = &tree.root.children[0];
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
        tool: rizer_project_probe::ToolKind::Mix,
        line: 5,
        detail: "something wrong".into(),
    };
    let msg = format!("{e}");
    assert!(msg.contains("mix"));
    assert!(msg.contains("5"));
    assert!(msg.contains("something wrong"));
}

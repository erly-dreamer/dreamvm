//! Per-fixture oracle tests: load oracle file, run pure parser, assert
//! structure matches expected tree.
//!
//! These tests are subprocess-free. They read the committed oracle text files
//! and feed them through the pure parsers.

use std::path::PathBuf;

use erly_release::project_probe::{
    DepNode, SourceTag, VersionSpec, parse_gleam_deps_list, parse_gleam_deps_tree,
    parse_mix_deps_tree, parse_rebar3_tree,
};

/// Count total nodes in the dep tree (including root, counting duplicates as
/// separate nodes since the tree preserves the tool's view of graph as tree).
fn count_tree_nodes(node: &DepNode) -> usize {
    1 + node.children.iter().map(count_tree_nodes).sum::<usize>()
}

fn oracle_path(name: &str) -> PathBuf {
    let manifest = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest)
        .join("tests")
        .join("fixtures")
        .join("project_probe")
        .join("oracle")
        .join(name)
}

/// Read an oracle file, stripping leading comment lines (starting with `#`).
fn read_oracle(name: &str) -> String {
    let path = oracle_path(name);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read oracle {name}: {e}"));
    raw.lines()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// mix_demo.deps_tree.txt
// ---------------------------------------------------------------------------

#[test]
fn parse_mix_demo_oracle() {
    let text = read_oracle("mix_demo.deps_tree.txt");
    let tree = parse_mix_deps_tree(&text).expect("oracle should parse");

    assert_eq!(tree.roots[0].name, "mix_demo");
    // Direct deps: jason and plug (alphabetical in mix output).
    assert_eq!(tree.roots[0].children.len(), 2);

    let jason = tree.roots[0]
        .children
        .iter()
        .find(|n| n.name == "jason")
        .expect("jason not found");
    assert_eq!(jason.version, VersionSpec::Requirement("~> 1.4".into()));
    assert!(matches!(jason.source, SourceTag::Hex));
    assert!(jason.children.is_empty(), "jason has no transitive deps");

    let plug = tree.roots[0]
        .children
        .iter()
        .find(|n| n.name == "plug")
        .expect("plug not found");
    assert_eq!(plug.version, VersionSpec::Requirement("~> 1.16".into()));
    assert!(matches!(plug.source, SourceTag::Hex));
    // plug has 3 transitive deps: mime, plug_crypto, telemetry.
    assert_eq!(plug.children.len(), 3, "plug should have 3 transitive deps");

    let mime = plug
        .children
        .iter()
        .find(|n| n.name == "mime")
        .expect("mime not found");
    assert!(matches!(mime.source, SourceTag::Hex));

    let telemetry = plug
        .children
        .iter()
        .find(|n| n.name == "telemetry")
        .expect("telemetry not found");
    assert!(matches!(telemetry.source, SourceTag::Hex));
}

// ---------------------------------------------------------------------------
// rebar3_demo.tree.txt
// ---------------------------------------------------------------------------

#[test]
fn parse_rebar3_demo_oracle() {
    let text = read_oracle("rebar3_demo.tree.txt");
    let tree = parse_rebar3_tree(&text).expect("oracle should parse");

    assert_eq!(tree.roots[0].name, "probe_demo");
    assert_eq!(tree.roots[0].version, VersionSpec::Pinned("0.1.0".into()));
    assert!(matches!(tree.roots[0].source, SourceTag::ProjectApp));

    // Direct dep: cowboy.
    assert_eq!(tree.roots[0].children.len(), 1);
    let cowboy = &tree.roots[0].children[0];
    assert_eq!(cowboy.name, "cowboy");
    assert_eq!(cowboy.version, VersionSpec::Pinned("2.12.0".into()));
    assert!(matches!(cowboy.source, SourceTag::Hex));

    // cowboy has 2 transitive deps: cowlib and ranch.
    assert_eq!(cowboy.children.len(), 2);
    let cowlib = cowboy
        .children
        .iter()
        .find(|n| n.name == "cowlib")
        .expect("cowlib not found");
    assert_eq!(cowlib.version, VersionSpec::Pinned("2.13.0".into()));

    let ranch = cowboy
        .children
        .iter()
        .find(|n| n.name == "ranch")
        .expect("ranch not found");
    assert_eq!(ranch.version, VersionSpec::Pinned("1.8.0".into()));
}

// ---------------------------------------------------------------------------
// gleam_demo.deps_tree.txt
// ---------------------------------------------------------------------------

#[test]
fn parse_gleam_demo_tree_oracle() {
    let text = read_oracle("gleam_demo.deps_tree.txt");
    let tree = parse_gleam_deps_tree(&text).expect("oracle should parse");

    assert_eq!(tree.roots[0].name, "probe_demo");
    assert_eq!(tree.roots[0].version, VersionSpec::Pinned("1.0.0".into()));

    // Total node count: 1 root + 68 dep lines in the oracle = 69 nodes.
    // Packages that appear as transitive deps of multiple parents are counted
    // once per appearance (the tree preserves the tool's view).
    assert_eq!(
        count_tree_nodes(&tree.roots[0]),
        69,
        "total node count mismatch"
    );

    // Direct deps: gleam_stdlib, gleeunit, wisp -- exactly three.
    assert_eq!(
        tree.roots[0].children.len(),
        3,
        "root should have exactly 3 direct deps"
    );

    let direct_names: Vec<&str> = tree.roots[0]
        .children
        .iter()
        .map(|n| n.name.as_str())
        .collect();
    assert!(
        direct_names.contains(&"gleam_stdlib"),
        "gleam_stdlib missing from direct deps"
    );
    assert!(
        direct_names.contains(&"gleeunit"),
        "gleeunit missing from direct deps"
    );
    assert!(
        direct_names.contains(&"wisp"),
        "wisp missing from direct deps"
    );

    let stdlib = tree.roots[0]
        .children
        .iter()
        .find(|n| n.name == "gleam_stdlib")
        .expect("gleam_stdlib not found");
    assert_eq!(stdlib.version, VersionSpec::Pinned("0.71.0".into()));
    assert!(matches!(stdlib.source, SourceTag::Unreported));

    let gleeunit = tree.roots[0]
        .children
        .iter()
        .find(|n| n.name == "gleeunit")
        .expect("gleeunit not found");
    assert_eq!(gleeunit.version, VersionSpec::Pinned("1.9.0".into()));
    // gleeunit has one direct transitive dep (gleam_stdlib).
    assert_eq!(
        gleeunit.children.len(),
        1,
        "gleeunit should have 1 transitive dep"
    );
    assert_eq!(gleeunit.children[0].name, "gleam_stdlib");

    let wisp = tree.roots[0]
        .children
        .iter()
        .find(|n| n.name == "wisp")
        .expect("wisp not found");
    assert_eq!(wisp.version, VersionSpec::Pinned("1.8.0".into()));
    // wisp has 12 direct transitive deps.
    assert_eq!(
        wisp.children.len(),
        12,
        "wisp should have 12 direct children"
    );

    let directories = wisp
        .children
        .iter()
        .find(|n| n.name == "directories")
        .expect("directories not found under wisp");
    assert_eq!(directories.version, VersionSpec::Pinned("1.2.0".into()));
    // directories has envoy as a transitive dep.
    let envoy = directories
        .children
        .iter()
        .find(|n| n.name == "envoy")
        .expect("envoy not found under directories");
    assert_eq!(envoy.version, VersionSpec::Pinned("1.2.0".into()));
}

// ---------------------------------------------------------------------------
// gleam_demo.deps_list.txt
// ---------------------------------------------------------------------------

#[test]
fn parse_gleam_demo_list_oracle() {
    let text = read_oracle("gleam_demo.deps_list.txt");
    let deps = parse_gleam_deps_list(&text).expect("oracle should parse");

    // Expected packages from oracle.
    let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
    assert!(names.contains(&"gleam_stdlib"), "gleam_stdlib not found");
    assert!(names.contains(&"gleeunit"), "gleeunit not found");
    assert!(names.contains(&"wisp"), "wisp not found");
    assert!(names.contains(&"directories"), "directories not found");
    assert!(names.contains(&"envoy"), "envoy not found");
    assert!(names.contains(&"simplifile"), "simplifile not found");

    let stdlib = deps.iter().find(|d| d.name == "gleam_stdlib").unwrap();
    assert_eq!(stdlib.version, "0.71.0");

    let wisp = deps.iter().find(|d| d.name == "wisp").unwrap();
    assert_eq!(wisp.version, "1.8.0");
}

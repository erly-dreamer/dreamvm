//! mix.lock parser.
//!
//! mix.lock is an Elixir map literal that the Mix build tool writes and reads
//! back with `Code.eval_file/1`. Mix accepts two syntactic forms for map keys:
//! `%{ "name": value, ... }` (keyword-list / `:` form) and
//! `%{ "name" => value, ... }` (fat-arrow / `=>` form). `Code.eval_quoted`
//! treats both identically at runtime. Both forms must be parsed.
//!
//! ## Concrete tree structure (tree-sitter-elixir 0.3.5)
//!
//! ### Keyword-list (`:`) form
//!
//! ```text
//! source
//!   map                          -- the %{ ... } literal
//!     map_content
//!       keywords                 -- keyword-list block
//!         pair                   -- one "name": {tuple} entry
//!           quoted_keyword       -- "name": (includes the colon)
//!             quoted_content     -- name (just the string text)
//!           tuple                -- {:hex, :pkg, "version", ...}
//!             atom               -- :hex
//!             ...
//! ```
//!
//! ### Fat-arrow (`=>`) form
//!
//! ```text
//! source
//!   map
//!     map_content
//!       binary_operator          -- one "name" => {tuple} entry (no keywords wrapper)
//!         string                 -- "name"
//!           quoted_content       -- name
//!         tuple                  -- {:hex, :pkg, "version", ...}
//! ```
//!
//! ## Parsing strategy
//!
//! We drive tree-sitter-elixir via `erly-source::parse` and walk the live
//! `tree_sitter::Tree`. Node kinds are matched by string, which is stable across
//! patch versions of the grammar. The walk is defensive: unrecognised node shapes
//! at any level do not panic; individual entries surface as `Unrecognised` or
//! are skipped (structural noise).

use erly_source::{Language, parse};

use crate::error::LockfileError;
use crate::types::{LockedPackage, Lockfile, PackageSource};

/// Internal representation carrying both the source variant and any
/// format-level checksums embedded in the tuple (mix hex entries).
struct MixEntry {
    source: PackageSource,
    checksum_outer: Option<String>,
    checksum_inner: Option<String>,
}

/// Parse raw `mix.lock` bytes into a typed [`Lockfile`].
///
/// The input must be a valid Elixir map literal as written by `mix deps.get`.
/// `format_version` is always `None` (mix.lock carries no per-file version).
///
/// Returns `Ok(Lockfile { packages: vec![], .. })` for an empty `%{}`.
pub fn parse_mix_lock(bytes: &[u8]) -> Result<Lockfile, LockfileError> {
    let source = std::str::from_utf8(bytes).map_err(|source| LockfileError::MixUtf8 { source })?;

    let parsed = parse(Language::Elixir, source);

    if !parsed.errors.is_empty() {
        return Err(LockfileError::MixSyntax {
            source: parsed.errors[0].clone(),
        });
    }

    let root = parsed.tree.root_node();
    extract_lockfile(root, source)
}

// ---------------------------------------------------------------------------
// Tree walk
// ---------------------------------------------------------------------------

fn extract_lockfile(root: tree_sitter::Node<'_>, source: &str) -> Result<Lockfile, LockfileError> {
    // Structure: source -> map -> map_content -> (keywords -> pair* | binary_operator*)
    let map_node =
        find_named_child_by_kind(root, "map").ok_or_else(|| LockfileError::NotMixMap {
            detail: "top-level expression is not a map literal (%{ ... })".to_string(),
        })?;

    let mut packages = Vec::new();

    // An empty map has no map_content; that is fine and yields no packages.
    if let Some(content) = find_named_child_by_kind(map_node, "map_content") {
        // Keyword-list (`:`) form: map_content -> keywords -> pair*
        if let Some(kws) = find_named_child_by_kind(content, "keywords") {
            let mut cursor = kws.walk();
            for child in kws.named_children(&mut cursor) {
                let child: tree_sitter::Node<'_> = child;
                if child.kind() != "pair" {
                    continue;
                }
                if let Some(pkg) = parse_pair(child, source)? {
                    packages.push(pkg);
                }
            }
        }

        // Fat-arrow (`=>`) form: map_content -> binary_operator*
        // The two forms are mutually exclusive in a well-formed map, but we
        // handle both in a single pass so a file that mixes both syntaxes
        // (legal in Elixir) is parsed correctly.
        let mut cursor = content.walk();
        for child in content.named_children(&mut cursor) {
            let child: tree_sitter::Node<'_> = child;
            if child.kind() != "binary_operator" {
                continue;
            }
            if let Some(pkg) = parse_arrow_pair(child, source)? {
                packages.push(pkg);
            }
        }
    }

    Ok(Lockfile {
        format_version: None,
        packages,
    })
}

/// Parse a `"name": value` keyword-list pair (`:` form).
///
/// Returns `None` for pairs whose key is not a `quoted_keyword` (structural
/// noise in the tree). Returns an error if the value is present but not a
/// tuple.
fn parse_pair(
    pair: tree_sitter::Node<'_>,
    source: &str,
) -> Result<Option<LockedPackage>, LockfileError> {
    // pair has two named children: quoted_keyword (the key) and the value.
    let named: Vec<tree_sitter::Node<'_>> = {
        let mut cursor = pair.walk();
        pair.named_children(&mut cursor).collect()
    };

    if named.len() < 2 {
        return Ok(None);
    }

    let key_node = named[0];
    let value_node = named[1];

    // Key must be a quoted_keyword: `"name":`
    if key_node.kind() != "quoted_keyword" {
        return Ok(None);
    }

    let name = extract_quoted_keyword_text(key_node, source);

    // Value must be a tuple.
    if value_node.kind() != "tuple" {
        return Err(LockfileError::BadMixEntry {
            name: name.clone(),
            detail: format!(
                "expected a tuple as entry value; got {:?}",
                value_node.kind()
            ),
        });
    }

    let entry = parse_source_tuple(value_node, source, &name)?;

    Ok(Some(LockedPackage {
        name,
        source: entry.source,
        level: None,
        checksum_outer: entry.checksum_outer,
        checksum_inner: entry.checksum_inner,
    }))
}

/// Parse a `"name" => value` fat-arrow pair (`=>` form).
///
/// tree-sitter-elixir represents `"name" => value` as a `binary_operator`
/// node with two named children: a `string` key and the value node. Returns
/// `None` if the key is not a `string` (structural noise). Returns an error
/// if the value is present but not a tuple.
fn parse_arrow_pair(
    op: tree_sitter::Node<'_>,
    source: &str,
) -> Result<Option<LockedPackage>, LockfileError> {
    // binary_operator has two named children: the key (string) and the value.
    let named: Vec<tree_sitter::Node<'_>> = {
        let mut cursor = op.walk();
        op.named_children(&mut cursor).collect()
    };

    if named.len() < 2 {
        return Ok(None);
    }

    let key_node = named[0];
    let value_node = named[1];

    // Key must be a string node: `"name"`.
    if key_node.kind() != "string" {
        return Ok(None);
    }

    let name = extract_string_text(key_node, source);

    // Value must be a tuple.
    if value_node.kind() != "tuple" {
        return Err(LockfileError::BadMixEntry {
            name: name.clone(),
            detail: format!(
                "expected a tuple as entry value; got {:?}",
                value_node.kind()
            ),
        });
    }

    let entry = parse_source_tuple(value_node, source, &name)?;

    Ok(Some(LockedPackage {
        name,
        source: entry.source,
        level: None,
        checksum_outer: entry.checksum_outer,
        checksum_inner: entry.checksum_inner,
    }))
}

/// Parse a `{:tag, ...}` source tuple.
fn parse_source_tuple(
    tuple_node: tree_sitter::Node<'_>,
    source: &str,
    dep_name: &str,
) -> Result<MixEntry, LockfileError> {
    let elements: Vec<tree_sitter::Node<'_>> = {
        let mut cursor = tuple_node.walk();
        tuple_node.named_children(&mut cursor).collect()
    };

    if elements.is_empty() {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: "source tuple is empty".to_string(),
        });
    }

    let tag_node = elements[0];
    let tag = extract_atom_text(tag_node, source).ok_or_else(|| LockfileError::BadMixEntry {
        name: dep_name.to_owned(),
        detail: format!(
            "first element of source tuple is not an atom; got {:?}",
            tag_node.kind()
        ),
    })?;

    match tag.as_str() {
        "hex" => parse_hex_entry(&elements, source, dep_name),
        "git" => parse_git_entry(&elements, source, dep_name),
        _ => {
            let payload = format_elements(&elements[1..], source);
            Ok(MixEntry {
                source: PackageSource::Unrecognised { tag, payload },
                checksum_outer: None,
                checksum_inner: None,
            })
        }
    }
}

/// Parse `{:hex, :name, "version", "inner_checksum", [:build_tools], [deps], "repo", "outer_checksum"}`.
///
/// Positions (named children only, 0-indexed):
/// - 0: `:hex`
/// - 1: `:pkg_name` (atom)
/// - 2: `"version"` (string)
/// - 3: `"inner_checksum"` (string) -- checksum of the unpacked contents
/// - 4: `[:build_tools]` (list of atoms)
/// - 5: `[dep_tuples]` (list, intentionally skipped)
/// - 6: `"repo"` (string)
/// - 7: `"outer_checksum"` (string) -- checksum of the `.tar` archive
///
/// The position-to-field mapping is Hex's, not ours: `Hex.Utils.lock/1`
/// destructures the tuple into a map with `inner_checksum` at position 3
/// and `outer_checksum` at position 7.
///
/// The tuple grew over time -- `repo` (position 6) and `outer_checksum`
/// (position 7) were appended by later Hex releases -- so shorter entries
/// appear in lock files that have not been regenerated. Hex reads these
/// with `Kernel.destructure/2`, which pads a short tuple with `nil` and
/// then defaults a missing `repo` to `"hexpm"`; only `tuple_size >= 9`
/// draws a warning. We accept 6 elements and up, the shortest form that
/// still carries checksum, build tools, and deps, and leave the trailing
/// fields `None` when absent. We do NOT synthesise the `"hexpm"` repo
/// default: this crate reports what the file says, and a caller that
/// wants Hex's default can apply it.
fn parse_hex_entry(
    elements: &[tree_sitter::Node<'_>],
    source: &str,
    dep_name: &str,
) -> Result<MixEntry, LockfileError> {
    if elements.len() < 6 {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "hex source tuple has {} elements; expected at least 6",
                elements.len()
            ),
        });
    }

    let package =
        extract_atom_text(elements[1], source).ok_or_else(|| LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "hex tuple[1] (package name atom) is not an atom; got {:?}",
                elements[1].kind()
            ),
        })?;

    let version = if elements[2].kind() == "string" {
        extract_string_text(elements[2], source)
    } else {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "hex tuple[2] (version) is not a string; got {:?}",
                elements[2].kind()
            ),
        });
    };

    let checksum_inner = if elements[3].kind() == "string" {
        let s = extract_string_text(elements[3], source);
        if s.is_empty() { None } else { Some(s) }
    } else {
        None
    };

    let build_tools = extract_atom_list(elements[4], source);

    // elements[5]: dep sub-list -- intentionally skipped.

    // Position 6: repo. Absent in the shortest legacy form.
    let repo = if elements.len() > 6 && elements[6].kind() == "string" {
        let s = extract_string_text(elements[6], source);
        if s.is_empty() { None } else { Some(s) }
    } else {
        None
    };

    // Position 7: outer checksum. Absent in both legacy forms.
    let checksum_outer = if elements.len() > 7 && elements[7].kind() == "string" {
        let s = extract_string_text(elements[7], source);
        if s.is_empty() { None } else { Some(s) }
    } else {
        None
    };

    Ok(MixEntry {
        source: PackageSource::Hex {
            package,
            version,
            build_tools,
            repo,
        },
        checksum_outer,
        checksum_inner,
    })
}

/// Parse `{:git, "url", "ref", [opts]}`.
///
/// The opts list is intentionally skipped. `sub_dir` is always `None` for
/// mix git entries (mix has no `git_subdir` analogue at v0.1).
fn parse_git_entry(
    elements: &[tree_sitter::Node<'_>],
    source: &str,
    dep_name: &str,
) -> Result<MixEntry, LockfileError> {
    if elements.len() < 3 {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "git source tuple has {} elements; expected at least 3",
                elements.len()
            ),
        });
    }

    let url = if elements[1].kind() == "string" {
        extract_string_text(elements[1], source)
    } else {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "git tuple[1] (url) is not a string; got {:?}",
                elements[1].kind()
            ),
        });
    };

    let reference = if elements[2].kind() == "string" {
        extract_string_text(elements[2], source)
    } else {
        return Err(LockfileError::BadMixEntry {
            name: dep_name.to_owned(),
            detail: format!(
                "git tuple[2] (ref) is not a string; got {:?}",
                elements[2].kind()
            ),
        });
    };

    Ok(MixEntry {
        source: PackageSource::Git {
            url,
            reference,
            sub_dir: None,
        },
        checksum_outer: None,
        checksum_inner: None,
    })
}

// ---------------------------------------------------------------------------
// Tree-sitter node helpers
// ---------------------------------------------------------------------------

/// Find the first *named* direct child of `node` whose `kind()` equals `kind`.
fn find_named_child_by_kind<'a>(
    node: tree_sitter::Node<'a>,
    kind: &str,
) -> Option<tree_sitter::Node<'a>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .find(|c: &tree_sitter::Node<'_>| c.kind() == kind)
}

/// Extract the text content from a `quoted_keyword` node (e.g. `"decimal":`).
///
/// A `quoted_keyword` contains a `quoted_content` child with the text, then the
/// colon terminator which tree-sitter includes in the node range. We extract
/// only the `quoted_content` child's text.
fn extract_quoted_keyword_text(node: tree_sitter::Node<'_>, source: &str) -> String {
    if let Some(qc) = find_named_child_by_kind(node, "quoted_content") {
        return source[qc.start_byte()..qc.end_byte()].to_owned();
    }
    // Fallback: strip `"` markers and trailing `:` from raw node text.
    let raw = &source[node.start_byte()..node.end_byte()];
    let stripped = raw.trim_end_matches(':').trim();
    if stripped.starts_with('"') && stripped.ends_with('"') && stripped.len() >= 2 {
        stripped[1..stripped.len() - 1].to_owned()
    } else {
        stripped.to_owned()
    }
}

/// Extract the text content of a `string` node (strip surrounding quotes).
///
/// tree-sitter-elixir wraps a `"..."` literal in a `string` node containing a
/// `quoted_content` child. We extract that child's text.
fn extract_string_text(node: tree_sitter::Node<'_>, source: &str) -> String {
    if let Some(qc) = find_named_child_by_kind(node, "quoted_content") {
        return source[qc.start_byte()..qc.end_byte()].to_owned();
    }
    // Fallback: strip the outer `"` characters from the raw node text.
    let raw = &source[node.start_byte()..node.end_byte()];
    if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        raw[1..raw.len() - 1].to_owned()
    } else {
        raw.to_owned()
    }
}

/// Extract the atom name from an `atom` or `quoted_atom` node.
///
/// `:hex` is an `atom` node whose raw text is `:hex`; strip the leading `:`.
fn extract_atom_text(node: tree_sitter::Node<'_>, source: &str) -> Option<String> {
    match node.kind() {
        "atom" => {
            let raw = &source[node.start_byte()..node.end_byte()];
            Some(raw.strip_prefix(':').unwrap_or(raw).to_owned())
        }
        "quoted_atom" => {
            if let Some(qc) = find_named_child_by_kind(node, "quoted_content") {
                Some(source[qc.start_byte()..qc.end_byte()].to_owned())
            } else {
                let raw = &source[node.start_byte()..node.end_byte()];
                let stripped = raw
                    .strip_prefix(":\"")
                    .and_then(|s: &str| s.strip_suffix('"'))
                    .unwrap_or(raw);
                Some(stripped.to_owned())
            }
        }
        _ => None,
    }
}

/// Extract atom names from a list node (e.g. `[:mix, :rebar3]`).
///
/// The list may or may not have an intermediate `list_content` child depending
/// on the grammar version. We walk named children of either the list itself or
/// its `list_content` child and collect atoms.
fn extract_atom_list(list_node: tree_sitter::Node<'_>, source: &str) -> Vec<String> {
    if list_node.kind() != "list" {
        return vec![];
    }
    let mut result = Vec::new();
    let mut cursor = list_node.walk();
    for child in list_node.named_children(&mut cursor) {
        let child: tree_sitter::Node<'_> = child;
        if let Some(name) = extract_atom_text(child, source) {
            result.push(name);
        }
    }
    result
}

/// Format a slice of nodes as raw text for `Unrecognised { payload }`.
fn format_elements(elements: &[tree_sitter::Node<'_>], source: &str) -> String {
    elements
        .iter()
        .map(|n: &tree_sitter::Node<'_>| source[n.start_byte()..n.end_byte()].to_owned())
        .collect::<Vec<_>>()
        .join(", ")
}

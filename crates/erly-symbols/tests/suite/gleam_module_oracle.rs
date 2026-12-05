// Oracle-backed differential tests for erly_symbols Gleam-module conversions.
//
// Each entry in the committed oracle (`tests/fixtures/gleam_module_oracle.toml`)
// records what the Gleam compiler *emitted* for one module: the `-module`
// attribute in the module's own generated `.erl`, the stem it wrote the `.erl`
// under, how a remote call in another module spells it, and the stem of its
// `.cache`. All four come out of a real `gleam build`, not out of a Rust
// reimplementation of the rule -- see the provenance header in the oracle
// file and ADR 0008.
//
// What each column pins:
//
//   module_attr   -> `gleam_module_to_erlang_atom` / `ModuleRef::to_atom`
//   artefact_stem -> the name the file has to have for erlc to accept the
//                    `-module` attribute in it
//   call_form     -> `ModuleRef::write_erlang_atom_form`, since this is the
//                    only one of the four that Gleam runs through its atom
//                    escaper
//   cache_stem    -> the same rule as spelled by Gleam's *other*
//                    implementation of it
//
// The first three are not independent witnesses. Gleam mangles a module name
// in exactly one function -- `module_erlang_name`,
// `compiler-core/src/build.rs:414` -- and the `-module` attribute, the `.erl`
// stem and the remote call all call it. Their agreement is true by
// construction, and this file does not claim otherwise. `cache_stem` is the
// one column Gleam derives elsewhere (`CacheFiles::new`,
// `compiler-core/src/build/package_loader.rs:1809-1810`, with its own inline
// `replace("/", "@")`), so it is the only pair whose disagreement would mean
// the rule had forked inside Gleam.
//
// The reverse direction (`erlang_atom_to_gleam_module`) is asserted against
// the same entries: splitting the emitted atom on `@` must give the source
// module's segments back.
//
// A divergence means our encoding disagrees with what the Gleam compiler
// actually produces -- that is a bug in our impl worth investigating.

use erly_symbols::{Atom, ModuleRef, erlang_atom_to_gleam_module, gleam_module_to_erlang_atom};

// ---------------------------------------------------------------------------
// Minimal [[entry]] TOML parser (same shape as elixir_module_oracle.rs)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct OracleEntry {
    description: String,
    gleam_module: String,
    module_attr: String,
    artefact_stem: String,
    call_form: String,
    cache_stem: String,
}

fn parse_oracle(text: &str) -> Vec<OracleEntry> {
    let mut entries: Vec<OracleEntry> = Vec::new();
    let mut current: Option<std::collections::HashMap<String, String>> = None;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "[[entry]]" {
            if let Some(fields) = current.take() {
                entries.push(fields_to_entry(fields));
            }
            current = Some(std::collections::HashMap::new());
            continue;
        }
        if let Some(ref mut fields) = current
            && let Some((key, rest)) = line.split_once('=')
        {
            let key = key.trim().to_string();
            let value = rest.trim();
            if value.starts_with('"') && value.ends_with('"') {
                let inner = &value[1..value.len() - 1];
                fields.insert(key, inner.to_string());
            }
        }
    }
    if let Some(fields) = current {
        entries.push(fields_to_entry(fields));
    }
    entries
}

fn fields_to_entry(fields: std::collections::HashMap<String, String>) -> OracleEntry {
    let get = |key: &str| {
        fields
            .get(key)
            .cloned()
            .unwrap_or_else(|| panic!("oracle entry missing `{key}`"))
    };
    OracleEntry {
        description: get("description"),
        gleam_module: get("gleam_module"),
        module_attr: get("module_attr"),
        artefact_stem: get("artefact_stem"),
        call_form: get("call_form"),
        cache_stem: get("cache_stem"),
    }
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

const ORACLE_TOML: &str = include_str!("../fixtures/gleam_module_oracle.toml");

/// The pinned number of committed oracle rows. Each row came out of a
/// real `gleam build`, so a changed count means the case set changed:
/// re-derive the row and update this constant consciously rather than
/// letting a deleted scenario silently stop being tested.
const EXPECTED_ORACLE_ROWS: usize = 12;

fn oracle() -> Vec<OracleEntry> {
    let entries = parse_oracle(ORACLE_TOML);
    assert!(
        !entries.is_empty(),
        "oracle file parsed to zero entries -- parser or file is broken"
    );
    assert_eq!(
        entries.len(),
        EXPECTED_ORACLE_ROWS,
        "gleam oracle case set changed: {} rows, expected {EXPECTED_ORACLE_ROWS}",
        entries.len()
    );
    entries
}

#[test]
fn encode_matches_the_module_gleam_emitted() {
    let mut failures: Vec<String> = Vec::new();

    for entry in &oracle() {
        let parts: Vec<&str> = entry.gleam_module.split('/').collect();

        // Gleam mangles a module name in two places: `module_erlang_name`,
        // which the `-module` attribute and the `.erl` stem both call, and an
        // inline copy in `CacheFiles::new` for the `.cache` stem. If the two
        // ever stop agreeing, the rule has forked inside Gleam and one of
        // our two consumers (erly-symbols, and the `.cache` decoder in
        // erly-syntax's `gleam_cache` module) is following the wrong one
        // -- so this is the comparison worth making. The
        // `-module`-vs-`.erl`-stem pair is one function read twice and cannot
        // disagree; erlc's requirement that the two match is what it stands
        // for, which is why it is still asserted.
        if entry.module_attr != entry.cache_stem {
            failures.push(format!(
                "[{}] Gleam's two mangling sites disagree: -module({}) vs .cache stem {:?}",
                entry.description, entry.module_attr, entry.cache_stem,
            ));
        }
        if entry.module_attr != entry.artefact_stem {
            failures.push(format!(
                "[{}] -module({}) would not compile in a file named {:?}.erl",
                entry.description, entry.module_attr, entry.artefact_stem,
            ));
        }

        match gleam_module_to_erlang_atom(&parts) {
            Ok(atom) if atom.as_str() == entry.module_attr => {}
            Ok(atom) => failures.push(format!(
                "[{}] gleam_module_to_erlang_atom({parts:?}) produced {:?}, \
                 Gleam emitted {:?}",
                entry.description,
                atom.as_str(),
                entry.module_attr,
            )),
            Err(e) => failures.push(format!(
                "[{}] gleam_module_to_erlang_atom({parts:?}) returned Err({e:?}), \
                 Gleam emitted {:?}",
                entry.description, entry.module_attr,
            )),
        }

        // ModuleRef::to_atom must agree with the free function.
        match ModuleRef::gleam(&parts).to_atom() {
            Ok(atom) if atom.as_str() == entry.module_attr => {}
            other => failures.push(format!(
                "[{}] ModuleRef::gleam({parts:?}).to_atom() gave {other:?}, \
                 Gleam emitted {:?}",
                entry.description, entry.module_attr,
            )),
        }
    }

    report(failures);
}

#[test]
fn decode_recovers_the_source_module_segments() {
    let mut failures: Vec<String> = Vec::new();

    for entry in &oracle() {
        let parts: Vec<&str> = entry.gleam_module.split('/').collect();
        let atom: Atom = entry
            .module_attr
            .parse()
            .expect("oracle module atom is within the length cap");

        let decoded = erlang_atom_to_gleam_module(&atom);
        if parts.len() == 1 {
            // Documented one-way case: a single-segment Gleam module leaves
            // no `@` behind, so the atom carries no evidence it came from
            // Gleam at all.
            if decoded.is_some() {
                failures.push(format!(
                    "[{}] erlang_atom_to_gleam_module({:?}) returned {decoded:?}; \
                     single-segment modules must decode to None",
                    entry.description, entry.module_attr,
                ));
            }
            continue;
        }

        if decoded.as_deref() != Some(parts.as_slice()) {
            failures.push(format!(
                "[{}] erlang_atom_to_gleam_module({:?}) returned {decoded:?}, \
                 expected {parts:?}",
                entry.description, entry.module_attr,
            ));
        }

        // The three-way classifier must route the same atom to Gleam.
        match ModuleRef::from_atom(&atom) {
            ModuleRef::Gleam(got) => {
                let got: Vec<&str> = got.as_slice().iter().map(|p| p.as_ref()).collect();
                if got != parts {
                    failures.push(format!(
                        "[{}] ModuleRef::from_atom({:?}) gave parts {got:?}, expected {parts:?}",
                        entry.description, entry.module_attr,
                    ));
                }
            }
            other => failures.push(format!(
                "[{}] ModuleRef::from_atom({:?}) classified as {other:?}, expected Gleam",
                entry.description, entry.module_attr,
            )),
        }
    }

    report(failures);
}

#[test]
fn erlang_source_form_matches_gleams_remote_call() {
    let mut failures: Vec<String> = Vec::new();

    for entry in &oracle() {
        let parts: Vec<&str> = entry.gleam_module.split('/').collect();
        let mut rendered = String::new();
        ModuleRef::gleam(&parts)
            .write_erlang_atom_form(&mut rendered)
            .expect("String never fails to write");

        if rendered != entry.call_form {
            failures.push(format!(
                "[{}] write_erlang_atom_form({parts:?}) wrote {rendered:?}, \
                 Gleam's generated call spells it {:?}",
                entry.description, entry.call_form,
            ));
        }
    }

    report(failures);
}

fn report(failures: Vec<String>) {
    if !failures.is_empty() {
        let msg = failures.join("\n");
        panic!(
            "{} oracle divergence(s) between erly_symbols Gleam-module \
             conversions and the Gleam compiler's own output:\n\n{msg}",
            failures.len()
        );
    }
}

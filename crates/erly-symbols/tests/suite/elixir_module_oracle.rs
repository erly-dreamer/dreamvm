// Oracle-backed differential tests for erly_symbols Elixir-module conversions.
//
// Each entry in the committed oracle (`tests/fixtures/elixir_module_oracle.toml`)
// records what Elixir's `Module.concat/1` + `Atom.to_string/1` produces
// for a specific dotted module name input. We assert that our
// `elixir_module_to_erlang_atom` reproduces that behaviour.
//
// A divergence means our conversion disagrees with Elixir's own
// `Module.concat/1` and is a bug in our impl worth investigating.
// (The oracle records the library conversion, not compiler emission;
// see the provenance header in the oracle file.)
//
// The oracle covers the load-bearing cases named in the scope doc:
//   - Bare-alias input (Foo.Bar) vs already-prefixed (Elixir.Foo.Bar)
//   - Double-prefix (Elixir.Elixir.Foo) as a valid unusual module
//   - The special case: "Elixir" alone produces the atom "Elixir" (no dot)
//
// See ADR 0008 for the oracle discipline.

use erly_symbols::elixir_module_to_erlang_atom;

// ---------------------------------------------------------------------------
// Minimal [[entry]] TOML parser (reused shape from atom_oracle.rs)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct OracleEntry {
    description: String,
    module: String,
    outcome: String,
    beam_atom: Option<String>,
    reason: Option<String>,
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
    OracleEntry {
        description: fields.get("description").cloned().unwrap_or_default(),
        module: fields.get("module").cloned().unwrap_or_default(),
        outcome: fields.get("outcome").cloned().unwrap_or_default(),
        beam_atom: fields.get("beam_atom").cloned(),
        reason: fields.get("reason").cloned(),
    }
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

#[test]
fn oracle_matches_elixir_behaviour() {
    let oracle_text = include_str!("../fixtures/elixir_module_oracle.toml");
    let entries = parse_oracle(oracle_text);
    assert!(
        !entries.is_empty(),
        "oracle file parsed to zero entries -- parser or file is broken"
    );

    let mut failures: Vec<String> = Vec::new();

    for entry in &entries {
        // Split the dotted module name into parts for our encoder.
        // Both "Foo.Bar" and "Elixir.Foo.Bar" are valid inputs to
        // elixir_module_to_erlang_atom -- it normalises both.
        let parts: Vec<&str> = entry.module.split('.').collect();
        let result = elixir_module_to_erlang_atom(&parts);

        match entry.outcome.as_str() {
            "ok" => {
                let expected = entry.beam_atom.as_deref().unwrap_or("");
                match result {
                    Ok(atom) => {
                        if atom.as_str() != expected {
                            failures.push(format!(
                                "[{}] elixir_module_to_erlang_atom({:?}) produced {:?}, \
                                 oracle says {:?}",
                                entry.description,
                                entry.module,
                                atom.as_str(),
                                expected,
                            ));
                        }
                    }
                    Err(e) => failures.push(format!(
                        "[{}] elixir_module_to_erlang_atom({:?}) returned Err({e:?}) \
                         but oracle says ok ({expected:?})",
                        entry.description, entry.module,
                    )),
                }
            }
            "error" => {
                let reason = entry.reason.as_deref().unwrap_or("");
                match result {
                    Ok(atom) => failures.push(format!(
                        "[{}] DIVERGENCE: elixir_module_to_erlang_atom({:?}) accepted input \
                         (produced {:?}) but oracle says error: {reason}",
                        entry.description,
                        entry.module,
                        atom.as_str(),
                    )),
                    Err(_) => { /* expected */ }
                }
            }
            other => failures.push(format!(
                "[{}] oracle has unknown outcome {:?}",
                entry.description, other
            )),
        }
    }

    if !failures.is_empty() {
        let msg = failures.join("\n");
        panic!(
            "{} oracle divergence(s) found between erly_symbols Elixir-module \
             conversions and the committed Elixir behaviour:\n\n{msg}",
            failures.len()
        );
    }
}

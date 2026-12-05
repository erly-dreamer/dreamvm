// Oracle-backed differential tests for erly_symbols::Atom.
//
// Each entry in the committed oracle (`tests/fixtures/atom_oracle.toml`)
// records what OTP's `binary_to_atom/2` does for a specific input.
// We assert that our Atom constructors reproduce that behaviour exactly.
//
// A divergence (our impl accepts where Erlang rejects, or vice versa) is a
// bug in our impl -- or, if Erlang's documented behaviour is wrong, a finding
// worth reporting upstream. Either way the test fails with a clear message
// naming the case.
//
// The TOML file is hand-parseable (flat [[entry]] tables, string values only);
// pulling in a full TOML library for tests would add more complexity than the
// 60-line parser below.
//
// See ADR 0008 for the oracle discipline.

use erly_symbols::{Atom, AtomError};

// ---------------------------------------------------------------------------
// Minimal TOML [[entry]] parser
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct OracleEntry {
    description: String,
    input_hex: String,
    encoding: String,
    outcome: String,
    /// Present when outcome == "ok".
    output_hex: Option<String>,
    /// Present when outcome == "error".
    reason: Option<String>,
}

/// Parse the oracle TOML file into a list of entries.
///
/// The file uses only `[[entry]]` tables with string values.  We do not
/// need a full TOML parser; the subset we cover is:
///   - Lines starting with `#` or blank: skip.
///   - `[[entry]]`: begin a new entry.
///   - `key = "value"`: record the key/value in the current entry.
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
        if let Some(ref mut fields) = current {
            // Parse `key = "value"` or `key   = "value"` (with alignment spaces).
            if let Some((key, rest)) = line.split_once('=') {
                let key = key.trim().to_string();
                let value = rest.trim();
                // Strip surrounding double-quotes.
                if value.starts_with('"') && value.ends_with('"') {
                    let inner = &value[1..value.len() - 1];
                    fields.insert(key, inner.to_string());
                }
            }
        }
    }
    // Flush the last entry.
    if let Some(fields) = current {
        entries.push(fields_to_entry(fields));
    }
    entries
}

fn fields_to_entry(fields: std::collections::HashMap<String, String>) -> OracleEntry {
    OracleEntry {
        description: fields.get("description").cloned().unwrap_or_default(),
        input_hex: fields.get("input_hex").cloned().unwrap_or_default(),
        encoding: fields.get("encoding").cloned().unwrap_or_default(),
        outcome: fields.get("outcome").cloned().unwrap_or_default(),
        output_hex: fields.get("output_hex").cloned(),
        reason: fields.get("reason").cloned(),
    }
}

/// Decode a hex string to bytes.  Panics on odd-length or non-hex input.
///
/// Digits are validated as ASCII hex before pairing, so a stray
/// character such as `+` reaches this helper's diagnostic instead of
/// `from_str_radix`, which accepts a leading sign (`"+f"` parses as 15).
fn from_hex(s: &str) -> Vec<u8> {
    if s.is_empty() {
        return Vec::new();
    }
    let bytes = s.as_bytes();
    assert!(
        bytes.len().is_multiple_of(2),
        "oracle hex string has odd length: {s:?}"
    );
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[hi, lo]| (hex_digit(hi) << 4) | hex_digit(lo))
        .collect()
}

/// One ASCII hex digit's value; panics naming the offending character.
fn hex_digit(b: u8) -> u8 {
    match (b as char).to_digit(16) {
        Some(digit) => digit as u8,
        None => panic!("oracle hex contains a non-hex character: {:?}", b as char),
    }
}

#[test]
#[should_panic(expected = "non-hex")]
fn from_hex_rejects_non_hex_characters() {
    // `from_str_radix` would parse `"+f"` as a signed value; the
    // digit validation must reject it instead.
    from_hex("+f");
}

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

#[test]
fn oracle_matches_erlang_behaviour() {
    let oracle_text = include_str!("../fixtures/atom_oracle.toml");
    let entries = parse_oracle(oracle_text);
    assert!(
        !entries.is_empty(),
        "oracle file parsed to zero entries -- parser or file is broken"
    );

    let mut failures: Vec<String> = Vec::new();

    for entry in &entries {
        let input = from_hex(&entry.input_hex);

        match entry.encoding.as_str() {
            "utf8" => check_utf8_entry(&input, entry, &mut failures),
            "latin1" => check_latin1_entry(&input, entry, &mut failures),
            other => failures.push(format!(
                "[{}] unknown encoding {:?} in oracle",
                entry.description, other
            )),
        }
    }

    if !failures.is_empty() {
        let msg = failures.join("\n");
        panic!(
            "{} oracle divergence(s) found between erly_symbols::Atom \
             and the committed OTP behaviour:\n\n{msg}",
            failures.len()
        );
    }
}

fn check_utf8_entry(input: &[u8], entry: &OracleEntry, failures: &mut Vec<String>) {
    let result = Atom::from_utf8(input);
    match entry.outcome.as_str() {
        "ok" => {
            let expected_output = from_hex(entry.output_hex.as_deref().unwrap_or(""));
            match result {
                Ok(atom) => {
                    if atom.as_bytes() != expected_output.as_slice() {
                        failures.push(format!(
                            "[{}] from_utf8 succeeded but output mismatch:\n  \
                             got:      {}\n  expected: {}",
                            entry.description,
                            hex_str(atom.as_bytes()),
                            hex_str(&expected_output),
                        ));
                    }
                }
                Err(e) => failures.push(format!(
                    "[{}] from_utf8 returned Err({e:?}) but oracle says ok",
                    entry.description,
                )),
            }
        }
        "error" => {
            let reason = entry.reason.as_deref().unwrap_or("");
            match result {
                Ok(atom) => failures.push(format!(
                    "[{}] DIVERGENCE: from_utf8 accepted input (produced {:?}) \
                     but Erlang raises {reason}",
                    entry.description,
                    atom.as_str(),
                )),
                Err(AtomError::InvalidUtf8) if reason == "badarg" => { /* expected */ }
                Err(AtomError::TooLong) if reason == "system_limit" => { /* expected */ }
                Err(e) => failures.push(format!(
                    "[{}] from_utf8 returned Err({e:?}) but oracle reason is {reason:?}; \
                     error variant mismatch",
                    entry.description,
                )),
            }
        }
        other => failures.push(format!(
            "[{}] oracle has unknown outcome {:?}",
            entry.description, other
        )),
    }
}

fn check_latin1_entry(input: &[u8], entry: &OracleEntry, failures: &mut Vec<String>) {
    let result = Atom::from_latin1(input);
    match entry.outcome.as_str() {
        "ok" => {
            let expected_output = from_hex(entry.output_hex.as_deref().unwrap_or(""));
            match result {
                Ok(atom) => {
                    if atom.as_bytes() != expected_output.as_slice() {
                        failures.push(format!(
                            "[{}] from_latin1 succeeded but output mismatch:\n  \
                             got:      {}\n  expected: {}",
                            entry.description,
                            hex_str(atom.as_bytes()),
                            hex_str(&expected_output),
                        ));
                    }
                }
                Err(e) => failures.push(format!(
                    "[{}] from_latin1 returned Err({e:?}) but oracle says ok",
                    entry.description,
                )),
            }
        }
        "error" => {
            let reason = entry.reason.as_deref().unwrap_or("");
            match result {
                Ok(atom) => failures.push(format!(
                    "[{}] DIVERGENCE: from_latin1 accepted input (produced {:?}) \
                     but Erlang raises {reason}",
                    entry.description,
                    atom.as_str(),
                )),
                Err(AtomError::TooLong) if reason == "system_limit" => { /* expected */ }
                Err(e) => failures.push(format!(
                    "[{}] from_latin1 returned Err({e:?}) but oracle reason is {reason:?}; \
                     error variant mismatch",
                    entry.description,
                )),
            }
        }
        other => failures.push(format!(
            "[{}] oracle has unknown outcome {:?}",
            entry.description, other
        )),
    }
}

/// Format bytes as uppercase hex for diagnostic messages.
fn hex_str(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join("")
}

// Differential oracle test for erly-ei-print.
//
// For each entry in `tests/fixtures/ei_print_oracle.toml`:
//   1. Decode `etf_hex` to a Term via erly_etf::decode_term (the same
//      bytes the C probe fed to the real ei_print_term).
//   2. Run erly_etf::ei::ei_print::print_term on that Term.
//   3. Assert the text equals `result` STRING-FOR-STRING (or, when
//      `result` is "ERR", record a loud failure and continue: the port
//      has no rejection path, and the corpus is all printable shapes).
//
// String-for-string (not structural) is the right discipline here: the
// deliverable is the exact text `erl_call` prints, and `ei_print_term`
// is the authority for that text. Each row compares the port's
// rendering of the term decoded from the captured wire bytes against
// the text `ei_print_term` produced for those same bytes, recorded in
// the fixture; no encoder participates.
//
// The oracle was generated against the real OTP `libei` by the retired
// xtask selector `gen-ei-print-oracle`; its header says how to refresh it. See
// ADR 0008. DO NOT hand-edit the oracle file.

use erly_etf::decode_term;
use erly_etf::ei::ei_print::print_term;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Oracle {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
struct OracleEntry {
    description: String,
    etf_hex: String,
    result: String,
}

fn parse_oracle(text: &str) -> Vec<OracleEntry> {
    let oracle: Oracle = toml::from_str(text).expect("oracle TOML parses");
    oracle.entry
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    assert!(
        hex.len().is_multiple_of(2),
        "oracle etf_hex must be whole hex digit pairs, got {hex:?}"
    );
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("oracle etf_hex is valid hex"))
        .collect()
}

#[test]
fn differential_oracle() {
    let text = include_str!("../fixtures/ei_print_oracle.toml");
    let entries = parse_oracle(text);
    // The pinned count is a corpus size check. Row descriptions must be
    // unique so a swapped row cannot hide behind the size, and every
    // present row is still compared against its recorded text below.
    assert_eq!(
        entries.len(),
        66,
        "expected the full curated oracle corpus, found {} entries",
        entries.len()
    );
    let mut seen = std::collections::HashSet::new();
    for entry in &entries {
        assert!(
            seen.insert(entry.description.as_str()),
            "oracle row descriptions must be unique, found duplicate {:?}",
            entry.description
        );
    }

    let mut failures: Vec<String> = Vec::new();

    for entry in &entries {
        let bytes = hex_to_bytes(&entry.etf_hex);
        // The captured hex is one complete term; any remainder would mean
        // a malformed fixture row.
        let term = match decode_term(&bytes) {
            Ok((t, rest)) => {
                assert!(
                    rest.is_empty(),
                    "[{}] etf_hex {:?} leaves {} unread trailing bytes",
                    entry.description,
                    entry.etf_hex,
                    rest.len()
                );
                t
            }
            Err(e) => {
                failures.push(format!(
                    "[{}] etf_hex {:?} does not decode to a Term: {e}",
                    entry.description, entry.etf_hex
                ));
                continue;
            }
        };

        if entry.result == "ERR" {
            // ei_print_term rejected the term. The corpus does not
            // currently include such shapes; if one is added, the port
            // would need a corresponding rejection path. Flag loudly.
            failures.push(format!(
                "[{}] oracle says ERR but the port has no rejection path; \
                 term {:?} -- review the corpus",
                entry.description, term
            ));
            continue;
        }

        let got = print_term(&term);
        if got != entry.result {
            failures.push(format!(
                "[{}] term {:?}: port printed {:?} != ei printed {:?}",
                entry.description, term, got, entry.result
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "differential oracle mismatches ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

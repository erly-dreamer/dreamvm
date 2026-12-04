// Differential oracle test for erly-ei-term.
//
// For each entry in `tests/fixtures/ei_term_oracle.toml`:
//   - If `result` is "ERR" (the ei scanner rejected the input):
//       assert that `parse_term_only(source)` returns Err.
//   - Otherwise (`result` is hex of the ei_x_buff bytes):
//       1. Parse `source` with `parse_term_only`.
//       2. Decode the oracle hex to a Term via erly_etf::decode_term.
//       3. Assert the two Terms are structurally equal.
//
// Structural (decode-both) comparison, not byte-for-byte: ei encodes an
// integer list as LIST_EXT while erly-etf's encoder uses the term-
// equivalent STRING_EXT, and both decode to the identical Erlang term.
// What the oracle pins is that the parser produces the SAME term value
// `ei` (and hence `erl_call`) builds -- the deliverable is a Term, not
// a particular ETF encoding of it.
//
// The oracle was generated against the real OTP `libei` by the retired
// xtask selector `gen-ei-term-oracle`; its header says how to refresh it. See
// ADR 0008. DO NOT hand-edit the oracle file.

use erly_etf::decode_term;
use erly_etf::ei::ei_term::parse_term_only;
use serde::Deserialize;

// ---------------------------------------------------------------------------
// Oracle file loading
// ---------------------------------------------------------------------------
//
// A real TOML parse (the dev-dependency `toml`) is load-bearing here:
// the serde serializer emits literal strings (`'...'`, `'''...'''`) for
// sources containing `"` / `\` / `'`, and a hand-rolled basic-string
// decoder mis-reads those. The oracle corpus deliberately includes such
// sources (strings, quoted atoms with escapes), so the loader must
// honour every TOML string form.

#[derive(Debug, Deserialize)]
struct Oracle {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
struct OracleEntry {
    description: String,
    source: String,
    result: String,
}

fn parse_oracle(text: &str) -> Vec<OracleEntry> {
    let oracle: Oracle = toml::from_str(text).expect("oracle TOML parses");
    oracle.entry
}

fn hex_to_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("oracle result is valid hex"))
        .collect()
}

// ---------------------------------------------------------------------------
// The oracle test
// ---------------------------------------------------------------------------

#[test]
fn differential_oracle() {
    let text = include_str!("../fixtures/ei_term_oracle.toml");
    let entries = parse_oracle(text);
    assert!(
        entries.len() >= 60,
        "expected the full curated oracle corpus, found {} entries",
        entries.len()
    );
    // The rejection half of the corpus is its own contract: ei's
    // structural rejections must keep their own floor, not just the
    // total row count.
    let rejections = entries.iter().filter(|e| e.result == "ERR").count();
    assert!(
        rejections >= 14,
        "expected the curated rejection corpus, found {rejections} ERR rows"
    );

    let mut failures: Vec<String> = Vec::new();

    for entry in &entries {
        let parsed = parse_term_only(entry.source.as_bytes());

        if entry.result == "ERR" {
            // ei rejected this input; the parser must too.
            if parsed.is_ok() {
                failures.push(format!(
                    "[{}] source={:?}: ei rejected (ERR) but parser accepted: {:?}",
                    entry.description, entry.source, parsed
                ));
            }
            continue;
        }

        // ei accepted: compare structurally against the decoded oracle
        // term, which must span the captured bytes exactly.
        let oracle_bytes = hex_to_bytes(&entry.result);
        let oracle_term = match decode_term(&oracle_bytes) {
            Ok((t, rest)) => {
                assert!(
                    rest.is_empty(),
                    "[{}] oracle bytes {:?} leave {} unread trailing bytes",
                    entry.description,
                    entry.result,
                    rest.len()
                );
                t
            }
            Err(e) => {
                failures.push(format!(
                    "[{}] source={:?}: oracle bytes {:?} do not decode to a single term: {e} \
                     (eager-improper degenerate cases must not be in the oracle corpus)",
                    entry.description, entry.source, entry.result
                ));
                continue;
            }
        };

        match parsed {
            Ok(term) => {
                if term != oracle_term {
                    failures.push(format!(
                        "[{}] source={:?}: parser term {:?} != ei term {:?}",
                        entry.description, entry.source, term, oracle_term
                    ));
                }
            }
            Err(e) => {
                failures.push(format!(
                    "[{}] source={:?}: ei accepted but parser rejected: {e}",
                    entry.description, entry.source
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "differential oracle mismatches ({}):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

//! Real-fixture round-trip tests.
//!
//! Decodes each committed fixture from `tests/fixtures/relup_fixtures.toml`,
//! calls `from_term`, pretty-prints, and asserts structural correctness.
//! The fixtures are a committed static capture; the module header of
//! `tests/fixtures/relup_README.md` describes their provenance.
//!
//! Per ADR 0008: the oracle discipline for format and protocol crates.

use erly_etf::decode_with_prefix;
use erly_release::relup::{LowLevelInstruction, from_source_bytes, from_term, print_relup};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct FixtureFile {
    entry: Vec<FixtureEntry>,
}

#[derive(Debug, Deserialize)]
struct FixtureEntry {
    description: String,
    etf_hex: String,
}

fn hex_decode(s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2),
        "odd hex string length for fixture data"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn load_fixtures() -> Vec<FixtureEntry> {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/relup_fixtures.toml"
    ))
    .expect("fixtures/relup_fixtures.toml must exist (a committed static capture)");

    let file: FixtureFile = toml::from_str(&text).expect("valid TOML");
    file.entry
}

#[test]
fn test_all_fixtures_parse_and_print() {
    let entries = load_fixtures();
    assert!(
        !entries.is_empty(),
        "fixture file is empty"
    );

    for entry in &entries {
        let bytes = hex_decode(&entry.etf_hex);

        let term = decode_with_prefix(&bytes)
            .unwrap_or_else(|e| panic!("ETF decode failed for {:?}: {e}", entry.description));

        let relup = from_term(term)
            .unwrap_or_else(|e| panic!("from_term failed for {:?}: {e}", entry.description));

        let printed = print_relup(&relup)
            .unwrap_or_else(|e| panic!("print_relup failed for {:?}: {e}", entry.description));
        assert!(
            !printed.is_empty(),
            "print_relup returned empty string for {:?}",
            entry.description
        );
        assert!(
            printed.is_ascii(),
            "print_relup for {:?} produced non-ASCII output",
            entry.description
        );
        assert!(
            printed.contains(&relup.current_vsn.0),
            "printed relup for {:?} does not contain current_vsn {:?}",
            entry.description,
            relup.current_vsn.0
        );

        // DoD: re-feed the printed output through from_source_bytes and assert
        // structural equality with the original parse result.
        let reparsed = from_source_bytes(printed.as_bytes()).unwrap_or_else(|e| {
            panic!(
                "re-parse of printed relup failed for {:?}: {e}\nPrinted:\n{printed}",
                entry.description
            )
        });
        assert_eq!(
            reparsed.current_vsn, relup.current_vsn,
            "round-trip mismatch: current_vsn for {:?}",
            entry.description
        );
        assert_eq!(
            reparsed.upgrades.len(),
            relup.upgrades.len(),
            "round-trip mismatch: upgrades count for {:?}",
            entry.description
        );
        assert_eq!(
            reparsed.downgrades.len(),
            relup.downgrades.len(),
            "round-trip mismatch: downgrades count for {:?}",
            entry.description
        );
        for (i, (orig, rt)) in relup
            .upgrades
            .iter()
            .zip(reparsed.upgrades.iter())
            .enumerate()
        {
            assert_eq!(
                rt.from_or_to, orig.from_or_to,
                "round-trip mismatch: upgrades[{i}].from_or_to for {:?}",
                entry.description
            );
            assert_eq!(
                rt.descr, orig.descr,
                "round-trip mismatch: upgrades[{i}].descr for {:?}",
                entry.description
            );
            assert_eq!(
                rt.instructions, orig.instructions,
                "round-trip mismatch: upgrades[{i}].instructions for {:?}",
                entry.description
            );
        }
        for (i, (orig, rt)) in relup
            .downgrades
            .iter()
            .zip(reparsed.downgrades.iter())
            .enumerate()
        {
            assert_eq!(
                rt.from_or_to, orig.from_or_to,
                "round-trip mismatch: downgrades[{i}].from_or_to for {:?}",
                entry.description
            );
            assert_eq!(
                rt.descr, orig.descr,
                "round-trip mismatch: downgrades[{i}].descr for {:?}",
                entry.description
            );
            assert_eq!(
                rt.instructions, orig.instructions,
                "round-trip mismatch: downgrades[{i}].instructions for {:?}",
                entry.description
            );
        }

        let total_instructions: usize = relup
            .upgrades
            .iter()
            .chain(relup.downgrades.iter())
            .map(|v| v.instructions.len())
            .sum();
        eprintln!(
            "fixture {:?}: vsn={:?}, {} upgrade entries, {} downgrade entries, {} total instructions",
            entry.description,
            relup.current_vsn.0,
            relup.upgrades.len(),
            relup.downgrades.len(),
            total_instructions
        );
    }

    eprintln!("realfixture: {} fixtures parsed ok", entries.len());
}

#[test]
fn test_fixture_coverage() {
    let entries = load_fixtures();

    for entry in &entries {
        let bytes = hex_decode(&entry.etf_hex);
        let term = decode_with_prefix(&bytes).expect("ETF decode");
        let relup = from_term(term).expect("from_term");

        match entry.description.as_str() {
            "minimal" => {
                assert!(
                    !relup.upgrades.is_empty(),
                    "minimal: expected non-empty upgrades"
                );
                assert!(
                    !relup.downgrades.is_empty(),
                    "minimal: expected non-empty downgrades"
                );
                let has_restart = relup.upgrades.iter().any(|v| {
                    v.instructions
                        .contains(&LowLevelInstruction::RestartNewEmulator)
                });
                assert!(
                    has_restart,
                    "minimal: expected restart_new_emulator instruction"
                );
            }
            "comprehensive" => {
                let instructions: Vec<&LowLevelInstruction> = relup
                    .upgrades
                    .iter()
                    .flat_map(|v| v.instructions.iter())
                    .collect();

                assert!(
                    instructions.contains(&&LowLevelInstruction::PointOfNoReturn),
                    "comprehensive: missing point_of_no_return"
                );
                assert!(
                    instructions.contains(&&LowLevelInstruction::RestartNewEmulator),
                    "comprehensive: missing restart_new_emulator"
                );
                assert!(
                    instructions.contains(&&LowLevelInstruction::RestartEmulator),
                    "comprehensive: missing restart_emulator"
                );
                let has_load_obj = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::LoadObjectCode { .. }));
                let has_apply = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::Apply { .. }));
                let has_sync = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::SyncNodes { .. }));
                let has_suspend = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::Suspend(_)));
                let has_code_change = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::CodeChange { .. }));
                let has_load = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::Load(_)));
                let has_remove = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::Remove(_)));
                let has_purge = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::Purge(_)));
                let has_resume = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::Resume(_)));
                let has_stop = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::Stop(_)));
                let has_start = instructions
                    .iter()
                    .any(|i| matches!(i, LowLevelInstruction::Start(_)));
                assert!(has_load_obj, "comprehensive: missing load_object_code");
                assert!(has_apply, "comprehensive: missing apply");
                assert!(has_sync, "comprehensive: missing sync_nodes");
                assert!(has_suspend, "comprehensive: missing suspend");
                assert!(has_code_change, "comprehensive: missing code_change");
                assert!(has_load, "comprehensive: missing load");
                assert!(has_remove, "comprehensive: missing remove");
                assert!(has_purge, "comprehensive: missing purge");
                assert!(has_resume, "comprehensive: missing resume");
                assert!(has_stop, "comprehensive: missing stop");
                assert!(has_start, "comprehensive: missing start");
            }
            other => {
                eprintln!("fixture {other:?}: no specific coverage assertion (ok)");
            }
        }
    }
}

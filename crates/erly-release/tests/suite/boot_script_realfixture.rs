//! Real-fixture tests.
//!
//! Parses the committed OTP bootstrap `.boot` files and asserts structural
//! properties. Each fixture exercises a distinct shape from the production
//! BEAM bootstrap. Round-trip stability (encode->re-parse yields the same
//! value) is also verified.
//!
//! The committed bytes are retained OTP 29 `bootstrap/bin/` fixtures.

use erly_release::boot_script::{Instruction, encode_bytes, parse_bytes};

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("could not read fixture {name}: {e}"))
}

fn assert_round_trip_stable(fixture_name: &str, bytes: &[u8]) {
    let script =
        parse_bytes(bytes).unwrap_or_else(|e| panic!("{fixture_name}: parse failed: {e:?}"));

    let bytes2 = encode_bytes(&script);

    let script2 = parse_bytes(&bytes2)
        .unwrap_or_else(|e| panic!("{fixture_name}: re-parse after encode failed: {e:?}"));

    assert_eq!(
        script, script2,
        "{fixture_name}: encode->re-parse did not reproduce the original BootScript"
    );
}

fn has_instruction_tag(instructions: &[Instruction], tag: &str) -> bool {
    instructions.iter().any(|inst| {
        matches!(
            (tag, inst),
            ("preLoaded", Instruction::PreLoaded(_))
                | ("progress", Instruction::Progress(_))
                | ("path", Instruction::Path(_))
                | ("primLoad", Instruction::PrimLoad(_))
                | ("kernel_load_completed", Instruction::KernelLoadCompleted)
                | ("kernelProcess", Instruction::KernelProcess { .. })
                | ("apply", Instruction::Apply(_))
        )
    })
}

// ---------------------------------------------------------------------------
// start.boot -- canonical bootstrap, all seven instruction tags, 22 insts
// ---------------------------------------------------------------------------

#[test]
fn start_boot_parses() {
    let bytes = fixture("start.boot");
    let script = parse_bytes(&bytes).expect("start.boot must parse");

    assert_eq!(script.name, "Erlang/OTP");
    assert!(!script.vsn.is_empty(), "vsn must not be empty");
    assert_eq!(
        script.instructions.len(),
        22,
        "retained start.boot has 22 instructions"
    );

    // All seven instruction tags must appear.
    for tag in &[
        "preLoaded",
        "progress",
        "path",
        "primLoad",
        "kernel_load_completed",
        "kernelProcess",
        "apply",
    ] {
        assert!(
            has_instruction_tag(&script.instructions, tag),
            "start.boot missing instruction tag `{tag}`"
        );
    }
}

#[test]
fn start_boot_round_trip_stable() {
    let bytes = fixture("start.boot");
    assert_round_trip_stable("start.boot", &bytes);
}

// ---------------------------------------------------------------------------
// no_dot_erlang.boot -- disables .erlang user script, 21 insts
// ---------------------------------------------------------------------------

#[test]
fn no_dot_erlang_boot_parses() {
    let bytes = fixture("no_dot_erlang.boot");
    let script = parse_bytes(&bytes).expect("no_dot_erlang.boot must parse");

    assert_eq!(script.name, "Erlang/OTP");
    assert!(!script.vsn.is_empty());
    assert_eq!(
        script.instructions.len(),
        21,
        "retained no_dot_erlang.boot has 21 instructions"
    );

    // Still has all seven tags.
    for tag in &[
        "preLoaded",
        "progress",
        "path",
        "primLoad",
        "kernel_load_completed",
        "kernelProcess",
        "apply",
    ] {
        assert!(
            has_instruction_tag(&script.instructions, tag),
            "no_dot_erlang.boot missing instruction tag `{tag}`"
        );
    }
}

#[test]
fn no_dot_erlang_boot_round_trip_stable() {
    let bytes = fixture("no_dot_erlang.boot");
    assert_round_trip_stable("no_dot_erlang.boot", &bytes);
}

// ---------------------------------------------------------------------------
// Cross-fixture consistency: both share the same name and vsn
// ---------------------------------------------------------------------------

#[test]
fn all_fixtures_same_name_vsn() {
    let start = parse_bytes(&fixture("start.boot")).expect("start.boot must parse");
    let no_dot =
        parse_bytes(&fixture("no_dot_erlang.boot")).expect("no_dot_erlang.boot must parse");
    assert_eq!(start.name, "Erlang/OTP");
    assert_eq!(no_dot.name, start.name);
    assert_eq!(no_dot.vsn, start.vsn);
}

// ---------------------------------------------------------------------------
// preLoaded list is non-empty in both fixtures
// ---------------------------------------------------------------------------

#[test]
fn all_fixtures_have_non_empty_preloaded() {
    for fixture_name in &["start.boot", "no_dot_erlang.boot"] {
        let bytes = fixture(fixture_name);
        let script =
            parse_bytes(&bytes).unwrap_or_else(|e| panic!("{fixture_name}: parse failed: {e:?}"));

        let has_non_empty_preloaded = script
            .instructions
            .iter()
            .any(|inst| matches!(inst, Instruction::PreLoaded(mods) if !mods.is_empty()));

        assert!(
            has_non_empty_preloaded,
            "{fixture_name}: expected non-empty preLoaded instruction"
        );
    }
}

// ---------------------------------------------------------------------------
// apply instructions reference known kernel MFAs
// ---------------------------------------------------------------------------

#[test]
fn start_boot_apply_instructions_name_known_mfas() {
    let bytes = fixture("start.boot");
    let script = parse_bytes(&bytes).expect("start.boot must parse");

    let mfas: Vec<(&str, &str, usize)> = script
        .instructions
        .iter()
        .filter_map(|inst| match inst {
            Instruction::Apply(mfa) => {
                Some((mfa.module.as_str(), mfa.function.as_str(), mfa.args.len()))
            }
            _ => None,
        })
        .collect();
    // start.boot loads stdlib, boots kernel and stdlib, then runs the
    // `.erlang` file via `c:erlangrc/0`; no_dot_erlang.boot omits the last.
    assert_eq!(
        mfas,
        [
            ("application", "load", 1),
            ("application", "start_boot", 2),
            ("application", "start_boot", 2),
            ("c", "erlangrc", 0),
        ]
    );
}

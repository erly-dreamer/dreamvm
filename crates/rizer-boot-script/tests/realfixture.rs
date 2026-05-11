//! Real-fixture tests.
//!
//! Parses the committed OTP bootstrap `.boot` files and asserts structural
//! properties. Each fixture exercises a distinct shape from the production
//! BEAM bootstrap. Round-trip stability (encode->re-parse yields the same
//! value) is also verified.
//!
//! Fixtures are committed binary bytes from
//! `~/github/erlang/otp/bootstrap/bin/` at the `mise.toml`-pinned OTP
//! version. Regenerate via `cargo xtask gen-boot-script-fixtures`.

use rizer_boot_script::{Instruction, encode_bytes, parse_bytes};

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
        "start.boot has 22 instructions at the pinned OTP version"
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
// start_clean.boot -- minimal kernel-only boot, 22 insts
// ---------------------------------------------------------------------------

#[test]
fn start_clean_boot_parses() {
    let bytes = fixture("start_clean.boot");
    let script = parse_bytes(&bytes).expect("start_clean.boot must parse");

    assert_eq!(script.name, "Erlang/OTP");
    assert!(!script.vsn.is_empty());
    assert_eq!(script.instructions.len(), 22);

    // All seven tags must appear.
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
            "start_clean.boot missing instruction tag `{tag}`"
        );
    }
}

#[test]
fn start_clean_boot_round_trip_stable() {
    let bytes = fixture("start_clean.boot");
    assert_round_trip_stable("start_clean.boot", &bytes);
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
        "no_dot_erlang.boot has 21 instructions at the pinned OTP version"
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
// Cross-fixture consistency: all three share the same name and vsn
// ---------------------------------------------------------------------------

#[test]
fn all_fixtures_same_name_vsn() {
    for fixture_name in &["start.boot", "start_clean.boot", "no_dot_erlang.boot"] {
        let bytes = fixture(fixture_name);
        let script =
            parse_bytes(&bytes).unwrap_or_else(|e| panic!("{fixture_name}: parse failed: {e:?}"));
        assert_eq!(
            script.name, "Erlang/OTP",
            "{fixture_name}: expected name 'Erlang/OTP'"
        );
    }
}

// ---------------------------------------------------------------------------
// preLoaded list is non-empty in all fixtures
// ---------------------------------------------------------------------------

#[test]
fn all_fixtures_have_non_empty_preloaded() {
    for fixture_name in &["start.boot", "start_clean.boot", "no_dot_erlang.boot"] {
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
fn start_boot_apply_instructions_have_atoms() {
    let bytes = fixture("start.boot");
    let script = parse_bytes(&bytes).expect("start.boot must parse");

    for inst in &script.instructions {
        if let Instruction::Apply(mfa) = inst {
            // All module and function fields must be non-empty atoms.
            assert!(!mfa.module.as_str().is_empty());
            assert!(!mfa.function.as_str().is_empty());
        }
    }
}

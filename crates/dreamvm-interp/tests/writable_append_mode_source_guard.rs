//! Source boundary for checked versus compiler-proven private binary append.

use std::fs;
use std::path::Path;

#[test]
fn append_private_bit_reaches_the_single_term_mode_selector() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm workspace");
    let dispatch = fs::read_to_string(manifest.join("src/dispatch/binary.rs"))
        .expect("binary dispatch source");
    let term =
        fs::read_to_string(workspace.join("crates/dreamvm-term/src/term.rs")).expect("term source");
    let ir = fs::read_to_string(workspace.join("crates/dreamvm-ir/src/lib.rs"))
        .expect("typed IR source");

    let create = dispatch
        .split("fn create_bin_inner")
        .nth(1)
        .and_then(|suffix| suffix.split("fn charge_copy_reductions").next())
        .expect("one lexical create-bin implementation");
    assert_eq!(
        create.matches("first @ BsConstructSegment::Append").count(),
        1,
        "one leading append selector owns the opcode mode"
    );
    assert!(
        create.contains("value,\n            unit,\n            private,"),
        "the leading append must destructure the typed IR private bit"
    );
    assert_eq!(
        create.matches("let mode = if *private").count(),
        1,
        "one mode selector translates the typed IR bit"
    );

    let default_stage = create
        .split("#[cfg(not(feature = \"test-observability\"))]")
        .nth(1)
        .and_then(|suffix| suffix.split("let staged = match result").next())
        .expect("one default writable-append staging branch");
    assert_eq!(
        default_stage
            .matches("source.stage_writable_bitstring(sizing.bits as u64, mode)")
            .count(),
        1,
        "the default path stages one transactional writable append in the selected mode"
    );
    assert!(
        create.contains("WritableAppendMode::Private")
            && create.contains("WritableAppendMode::Checked"),
        "both typed opcode modes must reach writable-append staging"
    );

    let staged_charge = create
        .find("charge_copy_reductions(process, staged.copied_bits());")
        .expect("the irreversible staged copy is charged");
    let later_puts = create
        .find("for segment in rest")
        .expect("later construction segments remain explicit");
    let finish = create
        .find("staged.finish(&tail, tail_bits).term")
        .expect("the staged append has one finish boundary");
    assert!(
        staged_charge < later_puts && later_puts < finish,
        "the staged copy charge must precede later puts and final publication"
    );

    assert_eq!(
        ir.matches("private: bool,").count(),
        1,
        "the typed construction IR carries one private-append bit"
    );
    assert_eq!(
        term.matches("pub enum WritableAppendMode").count(),
        1,
        "Term exposes one doc-hidden opcode-mode vocabulary"
    );
    assert!(
        term.contains("mode == WritableAppendMode::Private && source_was_writable"),
        "only a compiler-created writable may take the no-floor private fallback"
    );
}

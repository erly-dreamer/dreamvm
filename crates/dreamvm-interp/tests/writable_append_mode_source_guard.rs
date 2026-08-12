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
        create.contains("*private,\n                first.seg() as usize,"),
        "the IR private bit and baked segment must survive accumulator extraction"
    );
    assert_eq!(
        create
            .matches("let append_mode = if append_private")
            .count(),
        1,
        "one mode selector translates the typed IR bit"
    );
    assert!(
        create.contains("WritableAppendMode::Private")
            && create.contains("WritableAppendMode::Checked")
            && create.contains("append_writable_bitstring(&tail, tail_bits, append_mode)"),
        "both opcode modes must reach the sole Term append seam"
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

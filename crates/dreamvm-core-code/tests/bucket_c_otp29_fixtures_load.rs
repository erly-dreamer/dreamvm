#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::path::{Path, PathBuf};

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_heap::{AllocCategory, Code};
use dreamvm_core_word::AtomTable;

fn bucket_c_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bucket_c")
}

#[test]
fn all_eight_bucket_c_otp29_beam_fixtures_load_cleanly_and_drop_to_zero_code_bytes() {
    let dir = bucket_c_fixture_dir();
    let manifest = std::fs::read_to_string(dir.join("otp29_oracle_manifest.json"))
        .expect("otp29_oracle_manifest.json must exist alongside .beam fixtures");
    assert!(
        manifest.contains("\"otp_release\": \"29\""),
        "manifest must record OTP 29 ground truth"
    );

    let fixtures = [
        ("bucket_c_map_collisions", 5),
        ("bucket_c_bitstring_bignum_cmp", 5),
        ("bucket_c_gc_vheap_hibernate", 5),
        ("bucket_c_alias_reply_priority", 5),
        ("bucket_c_signal_noproc_relink", 5),
        ("bucket_c_catch_y_scrub_gc", 3),
        ("bucket_c_bs_size_bounds", 4),
        ("bucket_c_jit_i61_and_effects", 5),
    ];

    let baseline_code = Code::live_bytes();
    {
        let atoms = AtomTable::with_bootstrap();
        let mut server = CodeServer::new();

        for (mod_name, min_exports) in fixtures {
            let beam_path = dir.join(format!("{mod_name}.beam"));
            let bytes = std::fs::read(&beam_path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", beam_path.display()));
            assert!(
                manifest.contains(mod_name),
                "manifest missing entry for {mod_name}"
            );

            let module = load_beam_module(&bytes, &atoms)
                .unwrap_or_else(|e| panic!("load_beam_module failed for {mod_name}.beam: {e:?}"));

            assert_eq!(atoms.resolve(module.name_atom).as_deref(), Some(mod_name));
            assert!(
                !module.insns.is_empty(),
                "{mod_name}.beam must lower to non-empty BytecodeStream"
            );
            assert!(
                module.exports.len() >= min_exports,
                "{mod_name}.beam expected >= {min_exports} exports, got {}",
                module.exports.len()
            );
            let run_all_atom = atoms.intern("run_all");
            assert!(
                module.exports.contains_key(&(run_all_atom, 0)),
                "{mod_name}.beam must export run_all/0"
            );

            server.register_module(module);
        }

        assert!(Code::live_bytes() > baseline_code);
    }

    assert_eq!(Code::live_bytes(), baseline_code);
}

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Cross-target offline `.o` AOT object emission tests (`feature = "aot-emit"`).
//!
//! Runs even when `feature = "jit"` is disabled (`0` `memmap2`, `0` `cranelift-native`),
//! verifying relocatable Mach-O and ELF object generation across `aarch64-apple-ios`,
//! `x86_64-apple-darwin`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-gnu`, and
//! `None` (host triple lookup).

use std::path::Path;
use std::process::Command;
use std::str::FromStr;
use std::time::Duration;

use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_code::{CodeModule, CodeServer, Insn};
use dreamvm_core_jit::aot_object_format::{
    Architecture, BinaryFormat, File, Object, ObjectSection, ObjectSymbol, SectionKind, SymbolScope,
};
use dreamvm_core_jit::{AotTargetTriple, compile_module_aot_object};
use dreamvm_core_word::{AtomTable, FrozenAtomBase};
use dreamvm_test_toolchain::output_bounded;

fn compile_erl_to_beam(dir: &Path, mod_name: &str, erl_src: &str) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let erl_path = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, erl_src).unwrap();
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let mut cmd = Command::new(erlc);
    cmd.args(["-o", dir.to_str().unwrap(), erl_path.to_str().unwrap()])
        .env("ERL_CRASH_DUMP", "/dev/null");
    let out = output_bounded(&mut cmd, Duration::from_secs(20));
    assert!(
        out.status.success(),
        "erlc failed on {mod_name}.erl: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.join(format!("{mod_name}.beam"))).unwrap()
}

#[test]
fn aot_emit_cross_target_macho_and_elf_objects_have_aligned_symbols_and_zero_undefined_imports() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let erl_src = r#"-module(cross_isa_aot_mod).
-export([run_all/1, fib_acc/3, float_dot/4, map_sum/1]).

run_all(N) when is_integer(N), N > 0 ->
    A = fib_acc(N, 0, 1),
    B = trunc(float_dot(0, N, 0.0, 0.5)),
    M = #{alpha => A, beta => B, gamma => 7},
    map_sum(M).

fib_acc(0, A, _B) -> A;
fib_acc(N, A, B) when is_integer(N), N > 0 ->
    fib_acc(N - 1, B, A + B).

float_dot(I, Limit, Acc, Scale) when is_integer(I), is_integer(Limit), I < Limit ->
    float_dot(I + 1, Limit, Acc + float(I) * Scale, Scale);
float_dot(_I, _Limit, Acc, _Scale) ->
    Acc.

map_sum(#{alpha := X, beta := Y, gamma := Z} = M) ->
    X + Y + Z + map_size(M).
"#;

    let beam_bytes = compile_erl_to_beam(tmp.path(), "cross_isa_aot_mod", erl_src);

    let frozen_base = std::sync::Arc::new(
        FrozenAtomBase::from_beam_iff_slices([beam_bytes.as_slice()])
            .expect("FrozenAtomBase from .beam slice"),
    );
    let atoms = AtomTable::with_frozen_base(std::sync::Arc::clone(&frozen_base));
    let mut server = CodeServer::new();
    let loaded = load_beam_module(&beam_bytes, &atoms).expect("load .beam against frozen atoms");
    let mod_atom = loaded.name_atom;
    let _ = server.register_module(loaded);
    let mod_id = server.active_id_of(mod_atom).expect("active mod_id");
    let _ = server.global_literals();
    let code_mod = server.get_by_id(mod_id).expect("registered CodeModule");

    let targets = [
        (
            "aarch64-apple-ios",
            BinaryFormat::MachO,
            Architecture::Aarch64,
        ),
        (
            "x86_64-apple-darwin",
            BinaryFormat::MachO,
            Architecture::X86_64,
        ),
        (
            "x86_64-unknown-linux-musl",
            BinaryFormat::Elf,
            Architecture::X86_64,
        ),
        (
            "aarch64-unknown-linux-gnu",
            BinaryFormat::Elf,
            Architecture::Aarch64,
        ),
    ];

    for (triple_str, expected_fmt, expected_arch) in targets {
        let triple = AotTargetTriple::from_str(triple_str).expect("valid target triple");
        let compiled = compile_module_aot_object(code_mod, &frozen_base, Some(triple))
            .unwrap_or_else(|e| panic!("cross-target AOT emit failed for {triple_str}: {e}"));

        assert!(
            !compiled.object_bytes.is_empty(),
            "{triple_str}: object bytes must be non-empty"
        );
        assert_eq!(compiled.meta.module_name, "cross_isa_aot_mod");
        assert_eq!(compiled.meta.aot_key, code_mod.aot_key());
        assert!(
            compiled.inline_fast_ops > 0,
            "{triple_str}: expected inline fast ops > 0"
        );

        let obj = File::parse(&*compiled.object_bytes)
            .unwrap_or_else(|e| panic!("{triple_str}: failed to parse emitted .o bytes: {e}"));
        assert_eq!(
            obj.format(),
            expected_fmt,
            "{triple_str}: unexpected binary format"
        );
        assert_eq!(
            obj.architecture(),
            expected_arch,
            "{triple_str}: unexpected architecture"
        );

        let text_sec = obj
            .sections()
            .find(|s| s.kind() == SectionKind::Text)
            .unwrap_or_else(|| panic!("{triple_str}: missing Text section"));
        assert!(
            text_sec.size() > 0,
            "{triple_str}: Text section must have non-zero size"
        );
        assert!(
            text_sec.align() >= 16,
            "{triple_str}: Text section alignment ({}) must be >= 16",
            text_sec.align()
        );

        let normalize_sym = |raw: &str| raw.strip_prefix('_').unwrap_or(raw).to_owned();
        let mut defined_globals = std::collections::HashMap::new();
        for sym in obj.symbols() {
            if let Ok(name) = sym.name()
                && !name.is_empty()
            {
                assert!(
                    !sym.is_undefined(),
                    "{triple_str}: unexpected undefined external symbol `{name}` in AOT object"
                );
                if sym.is_definition() && sym.scope() == SymbolScope::Dynamic {
                    defined_globals.insert(normalize_sym(name), sym.address());
                }
            }
        }

        let entry_addr = defined_globals
            .get(&compiled.meta.entry_symbol)
            .copied()
            .unwrap_or_else(|| {
                panic!(
                    "{triple_str}: missing exported entry symbol `{}` (have {defined_globals:?})",
                    compiled.meta.entry_symbol
                )
            });
        assert_eq!(
            entry_addr % 16,
            0,
            "{triple_str}: entry symbol address {entry_addr:#x} must be 16-byte aligned"
        );

        let mut fast_count = 0usize;
        for fast_sym in compiled.meta.func_fast_symbols.iter().flatten() {
            let addr = defined_globals
                .get(fast_sym)
                .copied()
                .unwrap_or_else(|| panic!("{triple_str}: missing fast symbol `{fast_sym}`"));
            assert_eq!(
                addr % 16,
                0,
                "{triple_str}: fast symbol `{fast_sym}` address {addr:#x} must be 16-byte aligned"
            );
            fast_count += 1;
        }
        assert!(
            fast_count >= 3,
            "{triple_str}: expected >= 3 user functions to export fast symbols, got {fast_count}"
        );
    }

    // Also verify `target_triple = None` succeeds (exercises `Triple::host()` lookup when `jit` is off).
    let host_compiled = compile_module_aot_object(code_mod, &frozen_base, None)
        .expect("host triple AOT emit must succeed");
    let host_obj = File::parse(&*host_compiled.object_bytes).expect("valid host .o");
    assert!(
        host_obj.sections().any(|s| s.kind() == SectionKind::Text),
        "host .o must contain a Text section"
    );
}

/// The loader rewrites `lists:reverse/2`'s stub to reach the native function this
/// test links. An executable that does not link it keeps the stub's Erlang body,
/// so the object compiled here must not bind there.
#[test]
fn an_aot_object_binds_only_where_the_loader_made_the_same_nif_stub_rewrites() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let beam_bytes = compile_erl_to_beam(
        tmp.path(),
        "lists",
        "-module(lists).\n-export([reverse/2, run/0]).\n\
         reverse(_List, _Tail) -> erlang:nif_error(undef).\n\
         run() -> reverse([1], []).\n",
    );
    let frozen = std::sync::Arc::new(
        FrozenAtomBase::from_beam_iff_slices([beam_bytes.as_slice()])
            .expect("FrozenAtomBase from .beam slice"),
    );
    let atoms = AtomTable::with_frozen_base(std::sync::Arc::clone(&frozen));
    let mut server = CodeServer::new();
    let loaded = load_beam_module(&beam_bytes, &atoms).expect("load .beam");
    assert_eq!(
        loaded.nif_stub_entries.len(),
        1,
        "reverse/2 reaches its BIF"
    );
    let mut lacking = load_beam_module(&beam_bytes, &atoms).expect("load .beam");
    lacking.unpatch_unlinked_nif_stubs(|_, _| false);

    let mod_atom = loaded.name_atom;
    let _ = server.register_module(loaded);
    let _ = server.global_literals();
    let code_mod = server
        .get_by_id(server.active_id_of(mod_atom).expect("active mod_id"))
        .expect("registered CodeModule");
    let compiled = compile_module_aot_object(code_mod, &frozen, None).expect("AOT emit");
    assert_eq!(compiled.meta.aot_key, code_mod.aot_key());
    assert_ne!(compiled.meta.aot_key, code_mod.raw_sha256);
    assert_eq!(lacking.aot_key(), lacking.raw_sha256);
    assert_ne!(lacking.aot_key(), compiled.meta.aot_key);
}

/// Every emitted call into the runtime counts as a helper callout, the scalar `phash2` calls
/// included.
#[test]
fn each_inline_phash2_call_counts_as_a_helper_callout() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let helper_callouts = |name: &str, body: &str| -> usize {
        let beam = compile_erl_to_beam(
            tmp.path(),
            name,
            &format!("-module({name}).\n-export([f/1]).\nf(X) -> {body}.\n"),
        );
        let frozen = std::sync::Arc::new(
            FrozenAtomBase::from_beam_iff_slices([beam.as_slice()]).expect("frozen atoms"),
        );
        let atoms = AtomTable::with_frozen_base(std::sync::Arc::clone(&frozen));
        let mut server = CodeServer::new();
        let loaded = load_beam_module(&beam, &atoms).expect("load .beam");
        let mod_atom = loaded.name_atom;
        let _ = server.register_module(loaded);
        let _ = server.global_literals();
        let code_mod = server
            .get_by_id(server.active_id_of(mod_atom).expect("active mod_id"))
            .expect("registered CodeModule");
        compile_module_aot_object(code_mod, &frozen, None)
            .expect("AOT emit")
            .helper_callouts_emitted
    };
    let without = helper_callouts("phash2_absent", "X");
    let with = helper_callouts("phash2_present", "erlang:phash2(X)");
    assert_eq!(with, without + 1);
}

#[test]
fn aot_rejects_big_endian_aarch64() {
    let module = CodeModule::new(1, &[Insn::ret(0)], [], &[], 0);
    let triple = AotTargetTriple::from_str("aarch64_be-unknown-linux-gnu").expect("valid triple");
    let err = compile_module_aot_object(&module, FrozenAtomBase::bootstrap(), Some(triple))
        .expect_err("rejected");
    assert!(
        err.to_string()
            .contains("unsupported AOT target architecture"),
        "{err}"
    );
}

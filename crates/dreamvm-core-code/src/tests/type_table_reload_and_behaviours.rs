#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Type table, reload, and behaviour verification:
//! 1. 4-language `CodeModule::type_table` (`ModuleTypeTable`) distillation across real OTP 29
//!    Erlang (`-spec` + `"Type"` chunk), Elixir `1.20.5` (`@spec` + `defstruct` closed `FlatMap`
//!    `StructShapeHint`), Gleam `1.19.2` (`.cache` `ModuleInterface` ADTs + cross-module refs),
//!    and ancillary `"DrmT"` (`DreamType` v1) chunks (`beamfile_module_md5` invariant).
//! 2. `snapshot_codec` module-metadata round-trip (`encode_module_meta` /
//!    `decode_module_meta`): restoring a module from active instructions keeps
//!    the distilled Erlang and Elixir type rows, and dropping the server
//!    returns `OriginAlloc<Code>` live bytes to their baseline.
//! 3. Cross-module hot-reload signature verification (`strict_reload_types = false` warning +
//!    `ExportIC` invalidation vs `strict_reload_types = true` `CodeLoadError::IncompatibleSignature`
//!    rejection leaving active v1 intact).
//! 4. Load-time narrow `-callback` / `@callback` behaviour verification via
//!    `erly_syntax::behaviours`, timed as the minimum of 20 warm observations
//!    on one valid fixture (budget asserted at 50 µs in release builds,
//!    500 µs with debug assertions).

use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::beam_loader::{
    beamfile_module_md5, load_beam_module, load_beam_module_with_gleam_cache,
};
use crate::snapshot_codec::{decode_module_meta, encode_module_meta};
use crate::type_table::{
    DrmtFunctionEntry, DrmtImportEntry, DrmtTypeDesc, IntBounds, NO_STRUCT_SHAPE, TypeSourceFlags,
    TypeTagBits, UNTYPED_SIG_FINGERPRINT, append_drmt_chunk, encode_drmt_v1,
    validate_module_behaviours,
};
use crate::{CodeLoadError, CodeServer};
use dreamvm_core_heap::{AllocCategory, Code};
use dreamvm_core_word::{AtomTable, RawWord};
use dreamvm_test_toolchain::{ElixirInstallation, OtpInstallation, output_bounded};

static SERIAL_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn five_clause_spec_preview_marks_omitted_alternatives() {
    let tmp = tempfile::tempdir().unwrap();
    let atoms = AtomTable::with_bootstrap();
    let beam = compile_erl(
        tmp.path(),
        "five_clause_preview",
        "-module(five_clause_preview).\n-export([f/1]).\n\
         -spec f(1) -> a; (2) -> b; (3) -> c; (4) -> d; (5) -> e.\n\
         f(_) -> e.\n",
        &["+debug_info"],
    );
    let module = load_beam_module(&beam, &atoms).unwrap();
    let f = module
        .type_table
        .find_function(atoms.intern("f"), 1)
        .expect("the spec distills f/1");
    let arg = module
        .type_table
        .arg_type_string(f, 0)
        .expect("the per-argument preview keeps four alternatives");
    let compact = module
        .type_table
        .compact_sig_for(f)
        .expect("the compact signature exists");
    assert!(
        arg.ends_with(" | ..."),
        "the per-argument preview must mark omitted alternatives: {arg}"
    );
    // The compact signature's tail is the return preview, so ending in the
    // marker asserts the return side independently of the argument side.
    assert!(
        compact.ends_with(" | ..."),
        "the return preview must mark omitted alternatives: {compact}"
    );
}

/// One external compiler invocation (`erlc`, `elixirc`, `gleam compile-package`)
/// is a seconds-scale operation on real input; the bound only turns a hung
/// compiler into a killed process group. A test's per-call bounds stay below
/// the nextest cap, so a wedge still reports the leg that stopped.
const COMPILE_BOUND: Duration = Duration::from_secs(8);

#[test]
fn verified_attribute_survives_unpublished_literal_relocation() {
    let dir = tempfile::tempdir().unwrap();
    let beam = compile_erl(
        dir.path(),
        "verified_attr_fixture",
        "-module(verified_attr_fixture).\n-export([f/0]).\n\
         -dreamvm_spec_verified(true).\nf() -> ok.\n",
        &["+no_debug_info"],
    );
    let atoms = AtomTable::with_bootstrap();
    let module = load_beam_module(&beam, &atoms).unwrap();
    assert!(module.is_spec_verified(Some(&atoms)));

    let mut server = CodeServer::new();
    let loaded = server.register_module(module);
    assert!(loaded.attributes_lit.ptr_index() >= loaded.literal_pool.len());
    assert!(loaded.is_spec_verified(Some(&atoms)));
    assert!(loaded.clone_with_fresh_ics().is_spec_verified(Some(&atoms)));
}

fn compile_erl(dir: &Path, mod_name: &str, src: &str, extra_args: &[&str]) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let erl_path = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, src).unwrap();
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    let erlc = otp.executable("erlc").expect("erlc");
    let out = output_bounded(
        Command::new(erlc)
            .args(extra_args)
            .arg("-o")
            .arg(dir)
            .arg(&erl_path)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .stdin(std::process::Stdio::null()),
        COMPILE_BOUND,
    );
    assert!(
        out.status.success(),
        "erlc failed on {mod_name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.join(format!("{mod_name}.beam"))).unwrap()
}

fn compile_elixir(dir: &Path, file_stem: &str, beam_mod_name: &str, src: &str) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let ex_path = dir.join(format!("{file_stem}.ex"));
    std::fs::write(&ex_path, src).unwrap();
    // Discovery checks the installation's shape, not its exact version; the
    // version pin comes from the surrounding mise bootstrap.
    let ex = ElixirInstallation::discover().expect("Elixir installation for compilation");
    let elixirc = ex.executable("elixirc").expect("elixirc executable");
    let out = output_bounded(
        Command::new(elixirc)
            .arg("--ignore-module-conflict")
            .arg("-o")
            .arg(dir)
            .arg(&ex_path)
            .env("ERL_CRASH_DUMP", "/dev/null")
            .stdin(std::process::Stdio::null()),
        COMPILE_BOUND,
    );
    assert!(
        out.status.success(),
        "elixirc failed on {file_stem}.ex: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read(dir.join(format!("{beam_mod_name}.beam"))).unwrap()
}

fn compile_gleam_pkg(
    base_dir: &Path,
    pkg_name: &str,
    files: &[(&str, &str)],
    lib_dir: &Path,
) -> std::path::PathBuf {
    let pkg_dir = base_dir.join(format!("pkg_{pkg_name}"));
    let src_dir = pkg_dir.join("src");
    let out_dir = base_dir.join(format!("out_{pkg_name}"));
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::create_dir_all(lib_dir).unwrap();
    std::fs::write(
        pkg_dir.join("gleam.toml"),
        format!("name = \"{pkg_name}\"\nversion = \"0.1.0\"\n"),
    )
    .unwrap();
    for &(rel_path, code) in files {
        let full = src_dir.join(rel_path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, code).unwrap();
    }
    let gleam = dreamvm_test_toolchain::gleam_executable().expect("gleam executable");
    let out = output_bounded(
        Command::new(gleam)
            .args(["compile-package", "--target", "erlang", "--package"])
            .arg(&pkg_dir)
            .arg("--out")
            .arg(&out_dir)
            .arg("--lib")
            .arg(lib_dir)
            .stdin(std::process::Stdio::null()),
        COMPILE_BOUND,
    );
    assert!(
        out.status.success(),
        "gleam compile-package failed on {pkg_name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out_dir
}

#[test]
fn four_language_type_table_distillation_drmt_md5_and_snapshot_roundtrip() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let baseline_code = Code::live_bytes();
    {
        let tmp = tempfile::tempdir().unwrap();
        let atoms = AtomTable::with_bootstrap();

        // 1. Erlang (`erlc +debug_info`): `-spec` + `-type` + polymorphic De Bruijn alpha-equivalence.
        let erl_a = compile_erl(
            tmp.path(),
            "tt_erl_alpha",
            r#"-module(tt_erl_alpha).
-export([scale_loop/3, id_poly/1]).
-type step_count() :: 0..100000.
-spec scale_loop(step_count(), float(), float()) -> float().
scale_loop(0, Acc, _Step) -> Acc;
scale_loop(N, Acc, Step) -> scale_loop(N - 1, Acc + Step, Step).

-spec id_poly(Alpha) -> {ok, Alpha}.
id_poly(X) -> {ok, X}.
"#,
            &["+debug_info"],
        );
        let erl_b = compile_erl(
            tmp.path(),
            "tt_erl_beta",
            r#"-module(tt_erl_beta).
-export([scale_loop/3, id_poly/1]).
-spec scale_loop(0..100000, float(), float()) -> float().
scale_loop(0, Acc, _Step) -> Acc;
scale_loop(N, Acc, Step) -> scale_loop(N - 1, Acc + Step, Step).

-spec id_poly(Beta) -> {ok, Beta}.
id_poly(Y) -> {ok, Y}.
"#,
            &["+debug_info"],
        );

        let mod_a = load_beam_module(&erl_a, &atoms).unwrap();
        let mod_b = load_beam_module(&erl_b, &atoms).unwrap();
        let scale_atom = atoms.intern("scale_loop");
        let id_atom = atoms.intern("id_poly");

        let fa = mod_a.type_table.find_function(scale_atom, 3).unwrap();
        let fb = mod_b.type_table.find_function(scale_atom, 3).unwrap();
        assert!(fa.source.contains(TypeSourceFlags::ERLANG_SPEC));
        assert_ne!(fa.sig_fingerprint, UNTYPED_SIG_FINGERPRINT);
        // Expanded `-type step_count() :: 0..100000` normalizes to the exact same fingerprint!
        assert_eq!(fa.sig_fingerprint, fb.sig_fingerprint);

        let params_a = mod_a.type_table.params_of(fa);
        assert_eq!(params_a[0].tags, TypeTagBits::SMALL_I61);
        assert_eq!(params_a[0].bounds, IntBounds::bounded(0, 100_000));
        assert_eq!(params_a[1].tags, TypeTagBits::FINITE_FLOAT);
        assert_eq!(params_a[2].tags, TypeTagBits::FINITE_FLOAT);
        assert_eq!(fa.ret.tags, TypeTagBits::FINITE_FLOAT);

        // Alpha-renamed type variables (`Alpha` vs `Beta`) produce identical De Bruijn fingerprints!
        let poly_a = mod_a.type_table.find_function(id_atom, 1).unwrap();
        let poly_b = mod_b.type_table.find_function(id_atom, 1).unwrap();
        assert_eq!(poly_a.sig_fingerprint, poly_b.sig_fingerprint);

        // 2. Elixir `1.20.5` (`:elixir_v1` `Dbgi`): `@spec` + `defstruct` closed `StructShapeHint`.
        let ex_bytes = compile_elixir(
            tmp.path(),
            "order_book",
            "Elixir.OrderBook.Quote",
            r#"defmodule OrderBook.Quote do
  defstruct [:symbol, :bid, :ask, :lots]

  @type t :: %__MODULE__{
          symbol: atom(),
          bid: float(),
          ask: float(),
          lots: non_neg_integer()
        }

  @spec spread(t(), non_neg_integer()) :: float()
  def spread(q, scale) do
    _fmt = &String.upcase/1
    (q.ask - q.bid) * scale
  end
end
"#,
        );
        let mod_ex = load_beam_module(&ex_bytes, &atoms).unwrap();
        assert!(!mod_ex.type_table.struct_shapes.is_empty());
        let spread_fn = mod_ex
            .type_table
            .find_function(atoms.intern("spread"), 2)
            .expect("Elixir @spec spread/2 distilled");
        assert!(spread_fn.source.contains(TypeSourceFlags::ELIXIR_SPEC));
        let spread_params = mod_ex.type_table.params_of(spread_fn);
        assert_eq!(spread_params[0].tags, TypeTagBits::FLAT_MAP);
        assert_ne!(spread_params[0].struct_shape_idx, NO_STRUCT_SHAPE);
        let sh = &mod_ex.type_table.struct_shapes[spread_params[0].struct_shape_idx as usize];
        // `__struct__`, `ask`, `bid`, `lots`, `symbol` = 5 sorted atom keys, interned in `SPACE_LITERAL`.
        assert_eq!(sh.sorted_key_atoms.len(), 5);
        let key_names: Vec<String> = sh
            .sorted_key_atoms
            .iter()
            .map(|&atom| atoms.resolve(atom).expect("struct key atom is interned"))
            .collect();
        assert_eq!(
            key_names,
            ["__struct__", "ask", "bid", "lots", "symbol"],
            "the shape must name the defstruct's fields in stored order"
        );
        assert!((sh.root_lit_idx as usize) < mod_ex.root_literals.len());
        assert_eq!(
            relocated_key_tuple_names(
                &mod_ex.literal_pool,
                &atoms,
                mod_ex.root_literals[sh.root_lit_idx as usize],
            ),
            ["__struct__", "ask", "bid", "lots", "symbol"],
            "the relocated root literal must be the defstruct key tuple"
        );
        assert_eq!(spread_params[1].bounds.lower(), Some(0));
        assert_eq!(spread_fn.ret.tags, TypeTagBits::FINITE_FLOAT);

        // 3. Gleam `1.19.2` (`.cache` `ModuleInterface` + cross-module `references`):
        let gleam_lib = tmp.path().join("gleam_lib");
        let dep_out = compile_gleam_pkg(
            tmp.path(),
            "gdep",
            &[(
                "gdep.gleam",
                r#"pub fn combine(n: Int, x: Float, y: Float) -> Float {
  case n {
    0 -> x
    _ -> x +. y
  }
}
"#,
            )],
            &gleam_lib,
        );
        // Expose `gdep` in `gleam_lib/gdep` for `gmain`.
        let gdep_link = gleam_lib.join("gdep");
        std::fs::create_dir_all(gdep_link.join("_gleam_artefacts")).unwrap();
        std::fs::create_dir_all(gdep_link.join("ebin")).unwrap();
        std::fs::copy(
            dep_out.join("_gleam_artefacts/gdep.cache"),
            gdep_link.join("_gleam_artefacts/gdep.cache"),
        )
        .unwrap();
        std::fs::copy(
            dep_out.join("ebin/gdep.beam"),
            gdep_link.join("ebin/gdep.beam"),
        )
        .unwrap();

        let main_out = compile_gleam_pkg(
            tmp.path(),
            "gmain",
            &[(
                "gmain.gleam",
                r#"import gdep

pub type Frame {
  Header(Int, Int, Int)
  Heartbeat
}

pub fn run_frame(f: Frame, a: Float, b: Float) -> Float {
  case f {
    Header(n, _, _) -> gdep.combine(n, a, b)
    Heartbeat -> 0.0
  }
}
"#,
            )],
            &gleam_lib,
        );
        let gdep_beam = std::fs::read(dep_out.join("ebin/gdep.beam")).unwrap();
        let gdep_cache = std::fs::read(dep_out.join("_gleam_artefacts/gdep.cache")).unwrap();
        let gmain_beam = std::fs::read(main_out.join("ebin/gmain.beam")).unwrap();
        let gmain_cache = std::fs::read(main_out.join("_gleam_artefacts/gmain.cache")).unwrap();

        let mod_gdep = load_beam_module_with_gleam_cache(&gdep_beam, &gdep_cache, &atoms).unwrap();
        let mut mod_gmain = load_beam_module(&gmain_beam, &atoms).unwrap();
        mod_gmain
            .attach_gleam_cache_with_deps(&gmain_cache, &[&gdep_cache], &atoms)
            .unwrap();

        let g_combine = mod_gdep
            .type_table
            .find_function(atoms.intern("combine"), 3)
            .unwrap();
        assert!(g_combine.source.contains(TypeSourceFlags::GLEAM_CACHE));
        assert_eq!(
            mod_gdep.type_table.params_of(g_combine)[0].tags,
            TypeTagBits::INTEGER
        );
        assert_eq!(
            mod_gdep.type_table.params_of(g_combine)[1].tags,
            TypeTagBits::FINITE_FLOAT
        );
        assert_eq!(g_combine.ret.tags, TypeTagBits::FINITE_FLOAT);

        // Cross-language structural fingerprint parity: Erlang `-spec combine(integer(), float(), float()) -> float()`
        // hashes to the EXACT SAME 64-bit `sig_fingerprint` as Gleam `fn combine(Int, Float, Float) -> Float`!
        let erl_equiv = compile_erl(
            tmp.path(),
            "tt_gleam_equiv",
            r#"-module(tt_gleam_equiv).
-export([combine/3]).
-spec combine(integer(), float(), float()) -> float().
combine(_N, X, Y) -> X + Y.
"#,
            &["+debug_info"],
        );
        let mod_equiv = load_beam_module(&erl_equiv, &atoms).unwrap();
        let erl_combine = mod_equiv
            .type_table
            .find_function(atoms.intern("combine"), 3)
            .unwrap();
        assert_eq!(g_combine.sig_fingerprint, erl_combine.sig_fingerprint);

        // `gmain` resolved `gdep.combine/3` into `typed_imports`!
        assert!(mod_gmain.type_table.typed_imports.iter().any(|imp| {
            imp.mod_atom == atoms.intern("gdep")
                && imp.fun_atom == atoms.intern("combine")
                && imp.arity == 3
                && imp.sig_fingerprint == g_combine.sig_fingerprint
        }));

        // 4. Ancillary `"DrmT"` (`DreamType` v1) chunk + `beamfile_module_md5` invariance!
        let stripped_erl = compile_erl(
            tmp.path(),
            "tt_drmt_mod",
            r#"-module(tt_drmt_mod).
-export([pkt_len/2]).
pkt_len(Tup, Bin) -> tuple_size(Tup) + byte_size(Bin).
"#,
            &["+no_debug_info"],
        );
        // DREAM's `beamfile_module_md5` must ignore the ancillary chunk; OTP's
        // checksum is formed from its selected chunks (beam_bif_load.c), which
        // is the design reference this local invariance mirrors.
        let md5_before = beamfile_module_md5(&stripped_erl).unwrap();
        let drmt_payload = encode_drmt_v1(
            &[DrmtFunctionEntry {
                name: "pkt_len".to_owned(),
                arity: 2,
                params: vec![DrmtTypeDesc::Tuple(3), DrmtTypeDesc::Binary],
                ret: DrmtTypeDesc::IntRange(0, 1_000_000),
            }],
            &[DrmtImportEntry {
                module: "gdep".to_owned(),
                name: "combine".to_owned(),
                arity: 3,
                params: vec![DrmtTypeDesc::Int, DrmtTypeDesc::Float, DrmtTypeDesc::Float],
                ret: DrmtTypeDesc::Float,
            }],
            &[(
                "caramel_rec".to_owned(),
                vec!["x".to_owned(), "y".to_owned()],
            )],
        );
        let with_drmt = append_drmt_chunk(&stripped_erl, &drmt_payload).unwrap();
        let md5_after = beamfile_module_md5(&with_drmt).unwrap();
        assert_eq!(
            md5_before, md5_after,
            "ancillary DrmT chunk must never alter beamfile_module_md5"
        );
        let mod_drmt = load_beam_module(&with_drmt, &atoms).unwrap();
        let pkt_fn = mod_drmt
            .type_table
            .find_function(atoms.intern("pkt_len"), 2)
            .unwrap();
        assert!(pkt_fn.source.contains(TypeSourceFlags::DRMT_CHUNK));
        let pkt_params = mod_drmt.type_table.params_of(pkt_fn);
        assert_eq!(pkt_params[0].tags, TypeTagBits::TUPLE);
        assert_eq!(pkt_params[0].min_tuple_arity, 3);
        assert!(pkt_params[0].exact_tuple_arity);
        assert_eq!(pkt_params[1].tags, TypeTagBits::BINARY);

        // Corrupted `DrmT` bytes do not fail module load.
        let corrupted_drmt = append_drmt_chunk(&stripped_erl, &[131, 99, 0, 1, 2]).unwrap();
        assert!(load_beam_module(&corrupted_drmt, &atoms).is_ok());

        // Malformed compressed `Dbgi` claiming 31 MiB uncompressed with invalid zlib bytes
        // loads cleanly, without OOM, and distills no functions.
        let mut fake_dbgi_beam = stripped_erl.clone();
        let bad_dbgi_payload: [u8; 12] = [
            131, 80, 0x01, 0xEF, 0xFF, 0xFF, 0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x01,
        ];
        fake_dbgi_beam.extend_from_slice(b"Dbgi");
        fake_dbgi_beam.extend_from_slice(&(bad_dbgi_payload.len() as u32).to_be_bytes());
        fake_dbgi_beam.extend_from_slice(&bad_dbgi_payload);
        let form_size = (fake_dbgi_beam.len() - 8) as u32;
        fake_dbgi_beam[4..8].copy_from_slice(&form_size.to_be_bytes());
        let m_bad_dbgi = load_beam_module(&fake_dbgi_beam, &atoms).unwrap();
        assert!(m_bad_dbgi.type_table.functions.is_empty());

        // 5. `snapshot_codec` (`encode_module_meta` / `decode_module_meta`) round-trip preserves `type_table`!
        let mut cs = CodeServer::new();
        cs.register_module(mod_a);
        cs.register_module(mod_ex);
        cs.register_module(mod_drmt);
        let lit_snap = cs.global_literals();

        let active_a = cs.get_active(atoms.intern("tt_erl_alpha")).unwrap();
        let meta_a = encode_module_meta(active_a);
        let re_a = decode_module_meta(active_a.insns.clone(), &meta_a, lit_snap.clone()).unwrap();
        let re_scale = re_a.type_table.find_function(scale_atom, 3).unwrap();
        assert_eq!(re_scale.sig_fingerprint, fb.sig_fingerprint);
        assert_eq!(
            re_a.type_table.params_of(re_scale)[0].bounds,
            IntBounds::bounded(0, 100_000)
        );

        let active_ex = cs
            .get_active(atoms.intern("Elixir.OrderBook.Quote"))
            .unwrap();
        let meta_ex = encode_module_meta(active_ex);
        let re_ex = decode_module_meta(active_ex.insns.clone(), &meta_ex, lit_snap).unwrap();
        assert_eq!(re_ex.type_table.struct_shapes.len(), 1);
    }
    assert_eq!(
        Code::live_bytes(),
        baseline_code,
        "OriginAlloc<Code> must return to exact baseline after dropping CodeServer & modules"
    );
}

#[test]
fn strict_reload_types_warns_and_clears_export_ic_by_default_and_rejects_when_strict() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let atoms = AtomTable::with_bootstrap();

    let callee_v1 = compile_erl(
        tmp.path(),
        "reload_callee",
        r#"-module(reload_callee).
-export([compute/1]).
-spec compute(integer()) -> integer().
compute(N) -> N * 2.
"#,
        &["+debug_info"],
    );
    let caller_v1 = compile_erl(
        tmp.path(),
        "reload_caller",
        r#"-module(reload_caller).
-export([entry/1]).
-spec entry(integer()) -> integer().
entry(X) -> reload_callee:compute(X) + 1.
"#,
        &["+debug_info"],
    );
    let callee_bad_v2 = compile_erl(
        tmp.path(),
        "reload_callee",
        r#"-module(reload_callee).
-export([compute/1]).
-spec compute(binary()) -> binary().
compute(Bin) -> Bin.
"#,
        &["+debug_info"],
    );
    let callee_good_v3 = compile_erl(
        tmp.path(),
        "reload_callee",
        r#"-module(reload_callee).
-export([compute/1]).
-spec compute(integer()) -> integer().
compute(N) -> N * 3 + 1.
"#,
        &["+debug_info"],
    );

    let mut server = CodeServer::new();
    let m_callee_v1 = load_beam_module(&callee_v1, &atoms).unwrap();
    let m_caller_v1 = load_beam_module(&caller_v1, &atoms).unwrap();
    server.register_module(m_callee_v1);
    server.register_module(m_caller_v1);

    let callee_atom = atoms.intern("reload_callee");
    let caller_atom = atoms.intern("reload_caller");
    let compute_atom = atoms.intern("compute");

    // Seed `ExportIC` on `reload_caller -> reload_callee:compute/1` to verify invalidation!
    let epoch_before = server.module_epoch_of(callee_atom);
    {
        let caller_mod = server.get_active(caller_atom).unwrap();
        let ec = caller_mod
            .ext_calls
            .iter()
            .find(|e| e.mod_atom == callee_atom && e.fun_atom == compute_atom)
            .expect("ext_call to reload_callee:compute/1");
        let ic = &caller_mod.export_ics[ec.export_ic_idx as usize];
        let (target, pc) = server.resolve_export(callee_atom, compute_atom, 1).unwrap();
        ic.populate_with_rx(epoch_before, target, pc, 0x1234_5670);
    }

    server.set_strict_reload_types(true);
    server.set_line_breakpoint(callee_atom, 4, true);
    server.mark_on_load_failed(callee_atom);
    server.make_export_stub(callee_atom, compute_atom, 2);
    let refused = server.stage_on_load(
        load_beam_module(&callee_bad_v2, &atoms).unwrap(),
        dreamvm_core_word::RawWord::nil(),
    );
    assert!(matches!(
        refused,
        Err(CodeLoadError::IncompatibleSignature(_))
    ));
    assert_eq!(server.module_epoch_of(callee_atom), epoch_before);
    assert!(server.line_breakpoint_armed(callee_atom, 4));
    assert!(server.on_load_failed(callee_atom));
    // One refused module leaves the whole batch as it was.
    server.set_line_breakpoint(caller_atom, 4, true);
    let batch = [&caller_v1, &callee_bad_v2].map(|bytes| load_beam_module(bytes, &atoms).unwrap());
    assert!(matches!(
        server.load_together(batch.into()),
        Err(CodeLoadError::IncompatibleSignature(_))
    ));
    assert!(server.line_breakpoint_armed(caller_atom, 4));
    assert!(server.line_breakpoint_armed(callee_atom, 4));
    assert_eq!(server.old_id_of(caller_atom), None);
    assert_eq!(server.module_epoch_of(callee_atom), epoch_before);
    assert!(!server.export_entry_active(callee_atom, compute_atom, 2));
    assert!(server.reload_signature_warnings().is_empty());

    // 1. Strict mode (`strict_reload_types = true`): first stage a compatible reload so BOTH `curr`
    // and `old` are occupied, then verify an incompatible v2 is REJECTED BEFORE purging `old`!
    let orig_v1_id = server.active_id_of(callee_atom).unwrap();
    let m_compat_v1b = load_beam_module(&callee_good_v3, &atoms).unwrap();
    server.try_register_module(m_compat_v1b).unwrap();
    let active_v1_id = server.active_id_of(callee_atom).unwrap();
    assert_eq!(server.old_id_of(callee_atom), Some(orig_v1_id));

    let m_bad_v2 = load_beam_module(&callee_bad_v2, &atoms).unwrap();
    let Err(err) = server.try_register_module(m_bad_v2) else {
        panic!("strict_reload_types must reject incompatible signature");
    };
    match err {
        CodeLoadError::IncompatibleSignature(sig_err) => {
            assert_eq!(sig_err.caller_mfa, "reload_caller:entry/1");
            assert_eq!(sig_err.callee_mfa, "reload_callee:compute/1");
            assert!(sig_err.expected.contains("integer()"));
            assert!(sig_err.actual.contains("binary()"));
        }
        other => panic!("expected IncompatibleSignature, got {other:?}"),
    }
    // Both `curr` AND `old` remain completely intact when rejected!
    assert_eq!(server.active_id_of(callee_atom), Some(active_v1_id));
    assert_eq!(server.old_id_of(callee_atom), Some(orig_v1_id));

    let rejected = load_beam_module(&callee_bad_v2, &atoms).unwrap();
    let mut hook_ran = false;
    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        server.load_with_on_load::<()>(rejected, |_| {
            hook_ran = true;
            Ok(())
        })
    }));
    assert!(unwind.is_err());
    assert!(!hook_ran);
    assert_eq!(server.old_id_of(callee_atom), Some(orig_v1_id));
    assert_eq!(server.active_id_of(callee_atom), Some(active_v1_id));
    assert!(server.get_pending(callee_atom).is_none());

    // Compatible v3 reload under `strict_reload_types = true` succeeds cleanly!
    let m_good_v3 = load_beam_module(&callee_good_v3, &atoms).unwrap();
    assert!(
        server.try_register_module(m_good_v3).is_ok(),
        "compatible signature reload must succeed under strict_reload_types"
    );
    assert_ne!(server.active_id_of(callee_atom), Some(active_v1_id));
    assert!(server.reload_signature_warnings().is_empty());

    // Re-seed `ExportIC` and test default `strict_reload_types = false` warning + IC invalidation!
    server.set_strict_reload_types(false);
    let epoch_v3 = server.module_epoch_of(callee_atom);
    {
        let caller_mod = server.get_active(caller_atom).unwrap();
        let ec = caller_mod
            .ext_calls
            .iter()
            .find(|e| e.mod_atom == callee_atom && e.fun_atom == compute_atom)
            .unwrap();
        let ic = &caller_mod.export_ics[ec.export_ic_idx as usize];
        let (target, pc) = server.resolve_export(callee_atom, compute_atom, 1).unwrap();
        ic.populate_with_rx(epoch_v3, target, pc, 0x9999_0000);
    }

    let m_bad_v2_warn = load_beam_module(&callee_bad_v2, &atoms).unwrap();
    assert!(
        server.try_register_module(m_bad_v2_warn).is_ok(),
        "default strict_reload_types=false must allow reload with warning"
    );

    let warnings = server.reload_signature_warnings();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].caller_mfa, "reload_caller:entry/1");
    assert_eq!(warnings[0].callee_mfa, "reload_callee:compute/1");
    assert!(server.module_epoch_of(callee_atom) > epoch_v3);
    {
        let caller_mod = server.get_active(caller_atom).unwrap();
        let ec = caller_mod
            .ext_calls
            .iter()
            .find(|e| e.mod_atom == callee_atom && e.fun_atom == compute_atom)
            .unwrap();
        let ic = &caller_mod.export_ics[ec.export_ic_idx as usize];
        assert_eq!(
            ic.cached_epoch.load(core::sync::atomic::Ordering::Acquire),
            0,
            "caller ExportIC must be invalidated on signature-changing reload"
        );
        assert_eq!(
            ic.target_rx_ptr.load(core::sync::atomic::Ordering::Acquire),
            0
        );
    }
}

#[test]
fn caller_reinstalled_after_delete_does_not_inherit_bound_imports() {
    let dir = tempfile::tempdir().unwrap();
    let atoms = AtomTable::with_bootstrap();
    let callee = |spec: &str| {
        compile_erl(
            dir.path(),
            "bound_callee",
            &format!(
                "-module(bound_callee).\n-export([f/1]).\n-spec f({spec}) -> {spec}.\nf(X) -> X.\n"
            ),
            &["+debug_info"],
        )
    };
    let caller = |body: &str| {
        compile_erl(
            dir.path(),
            "bound_caller",
            &format!("-module(bound_caller).\n-export([g/1]).\ng(X) -> {body}.\n"),
            &["+debug_info"],
        )
    };
    let mut server = CodeServer::new();
    let integer = callee("integer()");
    let binary = callee("binary()");
    server.register_module(load_beam_module(&integer, &atoms).unwrap());
    let imports_callee = caller("bound_callee:f(X)");
    let imports_nothing = caller("X");
    server.set_strict_reload_types(true);
    let old_caller = server.register_module(load_beam_module(&imports_callee, &atoms).unwrap());
    assert!(matches!(
        server.try_register_module(load_beam_module(&binary, &atoms).unwrap()),
        Err(CodeLoadError::IncompatibleSignature(_))
    ));

    assert_eq!(server.delete_module(old_caller.name_atom), Ok(true));
    assert!(server.soft_purge(old_caller.name_atom, |_| false));
    server.set_strict_reload_types(false);
    server.register_module(load_beam_module(&imports_nothing, &atoms).unwrap());
    server.set_strict_reload_types(true);
    assert!(
        server
            .try_register_module(load_beam_module(&binary, &atoms).unwrap())
            .is_ok(),
        "the replacement caller does not import bound_callee:f/1"
    );
}

#[test]
fn load_time_behaviour_callback_verification_under_50us() {
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let atoms = AtomTable::with_bootstrap();

    // 1. Valid OTP `:gen_server` + valid `Elixir.GenServer` (only `init/1` required in Elixir!)
    let valid_gs = compile_erl(
        tmp.path(),
        "beh_valid_gs",
        r#"-module(beh_valid_gs).
-behaviour(gen_server).
-export([init/1, handle_call/3, handle_cast/2]).
-spec init(term()) -> {ok, integer()}.
init(_) -> {ok, 0}.
handle_call(_Req, _From, St) -> {reply, ok, St}.
handle_cast(_Msg, St) -> {noreply, St}.
"#,
        &["+debug_info"],
    );
    let valid_ex_gs = compile_elixir(
        tmp.path(),
        "beh_valid_ex_gs",
        "Elixir.BehValidExGs",
        r#"defmodule BehValidExGs do
  use GenServer
  @impl true
  def init(arg), do: {:ok, arg}
end
"#,
    );

    // 2. Incomplete `:gen_server` (missing `handle_call/3`) + disjoint `-spec init/1 -> binary()`!
    let invalid_gs = compile_erl(
        tmp.path(),
        "beh_invalid_gs",
        r#"-module(beh_invalid_gs).
-behaviour(gen_server).
-export([init/1, handle_cast/2]).
-spec init(term()) -> binary().
init(_) -> <<"wrong_return_shape">>.
handle_cast(_Msg, St) -> {noreply, St}.
"#,
        &["+debug_info"],
    );

    // 3. Custom user `-callback` behaviour module + implementer!
    let custom_beh = compile_erl(
        tmp.path(),
        "beh_custom_codec",
        r#"-module(beh_custom_codec).
-callback encode(term()) -> {ok, binary()} | {error, atom()}.
-callback reset() -> ok.
-optional_callbacks([reset/0]).
"#,
        &["+debug_info"],
    );
    let custom_bad_impl = compile_erl(
        tmp.path(),
        "beh_custom_impl",
        r#"-module(beh_custom_impl).
-behaviour(beh_custom_codec).
-export([encode/1]).
-spec encode(term()) -> integer().
encode(_) -> 42.
"#,
        &["+debug_info"],
    );

    let mut server = CodeServer::new();
    let m_valid_gs = load_beam_module(&valid_gs, &atoms).unwrap();
    let m_valid_ex = load_beam_module(&valid_ex_gs, &atoms).unwrap();
    let m_invalid_gs = load_beam_module(&invalid_gs, &atoms).unwrap();
    let m_custom_beh = load_beam_module(&custom_beh, &atoms).unwrap();
    let m_custom_bad = load_beam_module(&custom_bad_impl, &atoms).unwrap();

    // Warm check: assert the `< 50 us` per-module validation budget.
    let _ = validate_module_behaviours(
        &m_valid_gs,
        |b| server.get_active(b).map(std::sync::Arc::as_ref),
        Some(&atoms),
    );
    let mut min_us = f64::INFINITY;
    for _ in 0..20 {
        let t0 = Instant::now();
        let f = validate_module_behaviours(
            &m_valid_gs,
            |b| server.get_active(b).map(std::sync::Arc::as_ref),
            Some(&atoms),
        );
        let sample_us = t0.elapsed().as_secs_f64() * 1_000_000.0;
        if sample_us < min_us {
            min_us = sample_us;
        }
        assert!(f.is_empty());
    }
    let budget_us = if cfg!(debug_assertions) { 500.0 } else { 50.0 };
    assert!(
        min_us <= budget_us,
        "validate_module_behaviours min sample took {min_us:.2} µs (expected <= {budget_us:.0} µs)"
    );

    server.register_module(m_valid_gs);
    server.register_module(m_valid_ex);
    assert!(
        server.behaviour_warnings().is_empty(),
        "valid Erlang & Elixir GenServers must emit 0 warnings: {:?}",
        server.behaviour_warnings()
    );

    // These summaries are DREAM's own load-time advisory check
    // (`erly_syntax::behaviours`); this test does not compare them against
    // stock OTP compiler warnings.
    server.register_module(m_invalid_gs);
    let gs_warnings = server.behaviour_warnings();
    assert!(gs_warnings.iter().any(|w| {
        w.module == "beh_invalid_gs"
            && w.behaviour == "gen_server"
            && w.missing_required
                .iter()
                .any(|(f, a)| f == "handle_call" && *a == 3)
            && w.incompatible_returns
                .iter()
                .any(|(f, a, _, _)| f == "init" && *a == 1)
    }));

    server.register_module(m_custom_beh);
    server.register_module(m_custom_bad);
    let all_warnings = server.behaviour_warnings();
    assert!(all_warnings.iter().any(|w| {
        w.module == "beh_custom_impl"
            && w.behaviour == "beh_custom_codec"
            && w.incompatible_returns
                .iter()
                .any(|(f, a, _, _)| f == "encode" && *a == 1)
    }));
}

/// Resolves the elements of a relocated literal tuple by name, reading
/// through a turn over the pool that relocated it.
fn relocated_key_tuple_names(
    literals: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
    atoms: &AtomTable,
    root: RawWord,
) -> Vec<String> {
    use dreamvm_core_heap::region::RegionOwner;
    let owner = RegionOwner::with_literals(8, 8, literals.clone());
    owner
        .with_turn_read(RawWord::nil(), |read, _| {
            let slice = read.space_slice(root.0);
            let index = root.ptr_index();
            let arity = RawWord::header_payload(slice[index].0);
            (0..arity)
                .map(|i| {
                    let element = slice[index + 1 + i];
                    let atom = element.as_atom().expect("key tuple element is an atom");
                    atoms.resolve(atom).expect("key atom is interned")
                })
                .collect()
        })
        .expect("TurnRead over the module's literal pool")
}

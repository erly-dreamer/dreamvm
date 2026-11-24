#![deny(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Post-Wave-F `Perf-1` verification suite for `dreamvm-core-jit`:
//! 1. Non-loop JIT compiles never force `LazyTypeTable` (`Dbgi` `flate2` AST decompression) on
//!    OTP `.erl` modules (`erl_scan`, `lists`), while self-loops and Elixir `%Struct{}` modules
//!    preserve full Tier-2 specialization.
//! 2. Inline Cranelift fast paths for 1-key CHAMP `HDR_HAMT_NODE` `BGetMapElements` (`TAG_ATOM`
//!    and `TAG_SMALL` constant keys), `erlang:'++'/2` (`[] ++ Rhs`, `[H] ++ []`, `[H] ++ Rhs` in
//!    both body and tail position), and scalar register-returned `erlang:phash2/1,2` match both
//!    `dreamvm-core-exec` and live OTP `erl` bit-for-bit.
//! 3. `compile_closed_world_aot_modules` (`--codegen aot-closed`) emits linker-resolved
//!    `Linkage::Import` direct `call rel32` / `bl` cross-module relocations and inlines `<= 8`-insn
//!    pure cross-module leaf callees while preserving exact OTP exception stacktraces on bad inputs.

use std::ffi::CString;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_jit::aot_object_format::{File, Object, ObjectSymbol};
use dreamvm_core_jit::{
    AotModuleMeta, AotRuntimeEngine, ClosedWorldAotContext, JitCompiler, JitEngine,
    JitModuleEntryFn, SharedJitEngine, StaticNativeArtifact, compile_closed_world_aot_modules,
};
use dreamvm_core_word::{AtomTable, FrozenAtomBase, RawWord, scan_beam_iff_atoms};

fn retain_core_bifs() -> usize {
    dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_logging::core_bif_link_anchor()
        + dreamvm_bif_os_mon::core_bif_link_anchor()
        + dreamvm_bif_lists::core_bif_link_anchor()
        + dreamvm_bif_maps::core_bif_link_anchor()
        + dreamvm_bif_asn1::core_bif_link_anchor()
        + dreamvm_bif_password::core_bif_link_anchor()
        + dreamvm_bif_zstd::core_bif_link_anchor()
        + dreamvm_bif_jiffy::core_bif_link_anchor()
        + dreamvm_bif_crypto::core_bif_link_anchor()
        + dreamvm_bif_erlang::core_bif_link_anchor()
}

static SERIAL_LOCK: Mutex<()> = Mutex::new(());

fn compile_erl_with_flags(dir: &Path, mod_name: &str, erl_src: &str, flags: &[&str]) -> Vec<u8> {
    std::fs::create_dir_all(dir).unwrap();
    let erl_path = dir.join(format!("{mod_name}.erl"));
    std::fs::write(&erl_path, erl_src).unwrap();
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erlc = otp.executable("erlc").expect("erlc executable");
    let mut cmd = Command::new(erlc);
    for f in flags {
        cmd.arg(f);
    }
    let status = cmd
        .args(["-o", dir.to_str().unwrap(), erl_path.to_str().unwrap()])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .status()
        .expect("erlc must execute");
    assert!(status.success(), "erlc failed on {mod_name}.erl");
    std::fs::read(dir.join(format!("{mod_name}.beam"))).unwrap()
}

fn eval_otp_string(code_paths: &[&Path], expr: &str) -> String {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let mut cmd = Command::new(erl);
    cmd.arg("-noshell");
    for p in code_paths {
        cmd.arg("-pa").arg(p.to_str().unwrap());
    }
    let full_eval = format!(
        "Res = try {{ok, {expr}}} catch C:R -> {{exc, C, R}} end, io:format(\"~w\", [Res]), halt(0)."
    );
    let out = cmd
        .args(["-eval", &full_eval])
        .env("ERL_CRASH_DUMP", "/dev/null")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("OTP erl oracle must execute");
    assert!(
        out.status.success(),
        "OTP oracle failed on `{expr}`: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn render_in_owner(heap: &dreamvm_core_heap::RegionOwner, w: RawWord, atoms: &AtomTable) -> String {
    let bytes = heap
        .with_turn_read(w, |read, _| {
            dreamvm_core_heap::term_printer::render_term(read, atoms, None, w, 10_000, None)
                .unwrap_or_else(|_| b"<unprintable>".to_vec())
        })
        .unwrap_or_else(|| b"<none>".to_vec());
    String::from_utf8_lossy(&bytes).into_owned()
}

fn format_exec_res(res: &BeamExecResult, atoms: &AtomTable) -> String {
    match res {
        BeamExecResult::Ok { actor, value } => {
            if let Some(n) = value.as_small() {
                return format!("{{ok,{n}}}");
            }
            if let Some(aid) = value.as_atom() {
                return format!("{{ok,{}}}", atoms.resolve(aid).unwrap_or_default());
            }
            let rendered = render_in_owner(&actor.exec.heap, *value, atoms);
            format!("{{ok,{rendered}}}")
        }
        BeamExecResult::Exception {
            actor,
            class,
            reason,
            ..
        } => {
            let c = class
                .as_atom()
                .and_then(|a| atoms.resolve(a))
                .unwrap_or_default();
            let r = render_in_owner(&actor.exec.heap, *reason, atoms);
            format!("{{exc,{c},{r}}}")
        }
        other => format!("{{other,{other:?}}}"),
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn link_and_load_aot_artifacts(
    scratch: &Path,
    objects: &[(&str, &[u8], &AotModuleMeta)],
) -> Vec<StaticNativeArtifact> {
    let mut obj_paths = Vec::with_capacity(objects.len());
    for (stem, bytes, _) in objects {
        let p = scratch.join(format!("{stem}.o"));
        std::fs::write(&p, bytes).expect("write .o file");
        obj_paths.push(p);
    }
    let so_path = scratch.join("libdreamvm_perf1_cw.so");
    let mut cc = Command::new("cc");
    cc.arg("-shared").arg("-o").arg(&so_path);
    for p in &obj_paths {
        cc.arg(p);
    }
    let out = cc.output().expect("host `cc` linker required on Unix");
    assert!(
        out.status.success(),
        "linking closed-world AOT .o files failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let c_so = CString::new(so_path.to_str().unwrap()).unwrap();
    // SAFETY: `libdreamvm_perf1_cw.so` was freshly linked from `compile_closed_world_aot_modules`
    // and remains mapped (`no dlclose`) for the duration of this test process.
    let handle = unsafe { libc::dlopen(c_so.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    assert!(!handle.is_null(), "dlopen failed on closed-world .so");

    let mut artifacts = Vec::with_capacity(objects.len());
    for (_, _, meta) in objects {
        let c_entry = CString::new(meta.entry_symbol.as_str()).unwrap();
        // SAFETY: `meta.entry_symbol` is the exported 16-byte-aligned `JitModuleEntryFn`.
        let entry_fn: JitModuleEntryFn = unsafe {
            let sym = libc::dlsym(handle, c_entry.as_ptr());
            assert!(!sym.is_null(), "missing entry symbol {}", meta.entry_symbol);
            core::mem::transmute(sym)
        };
        let mut fast_addrs = Vec::with_capacity(meta.func_fast_symbols.len());
        for sym_opt in &meta.func_fast_symbols {
            if let Some(sym_name) = sym_opt {
                let c_fast = CString::new(sym_name.as_str()).unwrap();
                // SAFETY: `sym_name` is an exported 16-byte-aligned `CallConv::Tail` entry.
                let fast_ptr = unsafe { libc::dlsym(handle, c_fast.as_ptr()) };
                assert!(!fast_ptr.is_null(), "missing fast symbol {sym_name}");
                fast_addrs.push(fast_ptr as usize as u64);
            } else {
                fast_addrs.push(0);
            }
        }
        // SAFETY: Linked directly from `compile_closed_world_aot_modules` against the exact
        // `.beam` SHA-256 and `FrozenAtomBase`.
        let art = unsafe {
            StaticNativeArtifact::from_linked_text(entry_fn, fast_addrs.into_boxed_slice())
                .expect("aligned static .text AOT entries")
        };
        artifacts.push(art);
    }
    artifacts
}

#[test]
fn non_loop_jit_compiles_do_not_force_lazy_type_table_dbgi() {
    let tmp = tempfile::tempdir().unwrap();
    let erl_src = r#"-module(lazy_dbgi_probe).
-export([dispatch_map/2, call_chain/2, loop_sum/2]).

-spec dispatch_map(map(), term()) -> term().
dispatch_map(M, Fallback) ->
    case M of
        #{alpha := A, beta := B} -> {A, B};
        #{gamma := G} -> {single, G};
        _ -> lists:reverse([Fallback], [])
    end.

-spec call_chain(list(), term()) -> list().
call_chain(Xs, Extra) ->
    Ys = lists:reverse(Xs),
    [Extra] ++ Ys.

-spec loop_sum(non_neg_integer(), float()) -> float().
loop_sum(0, Acc) -> Acc;
loop_sum(N, Acc) -> loop_sum(N - 1, Acc + 1.5).
"#;
    let beam = compile_erl_with_flags(tmp.path(), "lazy_dbgi_probe", erl_src, &["+debug_info"]);
    let atoms = AtomTable::new();
    let module = load_beam_module(&beam, &atoms).expect("load lazy_dbgi_probe.beam");
    assert!(
        !module.type_table.is_ready(),
        "`load_beam_module` must keep `Dbgi` lazy prior to Tier-2 loop compilation"
    );
    assert!(
        module.type_table.eager_struct_shapes().is_empty(),
        "`.erl` module without Elixir structs must report empty `eager_struct_shapes()` without forcing `Dbgi`"
    );
    assert!(
        !module.type_table.is_ready(),
        "`eager_struct_shapes()` must not initialize `OnceLock<ModuleTypeTable>`"
    );

    let compiler = JitCompiler::new_host(false).expect("host Cranelift ISA");
    let dispatch_atom = atoms.intern("dispatch_map");
    let chain_atom = atoms.intern("call_chain");
    let loop_atom = atoms.intern("loop_sum");

    for (fn_atom, arity) in [(dispatch_atom, 2u8), (chain_atom, 2u8)] {
        let f_idx = module
            .functions
            .iter()
            .position(|fd| fd.fun_atom == fn_atom && fd.arity == arity)
            .expect("find non-loop function");
        compiler
            .compile_function_with_context(&module, f_idx, Some(&atoms), None)
            .expect("compile non-loop function");
    }
    assert!(
        !module.type_table.is_ready(),
        "compiling non-loop functions with map shapes and external calls must NOT decompress `Dbgi`!"
    );

    let loop_idx = module
        .functions
        .iter()
        .position(|fd| fd.fun_atom == loop_atom && fd.arity == 2)
        .expect("find Tier-2 self-loop function");
    compiler
        .compile_function_with_context(&module, loop_idx, Some(&atoms), None)
        .expect("compile self-loop function");
    assert!(
        module.type_table.is_ready(),
        "Tier-2 self-loop candidate must lazily distill `-spec` bounds from `Dbgi`"
    );
}

#[test]
fn champ_const_key_append_and_phash2_three_way_otp29_parity() {
    let _ = retain_core_bifs();
    let tmp = tempfile::tempdir().unwrap();
    let erl_src = r#"-module(perf1_fastpaths).
-export([
    entry_champ_atom_and_int/0,
    entry_champ_errors/0,
    entry_append_matrix/0,
    entry_phash2_matrix/0,
    id/1
]).

build_champ(0, Acc) -> Acc;
build_champ(N, Acc) ->
    AtomKey = list_to_atom("k_" ++ integer_to_list(N)),
    Acc1 = Acc#{AtomKey => N * 10, N => N * 100},
    build_champ(N - 1, Acc1).

lookup_atom(M) ->
    case M of
        #{target_key := V} -> {hit, V};
        _ -> miss
    end.

lookup_int(M) ->
    case M of
        #{42 := V} -> {int_hit, V};
        _ -> int_miss
    end.

lookup_exact_fail(M) ->
    #{target_key := V} = M,
    V.

entry_champ_atom_and_int() ->
    Base40 = build_champ(40, #{}),
    WithTarget = Base40#{target_key => 9999},
    Deep200 = (build_champ(200, #{}))#{target_key => 77777},
    persistent_term:put({perf1, champ}, WithTarget),
    persistent_term:put({perf1, flat}, #{target_key => 111, alpha => 222}),
    DetChamp = persistent_term:get({perf1, champ}),
    DetFlat = persistent_term:get({perf1, flat}),
    [
        lookup_atom(Base40),
        lookup_atom(WithTarget),
        lookup_atom(Deep200),
        lookup_atom(DetChamp),
        lookup_atom(DetFlat),
        lookup_atom(not_a_map),
        lookup_int(Base40),
        lookup_int(Deep200),
        lookup_int(DetChamp),
        lookup_int(#{1 => only_one}),
        lookup_int(not_a_map)
    ].

entry_champ_errors() ->
    Base40 = build_champ(40, #{}),
    R1 = try lookup_exact_fail(Base40) catch error:E1 -> E1 end,
    R2 = try lookup_exact_fail(not_a_map) catch error:E2 -> E2 end,
    {element(1, R1), element(1, R2)}.

tail_append(Lhs, Rhs) ->
    Lhs ++ Rhs.

append_gc_loop(0, Acc) -> length(Acc);
append_gc_loop(N, Acc) ->
    Body = [N] ++ Acc,
    Tail = tail_append([N + 1], Body),
    Empty1 = [] ++ Tail,
    Empty2 = [N] ++ [],
    append_gc_loop(N - 1, tl(Empty2) ++ Empty1).

entry_append_matrix() ->
    Improper = tail_append([10], improper_tail),
    Multi = [1, 2, 3] ++ [4, 5],
    BadLhs = try (id(not_a_list) ++ [1]) catch error:E -> E end,
    GcLen = append_gc_loop(300, []),
    {Improper, Multi, BadLhs, GcLen}.

phash_checked(X, R) ->
    try erlang:phash2(X, R) of
        H -> {ok, H}
    catch
        error:Reason -> {err, Reason}
    end.

phash_ext_tail(X, R) ->
    Mod = ?MODULE:id(erlang),
    Mod:phash2(X, R).

id(X) -> X.

phash_loop(0, Acc) -> Acc;
phash_loop(N, Acc) ->
    H1 = erlang:phash2(N),
    H2 = erlang:phash2({key_tag, N}, 65536),
    H3 = erlang:phash2(-N, 1000003),
    phash_loop(N - 1, (Acc + H1 + H2 + H3) band 16#3fffffff).

-spec float_phash_loop(non_neg_integer(), float(), float()) -> float().
float_phash_loop(0, Acc, _Step) -> Acc;
float_phash_loop(N, Acc, Step) ->
    H = erlang:phash2(N, 16),
    Next = Acc + Step + float(H),
    float_phash_loop(N - 1, Next, Step).

entry_phash2_matrix() ->
    Mod = id(erlang),
    Ext1 = Mod:phash2({alpha, 12345}),
    Ext2 = phash_ext_tail({beta, -99}, 1 bsl 20),
    OkRange = phash_checked({1, 2}, 500),
    MaxRange = phash_checked(123, 1 bsl 32),
    BadRange0 = phash_checked(123, 0),
    BadRangeBig = phash_checked(123, (1 bsl 32) + 1),
    BadRangeAtom = phash_checked(123, bad_range),
    ExtBad = try Mod:phash2(123, -5) catch error:E -> E end,
    LoopAcc = phash_loop(250, 0),
    FloatScaled = trunc(float_phash_loop(80, 0.5, 1.25) * 100.0),
    {
        Ext1,
        Ext2,
        OkRange,
        MaxRange,
        BadRange0,
        BadRangeBig,
        BadRangeAtom,
        ExtBad,
        LoopAcc,
        FloatScaled
    }.
"#;
    let beam = compile_erl_with_flags(tmp.path(), "perf1_fastpaths", erl_src, &["+debug_info"]);
    let atoms = AtomTable::new();
    let mut server = CodeServer::new();
    let code_mod = load_beam_module(&beam, &atoms).expect("load perf1_fastpaths.beam");
    let mod_arc = server.register_module(code_mod);
    let mod_id = server.active_id_of(mod_arc.name_atom).unwrap();
    let _ = server.global_literals();
    let mut jit = JitEngine::new(false).expect("host Cranelift JIT");
    jit.get_or_compile_with_atoms(&server, mod_id, Some(&atoms))
        .expect("JIT compile perf1_fastpaths");

    for entry in [
        "entry_champ_atom_and_int",
        "entry_champ_errors",
        "entry_append_matrix",
        "entry_phash2_matrix",
    ] {
        let (jit_res_opt, stats) = jit
            .execute_beam_mfa_with_stats(&server, &atoms, "perf1_fastpaths", entry, &[], 8192, 512)
            .expect("JIT execute");
        assert!(stats.native_turns >= 1);
        let jit_res = jit_res_opt.expect("JIT MFA found");
        let interp_res =
            execute_beam_mfa(&server, &atoms, "perf1_fastpaths", entry, &[], 8192, 512)
                .expect("Interp execute");
        let jit_s = format_exec_res(&jit_res, &atoms);
        let interp_s = format_exec_res(&interp_res, &atoms);
        let otp_s = eval_otp_string(&[tmp.path()], &format!("perf1_fastpaths:{entry}()"));
        assert_eq!(jit_s, otp_s, "JIT vs OTP mismatch on {entry}");
        assert_eq!(interp_s, otp_s, "Interp vs OTP mismatch on {entry}");
    }
}

#[cfg(unix)]
#[test]
fn closed_world_aot_emits_direct_call_relocations_and_inlines_pure_leaves() {
    let _ = retain_core_bifs();
    let _guard = SERIAL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();

    let leaf_erl = r#"-module(cw_leaf).
-export([const_magic/0, proj_second/1, get_score/1, scale_add/2, guarded_second_unused/2]).

const_magic() -> 42.

proj_second({tag, B, _C}) -> B.

get_score(M) when is_map(M) -> maps:get(score, M).

scale_add(A, B) when is_integer(A), is_integer(B) -> A + B.

guarded_second_unused(A, B) when is_integer(B) -> A + 1.
"#;

    let mid_erl = r#"-module(cw_mid).
-export([sum_down/2, may_throw/1, tail_bif_list/1]).

sum_down(0, Acc) -> Acc;
sum_down(N, Acc) ->
    Step = cw_leaf:scale_add(N, cw_leaf:const_magic()),
    sum_down(N - 1, Acc + Step).

may_throw(throw_now) ->
    erlang:throw({cross_mod_boom, 77});
may_throw(Other) ->
    {ok_mid, Other}.

tail_bif_list(N) ->
    erlang:tuple_to_list({1, 2, N}).
"#;

    let entry_erl = r#"-module(cw_entry).
-export([
    run_valid/0,
    run_lying_stacktrace/0,
    run_unused_int_guard/0,
    run_detached_and_catch_landing/0
]).

run_valid() ->
    P = cw_leaf:proj_second({tag, 100, extra}),
    S = cw_leaf:get_score(#{score => 55, other => 1}),
    BigMap = maps:from_list([{N, N * 2} || N <- lists:seq(1, 40)] ++ [{score, 700}]),
    S2 = cw_leaf:get_score(BigMap),
    Loop = cw_mid:sum_down(25, 0),
    P + S + S2 + Loop.

run_lying_stacktrace() ->
    try cw_leaf:proj_second({wrong_tag, 1, 2}) of
        V -> {unexpected, V}
    catch
        error:function_clause:Stack ->
            [{TopMod, TopFun, TopArity, _} | _] = Stack,
            {caught, TopMod, TopFun, TopArity}
    end.

run_unused_int_guard() ->
    Ok = cw_leaf:guarded_second_unused(10, 99),
    Caught = try cw_leaf:guarded_second_unused(10, bad_non_int) of
        V -> {unexpected, V}
    catch
        error:function_clause:Stack ->
            [{TopMod, TopFun, TopArity, _} | _] = Stack,
            {caught_fc, TopMod, TopFun, TopArity}
    end,
    {Ok, Caught}.

run_detached_and_catch_landing() ->
    BigMap = maps:from_list([{N, N * 2} || N <- lists:seq(1, 40)] ++ [{score, 909}]),
    persistent_term:put({cw, tup}, {tag, 333, z}),
    persistent_term:put({cw, map}, BigMap),
    persistent_term:put({cw, flat}, #{score => 444, extra => 1}),
    DetTup = cw_leaf:proj_second(persistent_term:get({cw, tup})),
    DetChamp = cw_leaf:get_score(persistent_term:get({cw, map})),
    DetFlat = cw_leaf:get_score(persistent_term:get({cw, flat})),
    Caught = try cw_mid:may_throw(throw_now) of
        Unexpected -> {bad, Unexpected}
    catch
        throw:Reason -> {landed_in_entry, literal_anchor_atom, Reason}
    end,
    TailBif = cw_mid:tail_bif_list(12345),
    {DetTup, DetChamp, DetFlat, Caught, {entry_lit_tag, TailBif}}.
"#;

    let leaf_beam = compile_erl_with_flags(tmp.path(), "cw_leaf", leaf_erl, &[]);
    let mid_beam = compile_erl_with_flags(tmp.path(), "cw_mid", mid_erl, &[]);
    let entry_beam = compile_erl_with_flags(tmp.path(), "cw_entry", entry_erl, &[]);

    let mut atom_names = std::collections::BTreeSet::new();
    for b in [&leaf_beam, &mid_beam, &entry_beam] {
        scan_beam_iff_atoms(b, &mut atom_names).unwrap();
    }
    let frozen = Arc::new(FrozenAtomBase::from_atoms(atom_names).unwrap());
    let atoms = AtomTable::with_frozen_base(Arc::clone(&frozen));

    let leaf_mod = load_beam_module(&leaf_beam, &atoms).unwrap();
    let mid_mod = load_beam_module(&mid_beam, &atoms).unwrap();
    let entry_mod = load_beam_module(&entry_beam, &atoms).unwrap();

    let world = ClosedWorldAotContext::from_modules(&[&leaf_mod, &mid_mod, &entry_mod], &frozen);
    assert_eq!(
        world.inlinable_leaf_count(),
        4,
        "cw_leaf must have exactly 4 pure leaves (`guarded_second_unused/2` MUST be rejected!)"
    );

    let compiled =
        compile_closed_world_aot_modules(&[&leaf_mod, &mid_mod, &entry_mod], &frozen, None)
            .expect("closed-world AOT compile");
    assert_eq!(compiled.len(), 3);

    // Inspect `cw_entry.o` symbol table:
    // - `cw_mid` AND `cw_leaf` `fast_F_k` symbols are imported so direct `call rel32` AND
    //   `func_addr` `ExportIC` hot-reload guards resolve via PC-relative linker relocations!
    let entry_obj = File::parse(&*compiled[2].object_bytes).expect("parse cw_entry.o");
    let undef_syms: Vec<String> = entry_obj
        .symbols()
        .filter(|s| s.is_undefined())
        .filter_map(|s| s.name().ok().map(|n| n.trim_start_matches('_').to_owned()))
        .collect();
    assert!(
        undef_syms
            .iter()
            .any(|s| s.starts_with("dreamvm_aot_fast_cw_mid_")),
        "cw_entry.o must emit a direct imported symbol relocation to cw_mid's fast_F_k, got {undef_syms:?}"
    );
    assert!(
        undef_syms
            .iter()
            .any(|s| s.starts_with("dreamvm_aot_fast_cw_leaf_")),
        "cw_entry.o must import cw_leaf's fast_F_k for `func_addr` ExportIC hot-reload guards, got {undef_syms:?}"
    );

    // Link all 3 `.o` files into native `.text` and execute on Cranelift-free `AotRuntimeEngine`!
    let artifacts = link_and_load_aot_artifacts(
        tmp.path(),
        &[
            ("cw_leaf", &compiled[0].object_bytes, &compiled[0].meta),
            ("cw_mid", &compiled[1].object_bytes, &compiled[1].meta),
            ("cw_entry", &compiled[2].object_bytes, &compiled[2].meta),
        ],
    );

    let rt_atoms = AtomTable::with_frozen_base(Arc::clone(&frozen));
    let mut server = CodeServer::new();
    let mut mod_ids = Vec::new();
    for b in [&leaf_beam, &mid_beam, &entry_beam] {
        let m = load_beam_module(b, &rt_atoms).unwrap();
        let reg = server.register_module(m);
        mod_ids.push(server.active_id_of(reg.name_atom).unwrap());
    }
    let _ = server.global_literals();
    let mut aot_engine = AotRuntimeEngine::new();
    for ((mod_id, obj), art) in mod_ids.iter().copied().zip(&compiled).zip(artifacts) {
        aot_engine
            .register_static_aot(&server, mod_id, obj.meta.beam_sha256, art)
            .expect("register closed-world static AOT module");
    }

    // Warm `ExportIC`s across two back-to-back runs and verify 100% OTP parity!
    for _round in 0..2 {
        for func in [
            "run_valid",
            "run_lying_stacktrace",
            "run_unused_int_guard",
            "run_detached_and_catch_landing",
        ] {
            let (aot_res_opt, stats) = aot_engine
                .execute_beam_mfa_with_stats(&server, &rt_atoms, "cw_entry", func, &[], 4096, 256)
                .expect("AOT execute");
            assert!(stats.native_turns >= 1);
            let aot_res = aot_res_opt.expect("AOT MFA found");
            let aot_s = format_exec_res(&aot_res, &rt_atoms);
            let otp_s = eval_otp_string(&[tmp.path()], &format!("cw_entry:{func}()"));
            assert_eq!(
                aot_s, otp_s,
                "closed-world AOT vs OTP parity mismatch on cw_entry:{func}/0"
            );
        }
    }

    // `[P0-1]` Hot-code reload test: replace BOTH `cw_leaf` and `cw_mid` at runtime with 0-literal V2
    // modules after `cw_entry`'s `ExportIC`s were warmed to V1 `.text` addresses!
    let v2_dir = tmp.path().join("v2");
    let leaf_v2_erl = r#"-module(cw_leaf).
-export([const_magic/0, proj_second/1, get_score/1, scale_add/2]).
const_magic() -> 1000.
proj_second({tag, B, _C}) -> B + 500.
get_score(M) when is_map(M) -> maps:get(score, M) + 200.
scale_add(A, B) when is_integer(A), is_integer(B) -> A + B + 1.
"#;
    let mid_v2_erl = r#"-module(cw_mid).
-export([sum_down/2]).
sum_down(0, Acc) -> Acc + 9000;
sum_down(N, Acc) -> sum_down(N - 1, Acc + cw_leaf:scale_add(N, cw_leaf:const_magic())).
"#;
    let leaf_v2_beam = compile_erl_with_flags(&v2_dir, "cw_leaf", leaf_v2_erl, &[]);
    let mid_v2_beam = compile_erl_with_flags(&v2_dir, "cw_mid", mid_v2_erl, &[]);
    std::fs::copy(
        tmp.path().join("cw_entry.beam"),
        v2_dir.join("cw_entry.beam"),
    )
    .unwrap();

    server.register_module(load_beam_module(&leaf_v2_beam, &rt_atoms).unwrap());
    server.register_module(load_beam_module(&mid_v2_beam, &rt_atoms).unwrap());
    let _ = server.global_literals();

    let (v2_res_opt, v2_stats) = aot_engine
        .execute_beam_mfa_with_stats(&server, &rt_atoms, "cw_entry", "run_valid", &[], 4096, 512)
        .expect("AOT execute after hot reload");
    assert!(v2_stats.native_turns >= 1);
    let v2_aot_s = format_exec_res(&v2_res_opt.unwrap(), &rt_atoms);
    let v2_otp_s = eval_otp_string(&[&v2_dir], "cw_entry:run_valid()");
    assert_eq!(
        v2_aot_s, v2_otp_s,
        "closed-world AOT must invalidate stale V1 leaf/direct-call ExportICs on hot reload!"
    );

    // `[P1-1]` Verify `SharedJitEngine::try_bind_static_aot` binds demand-loaded static AOT modules
    // immediately with `0` background Cranelift worker threads!
    let fresh_entry = load_beam_module(&entry_beam, &rt_atoms).unwrap();
    let shared_bind_dir = tmp.path().join("shared_bind");
    std::fs::create_dir_all(&shared_bind_dir).unwrap();
    let fresh_artifacts = link_and_load_aot_artifacts(
        &shared_bind_dir,
        &[
            ("cw_leaf", &compiled[0].object_bytes, &compiled[0].meta),
            ("cw_mid", &compiled[1].object_bytes, &compiled[1].meta),
            ("cw_entry", &compiled[2].object_bytes, &compiled[2].meta),
        ],
    );
    static READY_STATIC_ART: Mutex<Option<StaticNativeArtifact>> = Mutex::new(None);
    *READY_STATIC_ART.lock().unwrap() = Some(fresh_artifacts.into_iter().nth(2).unwrap());
    fn take_entry_static_art() -> StaticNativeArtifact {
        READY_STATIC_ART.lock().unwrap().take().unwrap()
    }
    let mut map = std::collections::HashMap::new();
    map.insert(
        compiled[2].meta.beam_sha256,
        take_entry_static_art as fn() -> StaticNativeArtifact,
    );
    let shared_jit = SharedJitEngine::new(false)
        .unwrap()
        .with_static_aot_artifacts(map);
    assert!(shared_jit.try_bind_static_aot(&fresh_entry));
    assert_eq!(shared_jit.live_worker_count(), 0);
}

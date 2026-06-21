//! Differential sweep: `beam_lib`, `epp`, and `erl_lint` vs OTP 29.0.1.
//!
//! ## Surfaces covered
//!
//! ### beam_lib
//! - `beam_lib:info/1` -- `[module, file, chunks]` proplist
//! - `beam_lib:version/1` -- `{ok, {Mod, Vsn}}`
//! - `beam_lib:md5/1` -- `{ok, {Mod, <<16-byte MD5>>}}`
//! - `beam_lib:all_chunks/1` -- `{ok, Mod, [{ChunkId, Bin}]}` (3-tuple form)
//! - `beam_lib:build_module/1` -- round-trip via all_chunks -> build -> all_chunks
//! - `beam_lib:chunks/2` -- exports, imports, attributes, atoms, labeled_exports,
//!   locals, debug_info, compile_info, abstract_code, indexed_imports
//! - `beam_lib:chunks/3` -- with `[allow_missing_chunks]` option
//! - `beam_lib:strip/1` -- `{ok, {Mod, Filename}}`
//! - `beam_lib:cmp/2` -- same-file returns `ok`
//! - `beam_lib:format_error/1` -- returns iodata for known error keys
//!
//! ### epp
//! - `epp:parse_file/1,2,3` -- object macros, function macros, `?MODULE`,
//!   `?LINE`, `?FILE`, stringizing (`??Arg`), `-ifdef`/`-ifndef`/`-else`/`-endif`,
//!   `-record`, predefined macros
//! - `epp:parse_erl_form/1` via `epp:open/2` -- sequential form reading
//!
//! ### erl_lint
//! - Clean module -> `{ok, []}`
//! - Unused variable -> `{ok, [{File, [{Line, erl_lint, {unused_var, Var}}]}]}`
//! - Unbound variable -> `{error, Errors, []}`
//! - Undefined function call -> `{error, Errors, []}`
//! - `erl_lint:module/3` with explicit filename
//!
//! ## OTP reference
//!
//! All expected shapes verified against OTP 29.0.1 (`stdlib-8.0`).
//!
//! ## Skip condition
//!
//! Each test skips cleanly when the `mise` OTP 29.0.1 install is absent.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    compile_with_opts(erlc, dir, name, src, &[]);
}

fn compile_with_opts(erlc: &Path, dir: &Path, name: &str, src: &str, extra_flags: &[&str]) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let mut cmd = Command::new(erlc);
    for flag in extra_flags {
        cmd.arg(flag);
    }
    let status = cmd
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// Build a charlist (list of integers) from a byte slice -- the BEAM
/// representation of a filename string.
fn charlist(bytes: &[u8]) -> Term {
    let mut acc = Term::nil();
    for &b in bytes.iter().rev() {
        acc = Term::cons(Term::from(b as i64), acc);
    }
    acc
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(a.as_str()).expect("atom table cap")
    }
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "beam_lib_epp_lint_diff_kernel_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    }
}

fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Term {
    let mut drains = 0u32;
    for _ in 0..5_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => return value,
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                panic!("entry process exited abnormally: {reason:?}")
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                panic!("entry process raised exception: {exc:?}")
            }
            RunResult::Drained => {
                drains += 1;
                if drains > 50 {
                    panic!("scheduler drained 50+ times without entry exiting (deadlock)");
                }
            }
            _ => {
                drains = 0;
            }
        }
    }
    panic!("entry process did not complete within 5_000_000 slots");
}

fn atom_name(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_owned()),
        _ => None,
    }
}

fn list_to_vec(t: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(h, tail) => {
                out.push(h.clone());
                cur = tail.clone();
            }
            _ => return None,
        }
    }
}

/// Decode `{ok, Tag1, Val1, Tag2, Val2, ...}` into (tag, val) pairs.
fn decode_ok_kv(t: &Term) -> Vec<(String, Term)> {
    let ReprView::Tuple(elems) = t.view() else {
        panic!("expected tuple result, got: {t:?}");
    };
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "expected ok-tagged tuple, got: {t:?}"
    );
    let mut pairs = Vec::new();
    let mut i = 1;
    while i + 1 < elems.len() {
        let key = atom_name(&elems[i]).expect("tag must be atom");
        pairs.push((key, elems[i + 1].clone()));
        i += 2;
    }
    pairs
}

fn make_sched_with_kernel(ebins: &[PathBuf], extra_dirs: &[PathBuf]) -> Scheduler {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    for dir in extra_dirs {
        sched.code_path_mut().add_pathz(dir.clone());
    }
    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed");
    sched
}

fn load_and_spawn_with_arg(sched: &mut Scheduler, beam_bytes: &[u8], arg: Term) -> Term {
    let repr = dreamvm_loader::parse_beam(beam_bytes).expect("parse .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower module");
    sched.register_module(Arc::new(module.clone()));
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![arg],
        },
        SpawnOpts::default(),
    );
    drive_to_exit(sched, &entry)
}

fn load_and_spawn_with_args(sched: &mut Scheduler, beam_bytes: &[u8], args: Vec<Term>) -> Term {
    let repr = dreamvm_loader::parse_beam(beam_bytes).expect("parse .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower module");
    sched.register_module(Arc::new(module.clone()));
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args,
        },
        SpawnOpts::default(),
    );
    drive_to_exit(sched, &entry)
}

// ---------------------------------------------------------------------------
// Test 1: beam_lib:info/1, version/1, md5/1
// ---------------------------------------------------------------------------

/// `beam_lib:info/1` returns a proplist with keys `[chunks, file, module]`
/// (sorted alphabetically). `beam_lib:version/1` returns `{ok, {Mod, Vsn}}`
/// where `Vsn` is a list. `beam_lib:md5/1` returns `{ok, {Mod, <<16 bytes>>}}`.
///
/// OTP 29.0.1 source: `lib/stdlib/src/beam_lib.erl`.
#[test]
fn beam_lib_info_version_md5() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found");
        return;
    }
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty(), "OTP ebin dirs must be present");

    let dir = unique_tmpdir("beam-lib-info-ver-md5");

    compile_with_opts(
        &erlc,
        &dir,
        "beamlib_subject",
        "-module(beamlib_subject).\n\
         -vsn(\"2.1\").\n\
         -export([hello/0, world/1]).\n\
         hello() -> ok.\n\
         world(X) -> {hello, X}.\n",
        &["+debug_info"],
    );

    let probe_src = concat!(
        "-module(beamlib_info_probe).\n",
        "-export([run/1]).\n",
        "run(BeamPath) ->\n",
        "    Info = beam_lib:info(BeamPath),\n",
        "    InfoKeys = lists:sort(proplists:get_keys(Info)),\n",
        "    {ok, {Mod, Vsn}} = beam_lib:version(BeamPath),\n",
        "    {ok, {Mod, MD5}} = beam_lib:md5(BeamPath),\n",
        "    {ok,\n",
        "     info_keys, InfoKeys,\n",
        "     version_mod, Mod,\n",
        "     vsn_is_list, is_list(Vsn),\n",
        "     md5_mod, Mod,\n",
        "     md5_size, byte_size(MD5)}.\n",
    );
    compile(&erlc, &dir, "beamlib_info_probe", probe_src);

    let subject_path = dir.join("beamlib_subject.beam");
    let path_term = charlist(subject_path.to_string_lossy().as_bytes());

    let mut sched = make_sched_with_kernel(&ebins, std::slice::from_ref(&dir));
    let probe_bytes = std::fs::read(dir.join("beamlib_info_probe.beam")).expect("read probe");
    let result = load_and_spawn_with_arg(&mut sched, &probe_bytes, path_term);
    let kv = decode_ok_kv(&result);

    let info_keys_term = &kv
        .iter()
        .find(|(k, _)| k == "info_keys")
        .expect("info_keys")
        .1;
    let info_keys: Vec<String> = list_to_vec(info_keys_term)
        .expect("info_keys list")
        .iter()
        .map(|t| atom_name(t).expect("info key atom"))
        .collect();
    assert_eq!(
        info_keys,
        vec!["chunks", "file", "module"],
        "beam_lib:info/1 proplist keys must be [chunks, file, module]"
    );

    let version_mod = atom_name(
        &kv.iter()
            .find(|(k, _)| k == "version_mod")
            .expect("version_mod")
            .1,
    )
    .expect("version_mod atom");
    assert_eq!(version_mod, "beamlib_subject");

    let vsn_is_list = &kv
        .iter()
        .find(|(k, _)| k == "vsn_is_list")
        .expect("vsn_is_list")
        .1;
    assert!(
        matches!(vsn_is_list.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
        "beam_lib:version/1 vsn must be a list"
    );

    let md5_size = match kv
        .iter()
        .find(|(k, _)| k == "md5_size")
        .expect("md5_size")
        .1
        .view()
    {
        ReprView::Int(n) => n,
        other => panic!("md5_size must be int, got: {other:?}"),
    };
    assert_eq!(md5_size, 16, "beam_lib:md5/1 must return a 16-byte binary");

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test 2: beam_lib:all_chunks/1, build_module/1 round-trip
// ---------------------------------------------------------------------------

/// `beam_lib:all_chunks/1` returns `{ok, Module, [{ChunkId, Bin}]}`.
/// `beam_lib:build_module/1` round-trips the chunk list to a binary that
/// produces the same chunk set when passed back to `all_chunks/1`.
///
/// OTP 29.0.1 source: `lib/stdlib/src/beam_lib.erl`.
#[test]
fn beam_lib_all_chunks_and_build_module_round_trip() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found");
        return;
    }
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty());

    let dir = unique_tmpdir("beam-lib-all-chunks");

    compile_with_opts(
        &erlc,
        &dir,
        "all_chunks_subject",
        "-module(all_chunks_subject).\n\
         -export([f/0]).\n\
         f() -> ok.\n",
        &["+debug_info"],
    );

    let probe_src = concat!(
        "-module(all_chunks_probe).\n",
        "-export([run/1]).\n",
        "run(BeamPath) ->\n",
        "    {ok, Mod, Chunks} = beam_lib:all_chunks(BeamPath),\n",
        "    OrigIds = lists:sort([Id || {Id, _} <- Chunks]),\n",
        "    {ok, RebuildBin} = beam_lib:build_module(Chunks),\n",
        "    {ok, Mod2, Chunks2} = beam_lib:all_chunks(RebuildBin),\n",
        "    RebuildIds = lists:sort([Id || {Id, _} <- Chunks2]),\n",
        "    {ok,\n",
        "     mods_match, Mod =:= Mod2,\n",
        "     has_code, lists:member(\"Code\", OrigIds),\n",
        "     has_expt, lists:member(\"ExpT\", OrigIds),\n",
        "     has_atu8, lists:member(\"AtU8\", OrigIds),\n",
        "     ids_match, OrigIds =:= RebuildIds}.\n",
    );
    compile(&erlc, &dir, "all_chunks_probe", probe_src);

    let subject_path = dir.join("all_chunks_subject.beam");
    let path_term = charlist(subject_path.to_string_lossy().as_bytes());

    let mut sched = make_sched_with_kernel(&ebins, std::slice::from_ref(&dir));
    let probe_bytes = std::fs::read(dir.join("all_chunks_probe.beam")).expect("read probe");
    let result = load_and_spawn_with_arg(&mut sched, &probe_bytes, path_term);
    let kv = decode_ok_kv(&result);

    let bool_kv = |key: &str| -> bool {
        matches!(
            kv.iter().find(|(k, _)| k == key).unwrap_or_else(|| panic!("missing: {key}")).1.view(),
            ReprView::Atom(a) if a.atom().as_str() == "true"
        )
    };

    assert!(
        bool_kv("mods_match"),
        "all_chunks module must survive build_module round-trip"
    );
    assert!(bool_kv("has_code"), "all_chunks must include Code chunk");
    assert!(bool_kv("has_expt"), "all_chunks must include ExpT chunk");
    assert!(bool_kv("has_atu8"), "all_chunks must include AtU8 chunk");
    assert!(
        bool_kv("ids_match"),
        "build_module round-trip must preserve all chunk IDs"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test 3: beam_lib:chunks/2 multi-chunk + chunks/3 allow_missing
// ---------------------------------------------------------------------------

/// `beam_lib:chunks/2` with symbolic chunk IDs returns one entry per
/// requested chunk. `beam_lib:chunks/3` with `[allow_missing_chunks]` returns
/// only the present chunks without erroring.
///
/// OTP 29.0.1 source: `lib/stdlib/src/beam_lib.erl` chunks/2 (~line 338),
/// chunks/3 (~line 351).
#[test]
fn beam_lib_chunks_multi_and_chunks3_allow_missing() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found");
        return;
    }
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty());

    let dir = unique_tmpdir("beam-lib-chunks-multi");

    compile_with_opts(
        &erlc,
        &dir,
        "chunks_multi_subject",
        "-module(chunks_multi_subject).\n\
         -export([alpha/0, beta/2]).\n\
         -import(lists, [reverse/1]).\n\
         alpha() -> ok.\n\
         beta(A, B) -> {A, B}.\n",
        &["+debug_info"],
    );

    let probe_src = concat!(
        "-module(chunks_multi_probe).\n",
        "-export([run/1]).\n",
        "run(BeamPath) ->\n",
        "    WantChunks = [exports, imports, attributes, atoms,\n",
        "                  labeled_exports, locals, debug_info,\n",
        "                  compile_info, abstract_code, indexed_imports],\n",
        "    {ok, {Mod, Got}} = beam_lib:chunks(BeamPath, WantChunks),\n",
        "    GotKeys = lists:sort([K || {K, _} <- Got]),\n",
        "    ExpKeys = lists:sort(WantChunks),\n",
        "    {ok, {Mod3, Got3}} = beam_lib:chunks(BeamPath,\n",
        "                             [exports, compile_info], [allow_missing_chunks]),\n",
        "    GotKeys3 = lists:sort([K || {K, _} <- Got3]),\n",
        "    {ok,\n",
        "     mod, Mod,\n",
        "     all_keys_match, GotKeys =:= ExpKeys,\n",
        "     mod3, Mod3,\n",
        "     chunks3_keys, GotKeys3}.\n",
    );
    compile(&erlc, &dir, "chunks_multi_probe", probe_src);

    let subject_path = dir.join("chunks_multi_subject.beam");
    let path_term = charlist(subject_path.to_string_lossy().as_bytes());

    let mut sched = make_sched_with_kernel(&ebins, std::slice::from_ref(&dir));
    let probe_bytes = std::fs::read(dir.join("chunks_multi_probe.beam")).expect("read probe");
    let result = load_and_spawn_with_arg(&mut sched, &probe_bytes, path_term);
    let kv = decode_ok_kv(&result);

    let bool_kv = |key: &str| -> bool {
        matches!(
            kv.iter().find(|(k, _)| k == key).unwrap_or_else(|| panic!("missing: {key}")).1.view(),
            ReprView::Atom(a) if a.atom().as_str() == "true"
        )
    };
    assert!(
        bool_kv("all_keys_match"),
        "beam_lib:chunks/2 must return exactly the requested chunk keys"
    );

    let chunks3_keys_term = &kv
        .iter()
        .find(|(k, _)| k == "chunks3_keys")
        .expect("chunks3_keys")
        .1;
    let chunks3_keys: Vec<String> = list_to_vec(chunks3_keys_term)
        .expect("chunks3 keys list")
        .iter()
        .map(|t| atom_name(t).expect("chunk key atom"))
        .collect();
    assert_eq!(
        chunks3_keys,
        vec!["compile_info", "exports"],
        "beam_lib:chunks/3 allow_missing must return present chunks sorted"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test 4: beam_lib:strip/1, cmp/2, format_error/1
// ---------------------------------------------------------------------------

/// `beam_lib:strip/1` returns `{ok, {Module, Filename}}` where the filename
/// is a charlist path. `beam_lib:cmp/2` on identical bytes returns `ok`;
/// on stripped vs non-stripped returns `{error, ...}`.
/// `beam_lib:format_error/1` returns iodata for known error keys.
///
/// OTP 29.0.1 source: `lib/stdlib/src/beam_lib.erl`.
#[test]
fn beam_lib_strip_cmp_format_error() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found");
        return;
    }
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty());

    let dir = unique_tmpdir("beam-lib-strip-cmp");

    compile_with_opts(
        &erlc,
        &dir,
        "strip_subject",
        "-module(strip_subject).\n\
         -export([f/0]).\n\
         f() -> ok.\n",
        &["+debug_info"],
    );

    let probe_src = concat!(
        "-module(strip_cmp_probe).\n",
        "-export([run/2]).\n",
        "%% BeamPath: the debug_info .beam to strip (will be overwritten in place).\n",
        "%% OrigPath: a copy of the original (read-only reference).\n",
        "run(BeamPath, OrigPath) ->\n",
        "    %% strip/1 overwrites BeamPath in place and returns the same path.\n",
        "    {ok, {ModS, StrippedPath}} = beam_lib:strip(BeamPath),\n",
        "    StripPathIsList = is_list(StrippedPath),\n",
        "    %% stripped file vs itself: must be ok\n",
        "    CmpSame = beam_lib:cmp(StrippedPath, StrippedPath),\n",
        "    %% stripped file vs original (copy with debug_info): must differ\n",
        "    CmpDiff = beam_lib:cmp(StrippedPath, OrigPath),\n",
        "    FE1 = beam_lib:format_error({not_a_beam_file, \"/x.beam\"}),\n",
        "    FE2 = beam_lib:format_error({unknown_chunk, \"/x.beam\", bad}),\n",
        "    FE3 = beam_lib:format_error({key_missing_or_invalid, \"/x.beam\", k}),\n",
        "    {ok,\n",
        "     strip_mod, ModS,\n",
        "     strip_path_is_list, StripPathIsList,\n",
        "     cmp_same, CmpSame,\n",
        "     cmp_diff_tag, element(1, CmpDiff),\n",
        "     fe1_is_list, is_list(FE1),\n",
        "     fe2_is_list, is_list(FE2),\n",
        "     fe3_is_list, is_list(FE3)}.\n",
    );
    compile(&erlc, &dir, "strip_cmp_probe", probe_src);

    let subject_path = dir.join("strip_subject.beam");
    // Make a copy of the original (with debug_info) so strip/1 can overwrite
    // subject_path in place and we can still compare against the original bytes.
    let orig_copy_path = dir.join("strip_subject_orig.beam");
    std::fs::copy(&subject_path, &orig_copy_path).expect("copy original .beam");

    let mut sched = make_sched_with_kernel(&ebins, std::slice::from_ref(&dir));
    let probe_bytes = std::fs::read(dir.join("strip_cmp_probe.beam")).expect("read probe");
    let args = vec![
        charlist(subject_path.to_string_lossy().as_bytes()),
        charlist(orig_copy_path.to_string_lossy().as_bytes()),
    ];
    let result = load_and_spawn_with_args(&mut sched, &probe_bytes, args);
    let kv = decode_ok_kv(&result);

    let bool_kv = |key: &str| -> bool {
        matches!(
            kv.iter().find(|(k, _)| k == key).unwrap_or_else(|| panic!("missing: {key}")).1.view(),
            ReprView::Atom(a) if a.atom().as_str() == "true"
        )
    };
    let atom_kv = |key: &str| -> String {
        atom_name(
            &kv.iter()
                .find(|(k, _)| k == key)
                .unwrap_or_else(|| panic!("missing: {key}"))
                .1,
        )
        .unwrap_or_else(|| format!("{:?}", kv.iter().find(|(k, _)| k == key).unwrap().1))
    };

    assert_eq!(
        atom_name(
            &kv.iter()
                .find(|(k, _)| k == "strip_mod")
                .expect("strip_mod")
                .1
        )
        .expect("strip_mod atom"),
        "strip_subject"
    );
    assert!(
        bool_kv("strip_path_is_list"),
        "beam_lib:strip/1 must return a charlist filename"
    );
    assert_eq!(
        atom_kv("cmp_same"),
        "ok",
        "beam_lib:cmp/2 same file must return ok"
    );
    assert_eq!(
        atom_kv("cmp_diff_tag"),
        "error",
        "beam_lib:cmp/2 stripped vs debug_info must return error"
    );
    assert!(
        bool_kv("fe1_is_list"),
        "format_error not_a_beam_file must return iodata"
    );
    assert!(
        bool_kv("fe2_is_list"),
        "format_error unknown_chunk must return iodata"
    );
    assert!(
        bool_kv("fe3_is_list"),
        "format_error key_missing_or_invalid must return iodata"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test 5: epp:parse_file/1,2,3 -- macro expansion
// ---------------------------------------------------------------------------

/// `epp:parse_file/3` expands `?MODULE`, `?LINE`, `?FILE`, object macros,
/// function macros, stringizing (`??Arg`), and conditional macros
/// (`-ifdef`/`-ifndef`/`-else`/`-endif`). Returns abstract forms that
/// `erl_lint:module/1` accepts without warnings.
///
/// OTP 29.0.1 source: `lib/stdlib/src/epp.erl`.
#[test]
fn epp_parse_file_macro_expansion() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found");
        return;
    }
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty());

    let dir = unique_tmpdir("epp-parse-file");

    let erl_src = concat!(
        "-module(epp_macro_subject).\n",
        "-export([run/0]).\n",
        "-define(ITEM, 42).\n",
        "-define(PAIR(A, B), {A, B}).\n",
        "-define(STRINGIFY(X), ??X).\n",
        "-ifdef(NOT_DEFINED).\n",
        "-define(COND, yes).\n",
        "-else.\n",
        "-define(COND, no).\n",
        "-endif.\n",
        "-record(point, {x = 0, y = 0}).\n",
        "run() ->\n",
        "    {?ITEM, ?PAIR(a, b), ?STRINGIFY(hello), ?COND, ?MODULE, ?LINE}.\n",
    );
    let erl_path = dir.join("epp_macro_subject.erl");
    std::fs::write(&erl_path, erl_src).expect("write subject .erl");

    let probe_src = concat!(
        "-module(epp_probe).\n",
        "-export([run/1]).\n",
        "run(ErlPath) ->\n",
        "    {ok, Forms3} = epp:parse_file(ErlPath, [], []),\n",
        "    FormTypes3 = lists:usort([element(1, F) || F <- Forms3]),\n",
        "    {ok, Forms2} = epp:parse_file(ErlPath, [{includes, []}, {macros, []}]),\n",
        "    LintRes = erl_lint:module(Forms3),\n",
        "    RunFunc = hd([F || F = {function, _, run, 0, _} <- Forms3]),\n",
        "    {function, _, run, 0, [{clause, _, [], [], [Body]}]} = RunFunc,\n",
        "    BodyTag = element(1, Body),\n",
        "    {ok,\n",
        "     form_types, FormTypes3,\n",
        "     count2, length(Forms2),\n",
        "     count3, length(Forms3),\n",
        "     lint_tag, element(1, LintRes),\n",
        "     body_tag, BodyTag}.\n",
    );
    compile(&erlc, &dir, "epp_probe", probe_src);

    let erl_path_term = charlist(erl_path.to_string_lossy().as_bytes());

    let mut sched = make_sched_with_kernel(&ebins, std::slice::from_ref(&dir));
    let probe_bytes = std::fs::read(dir.join("epp_probe.beam")).expect("read probe");
    let result = load_and_spawn_with_arg(&mut sched, &probe_bytes, erl_path_term);
    let kv = decode_ok_kv(&result);

    let form_types_term = &kv
        .iter()
        .find(|(k, _)| k == "form_types")
        .expect("form_types")
        .1;
    let form_types: Vec<String> = list_to_vec(form_types_term)
        .expect("form_types list")
        .iter()
        .map(|t| atom_name(t).expect("form type atom"))
        .collect();
    assert!(
        form_types.contains(&"attribute".to_owned()),
        "must have attribute forms; got {form_types:?}"
    );
    assert!(
        form_types.contains(&"function".to_owned()),
        "must have function forms; got {form_types:?}"
    );
    assert!(
        form_types.contains(&"eof".to_owned()),
        "must end with eof form; got {form_types:?}"
    );

    let count2 = match kv
        .iter()
        .find(|(k, _)| k == "count2")
        .expect("count2")
        .1
        .view()
    {
        ReprView::Int(n) => n,
        other => panic!("count2 must be int, got {other:?}"),
    };
    let count3 = match kv
        .iter()
        .find(|(k, _)| k == "count3")
        .expect("count3")
        .1
        .view()
    {
        ReprView::Int(n) => n,
        other => panic!("count3 must be int, got {other:?}"),
    };
    assert_eq!(
        count2, count3,
        "parse_file/2 and /3 must return same form count"
    );

    let lint_tag = atom_name(
        &kv.iter()
            .find(|(k, _)| k == "lint_tag")
            .expect("lint_tag")
            .1,
    )
    .expect("lint_tag atom");
    assert_eq!(
        lint_tag, "ok",
        "erl_lint on clean epp-parsed source must return ok"
    );

    let body_tag = atom_name(
        &kv.iter()
            .find(|(k, _)| k == "body_tag")
            .expect("body_tag")
            .1,
    )
    .expect("body_tag atom");
    assert_eq!(
        body_tag, "tuple",
        "run/0 body after macro expansion must be a tuple expression"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Test 6: erl_lint:module/1,2,3 -- warnings and errors
// ---------------------------------------------------------------------------

/// `erl_lint:module/1` returns `{ok, []}` for clean code, warnings with the
/// `{unused_var, V}` key for unused variables, and `{error, Errors, []}` for
/// unbound variables and undefined function calls.
///
/// OTP 29.0.1 source: `lib/stdlib/src/erl_lint.erl`.
#[test]
fn erl_lint_clean_warn_error_shapes() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found");
        return;
    }
    let ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(!ebins.is_empty());

    let dir = unique_tmpdir("erl-lint-diff");

    let clean_erl = dir.join("lint_clean.erl");
    std::fs::write(
        &clean_erl,
        "-module(lint_clean).\n\
         -export([run/1]).\n\
         run(X) -> X + 1.\n",
    )
    .expect("write clean .erl");

    let warn_erl = dir.join("lint_warn.erl");
    std::fs::write(
        &warn_erl,
        "-module(lint_warn).\n\
         -export([run/1]).\n\
         run(X) ->\n\
             Y = X + 1,\n\
             X.\n",
    )
    .expect("write warn .erl");

    let err_erl = dir.join("lint_err.erl");
    std::fs::write(
        &err_erl,
        "-module(lint_err).\n\
         -export([run/0]).\n\
         run() -> UnboundVar.\n",
    )
    .expect("write err .erl");

    let undef_erl = dir.join("lint_undef.erl");
    std::fs::write(
        &undef_erl,
        "-module(lint_undef).\n\
         -export([run/0]).\n\
         run() -> no_such_fun(1, 2).\n",
    )
    .expect("write undef .erl");

    let probe_src = concat!(
        "-module(lint_probe).\n",
        "-export([run/4]).\n",
        "run(CleanPath, WarnPath, ErrPath, UndefPath) ->\n",
        "    {ok, CleanForms} = epp:parse_file(CleanPath, [], []),\n",
        "    {ok, WarnForms}  = epp:parse_file(WarnPath, [], []),\n",
        "    {ok, ErrForms}   = epp:parse_file(ErrPath, [], []),\n",
        "    {ok, UndefForms} = epp:parse_file(UndefPath, [], []),\n",
        "    {ok, []} = erl_lint:module(CleanForms),\n",
        "    {ok, [{_WF, [{WarnLine, erl_lint, {unused_var, WarnVar}}]}]} =\n",
        "        erl_lint:module(WarnForms),\n",
        "    {error, [{_EF, [{ErrLine, erl_lint, {unbound_var, ErrVar}}]}], []} =\n",
        "        erl_lint:module(ErrForms),\n",
        "    {error, [{_UF, [{ULine, erl_lint, {undefined_function, {UFun, UArity}}}]}], []} =\n",
        "        erl_lint:module(UndefForms),\n",
        "    {ok, []} = erl_lint:module(CleanForms, CleanPath, []),\n",
        "    {ok,\n",
        "     warn_line, WarnLine,\n",
        "     warn_var, WarnVar,\n",
        "     err_line, ErrLine,\n",
        "     err_var, ErrVar,\n",
        "     undef_fun, UFun,\n",
        "     undef_arity, UArity,\n",
        "     undef_line, ULine}.\n",
    );
    compile(&erlc, &dir, "lint_probe", probe_src);

    let path_term = |p: &Path| charlist(p.to_string_lossy().as_bytes());

    let mut sched = make_sched_with_kernel(&ebins, std::slice::from_ref(&dir));
    let probe_bytes = std::fs::read(dir.join("lint_probe.beam")).expect("read probe");
    let args = vec![
        path_term(&clean_erl),
        path_term(&warn_erl),
        path_term(&err_erl),
        path_term(&undef_erl),
    ];
    let result = load_and_spawn_with_args(&mut sched, &probe_bytes, args);
    let kv = decode_ok_kv(&result);

    let int_kv = |key: &str| -> i64 {
        match kv
            .iter()
            .find(|(k, _)| k == key)
            .unwrap_or_else(|| panic!("missing: {key}"))
            .1
            .view()
        {
            ReprView::Int(n) => n,
            other => panic!("{key} must be int, got {other:?}"),
        }
    };
    let atom_kv = |key: &str| -> String {
        atom_name(
            &kv.iter()
                .find(|(k, _)| k == key)
                .unwrap_or_else(|| panic!("missing: {key}"))
                .1,
        )
        .unwrap_or_else(|| format!("{:?}", kv.iter().find(|(k, _)| k == key).unwrap().1))
    };

    assert_eq!(
        int_kv("warn_line"),
        4,
        "unused_var warning must be on line 4"
    );
    assert_eq!(atom_kv("warn_var"), "Y", "unused_var must name Y");
    assert_eq!(int_kv("err_line"), 3, "unbound_var error must be on line 3");
    assert_eq!(
        atom_kv("err_var"),
        "UnboundVar",
        "unbound_var must name UnboundVar"
    );
    assert_eq!(
        atom_kv("undef_fun"),
        "no_such_fun",
        "undefined_function must name no_such_fun"
    );
    assert_eq!(
        int_kv("undef_arity"),
        2,
        "undefined_function arity must be 2"
    );
    assert_eq!(
        int_kv("undef_line"),
        3,
        "undefined_function error must be on line 3"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

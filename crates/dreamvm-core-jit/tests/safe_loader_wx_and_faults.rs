#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::collections::BTreeSet;
use std::sync::Arc;

use dreamvm_core_actor::{Actor, LocalTimerWheel, XRegFile};
use dreamvm_core_code::{CodeModule, Insn};
use dreamvm_core_jit::helpers::{JitRustEnv, JitTurnCtx, RAW_KIND_COMPLETED};
use dreamvm_core_jit::{JitCompiler, MAX_ARTIFACT_BYTES, SafeLoaderError, SealedNativeArtifact};
use dreamvm_core_word::RawWord;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ProcMapEntry {
    start: usize,
    end: usize,
    perms: String,
    is_anon: bool,
}

#[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
fn read_proc_self_maps() -> Vec<ProcMapEntry> {
    std::fs::read_to_string("/proc/self/maps")
        .expect("/proc/self/maps must be readable on Linux")
        .lines()
        .map(|line| {
            let mut fields = line.split_whitespace();
            let range = fields.next().expect("range");
            let perms = fields.next().expect("perms").to_owned();
            let _offset = fields.next().expect("offset");
            let _dev = fields.next().expect("dev");
            let inode = fields.next().expect("inode");
            let pathname = fields.next().unwrap_or("");
            let (start, end) = range.split_once('-').expect("range '-'");
            ProcMapEntry {
                start: usize::from_str_radix(start, 16).expect("hex start"),
                end: usize::from_str_radix(end, 16).expect("hex end"),
                perms,
                is_anon: inode == "0" && pathname.is_empty(),
            }
        })
        .collect()
}

#[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
fn assert_no_rwx_mappings(maps: &[ProcMapEntry], phase: &str) {
    for m in maps {
        assert_ne!(
            m.perms.get(..3),
            Some("rwx"),
            "W^X violation during {phase}: found RWX mapping {m:?}"
        );
    }
}

#[test]
fn safe_loader_enforces_fail_closed_size_reloc_trap_stackmap_and_entry_bounds() {
    let loader_src = include_str!("../src/safe_loader.rs");
    let loc = loader_src.lines().count();
    assert!(
        loc < 250,
        "safe_loader.rs must remain < 250 LOC per ADR 0053, got {loc}"
    );

    // 1. Empty code rejected
    assert!(matches!(
        SealedNativeArtifact::seal_wx(&[], 0, 0, 0),
        Err(SafeLoaderError::EmptyCode)
    ));

    // 2. Oversized code (> MAX_ARTIFACT_BYTES = 4 MiB) rejected before mmap
    let oversized = vec![0xC3u8; MAX_ARTIFACT_BYTES + 1];
    assert!(matches!(
        SealedNativeArtifact::seal_wx(&oversized, 0, 0, 0),
        Err(SafeLoaderError::CodeTooLarge { len, max })
            if len == MAX_ARTIFACT_BYTES + 1 && max == MAX_ARTIFACT_BYTES
    ));

    // Exact MAX_ARTIFACT_BYTES succeeds and drops cleanly
    let exact_max = vec![0xC3u8; MAX_ARTIFACT_BYTES];
    let max_art = SealedNativeArtifact::seal_wx(&exact_max, 0, 0, 0)
        .expect("exact MAX_ARTIFACT_BYTES must seal");
    assert_eq!(max_art.code_len(), MAX_ARTIFACT_BYTES);
    drop(max_art);

    // 3. Relocations, traps, and stackmaps rejected
    assert!(matches!(
        SealedNativeArtifact::seal_wx(&[0xC3], 3, 0, 0),
        Err(SafeLoaderError::UnexpectedRelocations(3))
    ));
    assert!(matches!(
        SealedNativeArtifact::seal_wx(&[0xC3], 0, 2, 0),
        Err(SafeLoaderError::UnexpectedTraps(2))
    ));
    assert!(matches!(
        SealedNativeArtifact::seal_wx(&[0xC3], 0, 0, 4),
        Err(SafeLoaderError::UnexpectedStackMaps(4))
    ));

    // 4. Entry offset >= code_len fails closed without executing
    let tiny = SealedNativeArtifact::seal_wx(&[0xC3; 16], 0, 0, 0).unwrap();
    let module = Arc::new(CodeModule::new(
        1,
        &[Insn::load_small(0, 1), Insn::ret(0)],
        Arc::from([RawWord::nil()]),
        &[],
        0,
    ));
    let mut actor = Actor::new_beam(RawWord::pid(1, 1), Arc::clone(&module), 32, 32);
    let mut wheel = LocalTimerWheel::new(0);
    let mut outbox = Vec::new();
    let mut xregs = XRegFile::new();
    let mut fregs = [0.0f64; 16];
    let mut ctx = JitTurnCtx::new(JitRustEnv {
        exec: &mut actor.exec,
        module: &module,
        active_mod_id: 0,
        code_server: None,
        atoms: None,
        timer_wheel: &mut wheel,
        outbox: &mut outbox,
        xregs: &mut xregs,
        fregs: &mut fregs,
        kernel: None,
        callout_count: 0,
    });

    for bad_offset in [16usize, 17, 4096, usize::MAX] {
        assert!(matches!(
            tiny.enter_jit_module(bad_offset, &mut actor.hot, &mut ctx),
            Err(SafeLoaderError::EntryOutOfBounds { offset, len: 16 }) if offset == bad_offset
        ));
    }
}

#[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
fn run_proc_maps_wx_and_drop_child() {
    // Part A: Seal a large distinct anonymous buffer (32 pages = 131072 B) so its mmap
    // cannot coalesce with small allocations, and verify strict `r-xp` + post-`Drop` unmap.
    let size = 32 * 4096;
    let buf = vec![0xC3u8; size];

    let before: BTreeSet<(usize, usize)> = {
        let maps = read_proc_self_maps();
        assert_no_rwx_mappings(&maps, "before seal_wx");
        maps.into_iter()
            .filter(|m| m.is_anon && m.perms == "r-xp")
            .map(|m| (m.start, m.end))
            .collect()
    };

    let artifact = SealedNativeArtifact::seal_wx(&buf, 0, 0, 0).expect("seal_wx succeeds");
    assert_eq!(artifact.code_len(), size);

    let during_maps = read_proc_self_maps();
    assert_no_rwx_mappings(&during_maps, "while SealedNativeArtifact alive");
    let new_rx: Vec<ProcMapEntry> = during_maps
        .into_iter()
        .filter(|m| m.is_anon && m.perms == "r-xp" && !before.contains(&(m.start, m.end)))
        .collect();
    assert!(
        new_rx.iter().any(|m| (m.end - m.start) >= size),
        "expected new anonymous r-xp mapping >= {size} B, got {new_rx:?}"
    );

    let tracked_ranges: Vec<(usize, usize)> = new_rx.iter().map(|m| (m.start, m.end)).collect();
    drop(artifact);

    let after_maps = read_proc_self_maps();
    assert_no_rwx_mappings(&after_maps, "after SealedNativeArtifact drop");
    for (s, e) in &tracked_ranges {
        assert!(
            !after_maps.iter().any(|m| m.start == *s && m.end == *e),
            "r-xp mapping ({s:#x}..{e:#x}) must be unmapped after Drop"
        );
    }

    // Part B: Compile a real Cranelift module, verify W^X while executing, and verify unmap on Drop.
    let compiler = JitCompiler::new_host(false).unwrap();
    let module = Arc::new(CodeModule::new(
        1,
        &[Insn::load_small(0, 777), Insn::ret(0)],
        Arc::from([RawWord::nil()]),
        &[],
        0,
    ));

    let pre_jit_rx: BTreeSet<(usize, usize)> = {
        let maps = read_proc_self_maps();
        assert_no_rwx_mappings(&maps, "before compile_module");
        maps.into_iter()
            .filter(|m| m.is_anon && m.perms == "r-xp")
            .map(|m| (m.start, m.end))
            .collect()
    };

    let compiled = compiler.compile_module(&module).unwrap();
    let during_jit = read_proc_self_maps();
    assert_no_rwx_mappings(&during_jit, "while CompiledModule alive");
    let jit_rx: Vec<(usize, usize)> = during_jit
        .into_iter()
        .filter(|m| m.is_anon && m.perms == "r-xp" && !pre_jit_rx.contains(&(m.start, m.end)))
        .map(|m| (m.start, m.end))
        .collect();
    assert!(
        !jit_rx.is_empty(),
        "compiled module must map at least one r-xp region"
    );

    let mut actor = Actor::new_beam(RawWord::pid(1, 2), Arc::clone(&module), 32, 32);
    let mut wheel = LocalTimerWheel::new(0);
    let mut outbox = Vec::new();
    let mut xregs = XRegFile::new();
    let mut fregs = [0.0f64; 16];
    let mut ctx = JitTurnCtx::new(JitRustEnv {
        exec: &mut actor.exec,
        module: &module,
        active_mod_id: 0,
        code_server: None,
        atoms: None,
        timer_wheel: &mut wheel,
        outbox: &mut outbox,
        xregs: &mut xregs,
        fregs: &mut fregs,
        kernel: None,
        callout_count: 0,
    });
    let outcome = compiled
        .artifact
        .enter_jit_module(0, &mut actor.hot, &mut ctx)
        .unwrap();
    assert_eq!(outcome.kind, RAW_KIND_COMPLETED);
    assert_eq!(outcome.payload, RawWord::small(777).0);

    drop(compiled);
    let after_jit = read_proc_self_maps();
    assert_no_rwx_mappings(&after_jit, "after CompiledModule drop");
    for (s, e) in jit_rx {
        assert!(
            !after_jit.iter().any(|m| m.start == s && m.end == e),
            "JIT r-xp mapping ({s:#x}..{e:#x}) must be unmapped after Drop"
        );
    }
}

#[cfg(all(target_arch = "x86_64", target_os = "linux", not(miri)))]
#[test]
fn proc_self_maps_proves_strict_rx_never_rwx_and_unmaps_on_drop() {
    const CHILD_ENV: &str = "DREAM_MICRO_CORE_WX_PROC_MAPS_CHILD";
    if std::env::var_os(CHILD_ENV).is_some() {
        run_proc_maps_wx_and_drop_child();
        return;
    }

    let exe = std::env::current_exe().expect("current test binary path");
    let output = std::process::Command::new(exe)
        .arg("--exact")
        .arg("proc_self_maps_proves_strict_rx_never_rwx_and_unmaps_on_drop")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .env(CHILD_ENV, "1")
        .output()
        .expect("spawn isolated W^X child");
    assert!(
        output.status.success(),
        "isolated W^X /proc/self/maps child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

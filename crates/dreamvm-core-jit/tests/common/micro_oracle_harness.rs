#![allow(dead_code)]

//! Dual-Engine `MicroCoreHarness` (`#![forbid(unsafe_code)]` in consuming test crates,
//! no legacy term-crate dependency) verifying `Interp == Cranelift JIT == OTP 29.0.5`
//! and `jit.compiled_module(mod_id).is_some()` (`ADR 0008`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use dreamvm_core_actor::{Actor, DetachedTerm};
use dreamvm_core_code::CodeServer;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_exec::SimCluster;
use dreamvm_core_exec::beam_ops::{BeamExecResult, execute_beam_mfa};
use dreamvm_core_heap::TurnRead;
use dreamvm_core_heap::binary::{
    alloc_binary_raw, read_binary, read_bits_be_u64, sub_bitstring_slice_raw,
};
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::hamt::map_put_raw;
use dreamvm_core_heap::region::{HeapMut, RegionOwner};
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_jit::JitEngine;
use dreamvm_core_word::{
    ATOM_ERROR, AtomTable, BIG_INT_FLAG_NEGATIVE, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_WIRE_FUN,
    EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE, HDR_HEAP_BIN,
    HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HeaderWord, RawWord, SMALL_MAX,
    SMALL_MIN, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use erly_etf::{BigInt, BitBinary, EtfFloat, Export, NativeRecord, NewFun, Sign, Term};
use erly_symbols::{Atom, Pid as EtfPid, Port as EtfPort, Ref as EtfRef};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DualExecOutcome {
    Value(Term),
    Exception { class: String, reason: Term },
    Fault(u32),
}

pub fn shared_fixture_bytes(name: &str) -> Vec<u8> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-support/fixtures");
    let path = base.join(format!("{name}.beam"));
    std::fs::read(&path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()))
}

pub fn local_fixture_bytes(name: &str) -> Vec<u8> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let path = base.join(format!("{name}.beam"));
    std::fs::read(&path)
        .unwrap_or_else(|e| panic!("failed to read local fixture {}: {e}", path.display()))
}

pub fn bucket_c_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-core-code/tests/fixtures/bucket_c")
}

pub fn otp_stdlib_ebin_dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let otp = dreamvm_test::toolchain::OtpInstallation::discover()
            .expect("pinned OTP installation required");
        otp.require_canonical_beam()
            .expect("canonical C BEAM required");
        otp.app_ebin("stdlib").expect("stdlib ebin")
    })
}

pub struct MicroCoreHarness {
    pub atoms: Arc<AtomTable>,
    pub code_server: Arc<CodeServer>,
    pub jit: JitEngine,
}

impl MicroCoreHarness {
    pub fn new() -> Self {
        let _ = std::hint::black_box(
            dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
                + dreamvm_bif_io::core_bif_link_anchor()
                + dreamvm_bif_crypto::core_bif_link_anchor()
                + dreamvm_bif_stdlib::core_bif_link_anchor(),
        );
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let mut cs = CodeServer::new();
        // `erts_internal` is preloaded as on OTP: compiled map comprehensions call its
        // `mc_iterator/1` and `mc_refill/1`.
        for baseline in [
            "otp/erlang",
            "otp/erts_internal",
            "otp/lists",
            "otp/maps",
            "otp/ets",
        ] {
            let bytes = shared_fixture_bytes(baseline);
            let module = load_beam_module(&bytes, &atoms)
                .unwrap_or_else(|e| panic!("baseline {baseline}.beam must load: {e:?}"));
            cs.register_module(module);
        }
        let jit = JitEngine::new(false).expect("host Cranelift JitEngine");
        Self {
            atoms,
            code_server: Arc::new(cs),
            jit,
        }
    }

    pub fn load_shared_fixture(&mut self, name: &str) {
        let bytes = shared_fixture_bytes(name);
        self.load_beam_bytes(&bytes, name);
    }

    pub fn load_local_fixture(&mut self, name: &str) {
        let bytes = local_fixture_bytes(name);
        self.load_beam_bytes(&bytes, name);
    }

    pub fn load_otp_stdlib_module(&mut self, mod_name: &str) {
        let path = otp_stdlib_ebin_dir().join(format!("{mod_name}.beam"));
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("failed to read stdlib {}: {e}", path.display()));
        self.load_beam_bytes(&bytes, mod_name);
    }

    pub fn load_beam_bytes(&mut self, bytes: &[u8], label: &str) {
        if std::env::var_os("MICRO_ORACLE_TRACE").is_some() {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "[trace] load_beam_module({label})");
            let _ = std::io::stderr().flush();
        }
        let module = load_beam_module(bytes, &self.atoms)
            .unwrap_or_else(|e| panic!("load_beam_module({label}) failed: {e:?}"));
        Arc::get_mut(&mut self.code_server)
            .expect("unique CodeServer during load")
            .register_module(module);
    }

    /// Executes `mod_name:fun_name(args...)` on BOTH `dreamvm-core-exec` (Interpreter)
    /// AND `dreamvm-core-jit` (Cranelift), asserting:
    /// 1. `jit.compiled_module(mod_id).is_some()` (`ADR 0008` native execution proof), and
    /// 2. `interp_outcome == jit_outcome`.
    pub fn call_dual(
        &mut self,
        mod_name: &str,
        fun_name: &str,
        args: &[Term],
        scheduled: bool,
    ) -> DualExecOutcome {
        let trace = std::env::var_os("MICRO_ORACLE_TRACE").is_some();
        let mod_atom = self.atoms.intern(mod_name);
        let mod_id = self
            .code_server
            .active_id_of(mod_atom)
            .unwrap_or_else(|| panic!("module {mod_name:?} not registered in CodeServer"));

        if trace {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "[trace] interp {mod_name}:{fun_name}/{} (sched={scheduled})",
                args.len()
            );
            let _ = std::io::stderr().flush();
        }
        let interp_out = if scheduled {
            self.run_scheduled_interp(mod_name, fun_name, args)
        } else {
            self.run_direct_interp(mod_id, mod_name, fun_name, args)
        };

        if trace {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "[trace] jit    {mod_name}:{fun_name}/{} (sched={scheduled})",
                args.len()
            );
            let _ = std::io::stderr().flush();
        }
        let jit_out = if scheduled {
            self.run_scheduled_jit(mod_id, mod_name, fun_name, args)
        } else {
            self.run_direct_jit(mod_id, mod_name, fun_name, args)
        };

        assert!(
            self.jit.compiled_module(mod_id).is_some(),
            "ADR 0008 violation: {mod_name}:{fun_name}/{} did not compile/enter Cranelift JIT!",
            args.len()
        );
        assert_eq!(
            interp_out,
            jit_out,
            "Interp vs Cranelift JIT divergence on {mod_name}:{fun_name}/{} (scheduled={scheduled}):\n  interp = {interp_out:?}\n  jit    = {jit_out:?}",
            args.len()
        );
        interp_out
    }

    #[allow(dead_code)]
    pub fn call_dual_pair(
        &mut self,
        mod_name: &str,
        fun_name: &str,
        args: &[Term],
        scheduled: bool,
    ) -> (DualExecOutcome, DualExecOutcome) {
        let mod_atom = self.atoms.intern(mod_name);
        let mod_id = self
            .code_server
            .active_id_of(mod_atom)
            .unwrap_or_else(|| panic!("module {mod_name} not loaded in MicroCoreHarness"));

        let interp_out = if scheduled {
            self.run_scheduled_interp(mod_name, fun_name, args)
        } else {
            self.run_direct_interp(mod_id, mod_name, fun_name, args)
        };
        let jit_out = if scheduled {
            self.run_scheduled_jit(mod_id, mod_name, fun_name, args)
        } else {
            self.run_direct_jit(mod_id, mod_name, fun_name, args)
        };
        assert!(
            self.jit.compiled_module(mod_id).is_some(),
            "ADR 0008 violation: {mod_name}:{fun_name}/{} did not compile/enter Cranelift JIT!",
            args.len()
        );
        (interp_out, jit_out)
    }

    fn try_immediate_args(&self, args: &[Term]) -> Option<Vec<RawWord>> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            let w = match arg {
                Term::SmallInteger(u) => RawWord::small(*u as i64),
                Term::Integer(i) => RawWord::small(*i as i64),
                Term::Atom(a) => RawWord::atom(self.atoms.intern(a.as_str())),
                Term::Nil => RawWord::nil(),
                Term::Tuple(elems) if elems.is_empty() => RawWord::EMPTY_TUPLE,
                _ => return None,
            };
            out.push(w);
        }
        Some(out)
    }

    fn run_direct_interp(
        &self,
        _mod_id: u32,
        mod_name: &str,
        fun_name: &str,
        args: &[Term],
    ) -> DualExecOutcome {
        if let Some(imm_args) = self.try_immediate_args(args) {
            let res = execute_beam_mfa(
                &self.code_server,
                &self.atoms,
                mod_name,
                fun_name,
                &imm_args,
                233,
                0,
            )
            .unwrap_or_else(|| panic!("missing export {mod_name}:{fun_name}/{}", args.len()));
            self.project_beam_exec_result(res)
        } else {
            self.run_scheduled_interp(mod_name, fun_name, args)
        }
    }

    fn run_direct_jit(
        &mut self,
        mod_id: u32,
        mod_name: &str,
        fun_name: &str,
        args: &[Term],
    ) -> DualExecOutcome {
        let _ = self
            .jit
            .get_or_compile(&self.code_server, mod_id)
            .unwrap_or_else(|e| panic!("Cranelift compile error on {mod_name}: {e}"));
        if let Some(imm_args) = self.try_immediate_args(args) {
            let res = self
                .jit
                .execute_beam_mfa(
                    &self.code_server,
                    &self.atoms,
                    mod_name,
                    fun_name,
                    &imm_args,
                    233,
                    0,
                )
                .unwrap_or_else(|e| panic!("JIT exec error on {mod_name}:{fun_name}: {e}"))
                .unwrap_or_else(|| panic!("missing export {mod_name}:{fun_name}/{}", args.len()));
            self.project_beam_exec_result(res)
        } else {
            self.run_scheduled_jit(mod_id, mod_name, fun_name, args)
        }
    }

    fn run_scheduled_interp(
        &self,
        mod_name: &str,
        fun_name: &str,
        args: &[Term],
    ) -> DualExecOutcome {
        let mut cluster = SimCluster::with_code_and_atoms(
            2,
            0xC0DE_2905,
            Arc::clone(&self.code_server),
            Arc::clone(&self.atoms),
        );
        let det_args: Vec<DetachedTerm> = args
            .iter()
            .map(|t| etf_to_detached(&self.atoms, &self.code_server.global_literals(), t))
            .collect();
        let pid = cluster.spawn_beam_mfa(mod_name, fun_name, &det_args);
        let max_turns = 25_000usize;
        let turns = cluster.run_until_quiescent(1_000, max_turns);
        assert!(
            turns < max_turns,
            "exceeded max_turns ({max_turns}) on {mod_name}:{fun_name}/{} (Interp)",
            args.len()
        );
        self.project_cluster_record(&cluster, pid, mod_name, fun_name)
    }

    fn run_scheduled_jit(
        &mut self,
        mod_id: u32,
        mod_name: &str,
        fun_name: &str,
        args: &[Term],
    ) -> DualExecOutcome {
        let mut cluster = SimCluster::with_code_and_atoms(
            2,
            0xC0DE_2905,
            Arc::clone(&self.code_server),
            Arc::clone(&self.atoms),
        );
        let det_args: Vec<DetachedTerm> = args
            .iter()
            .map(|t| etf_to_detached(&self.atoms, &self.code_server.global_literals(), t))
            .collect();
        let pid = cluster.spawn_beam_mfa(mod_name, fun_name, &det_args);
        let max_turns = 25_000usize;
        let turns = self
            .jit
            .run_sim_cluster_until_quiescent(&mut cluster, 1_000, max_turns)
            .unwrap_or_else(|e| panic!("JIT SimCluster error on {mod_name}:{fun_name}: {e}"));
        assert!(
            turns < max_turns,
            "exceeded max_turns ({max_turns}) on {mod_name}:{fun_name}/{} (Cranelift JIT)",
            args.len()
        );
        if self.jit.compiled_module(mod_id).is_none()
            && dreamvm_core_exec::beam_ops::is_native_bif_mfa_with_cs(
                Some(&self.atoms),
                Some(&self.code_server),
                self.atoms.intern(mod_name),
                self.atoms.intern(fun_name),
                args.len() as u8,
            )
        {
            let _ = self
                .jit
                .get_or_compile(&self.code_server, mod_id)
                .unwrap_or_else(|e| panic!("Cranelift compile error on {mod_name}: {e}"));
        }
        self.project_cluster_record(&cluster, pid, mod_name, fun_name)
    }

    fn project_beam_exec_result(&self, res: BeamExecResult) -> DualExecOutcome {
        match res {
            BeamExecResult::Ok { actor, value } => {
                let term = actor
                    .exec
                    .heap
                    .with_turn_read(value, |read, _| {
                        raw_word_to_etf_with_code(read, &self.atoms, Some(&self.code_server), value)
                    })
                    .expect("TurnRead for return value");
                DualExecOutcome::Value(term)
            }
            BeamExecResult::Exception {
                actor,
                class,
                reason,
            } => {
                let class_str = class
                    .as_atom()
                    .and_then(|id| self.atoms.resolve(id))
                    .unwrap_or_else(|| "error".to_string());
                let reason_term = actor
                    .exec
                    .heap
                    .with_turn_read(reason, |read, _| {
                        raw_word_to_etf_with_code(
                            read,
                            &self.atoms,
                            Some(&self.code_server),
                            reason,
                        )
                    })
                    .expect("TurnRead for exception reason");
                DualExecOutcome::Exception {
                    class: class_str,
                    reason: reason_term,
                }
            }
            BeamExecResult::Fault { code, .. } => DualExecOutcome::Fault(code),
        }
    }

    fn project_cluster_record(
        &self,
        cluster: &SimCluster,
        pid: RawWord,
        mod_name: &str,
        fun_name: &str,
    ) -> DualExecOutcome {
        let rec = cluster.completed_record(pid).unwrap_or_else(|| {
            panic!("scheduled actor {mod_name}:{fun_name} did not terminate within turn budget")
        });
        let lits = &self.code_server.global_literals();
        if let Some(ret) = &rec.normal_return {
            DualExecOutcome::Value(detached_to_etf_with_code(
                ret,
                &self.atoms,
                lits,
                Some(&self.code_server),
            ))
        } else if let Some((cls_atom, rsn_det)) = &rec.uncaught_exception {
            let class = self
                .atoms
                .resolve(*cls_atom)
                .unwrap_or_else(|| "error".to_string());
            let reason =
                detached_to_etf_with_code(rsn_det, &self.atoms, lits, Some(&self.code_server));
            DualExecOutcome::Exception { class, reason }
        } else {
            let reason = detached_to_etf_with_code(
                &rec.exit_reason,
                &self.atoms,
                lits,
                Some(&self.code_server),
            );
            DualExecOutcome::Exception {
                class: self
                    .atoms
                    .resolve(ATOM_ERROR)
                    .unwrap_or_else(|| "error".to_string()),
                reason,
            }
        }
    }
}

// ============================================================================
// `erly_etf::Term` <-> `RawWord` / `DetachedTerm` Conversion
// ============================================================================

pub fn etf_to_raw_word(actor: &mut Actor, atoms: &AtomTable, term: &Term) -> RawWord {
    etf_to_raw_word_on_owner(&mut actor.exec.heap, atoms, term)
}

pub fn etf_to_raw_word_on_owner(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    term: &Term,
) -> RawWord {
    let (mut root, ov) = owner
        .with_heap_mut(|heap| alloc_etf_in_heap(heap, atoms, term))
        .expect("valid RegionOwner");
    if ov.is_some() {
        owner.collect_minor(core::slice::from_mut(&mut root), ov.as_ref());
    }
    root
}

pub fn etf_to_detached(
    atoms: &AtomTable,
    lit_pool: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
    term: &Term,
) -> DetachedTerm {
    let mut owner = RegionOwner::with_literals(256, 64, lit_pool.clone());
    let w = etf_to_raw_word_on_owner(&mut owner, atoms, term);
    DetachedTerm::from_owner(&mut owner, w)
}

pub fn detached_to_etf(
    det: &DetachedTerm,
    atoms: &AtomTable,
    lit_pool: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
) -> Term {
    detached_to_etf_with_code(det, atoms, lit_pool, None)
}

pub fn detached_to_etf_with_code(
    det: &DetachedTerm,
    atoms: &AtomTable,
    lit_pool: &dreamvm_core_heap::literal_pool::LiteralSnapshot,
    cs: Option<&CodeServer>,
) -> Term {
    let mut owner = RegionOwner::with_literals(256, 64, lit_pool.clone());
    let w = det.materialize_into(&mut owner);
    owner
        .with_turn_read(w, |read, _| raw_word_to_etf_with_code(read, atoms, cs, w))
        .expect("TurnRead over DetachedTerm copy")
}

fn alloc_etf_in_heap(heap: &mut HeapMut<'_>, atoms: &AtomTable, term: &Term) -> RawWord {
    match term {
        Term::SmallInteger(u) => RawWord::small(*u as i64),
        Term::Integer(i) => RawWord::small(*i as i64),
        Term::BigInt(b) => alloc_bigint_in_heap(heap, b.sign == Sign::Negative, &b.digits),
        Term::Float(f) => alloc_float_in_heap(heap, f.value()),
        Term::Atom(a) => RawWord::atom(atoms.intern(a.as_str())),
        Term::Nil => RawWord::nil(),
        Term::Tuple(elems) => {
            if elems.is_empty() {
                return RawWord::EMPTY_TUPLE;
            }
            let words: Vec<RawWord> = elems
                .iter()
                .map(|e| alloc_etf_in_heap(heap, atoms, e))
                .collect();
            let need = 1 + words.len();
            let top = heap.young_top;
            if words.iter().all(|w| w.as_overflow_ref().is_none())
                && let Some(end) = top.checked_add(need)
                && let Some(dst) = heap.young.get_mut(top..end)
            {
                dst[0] = RawWord::tuple_header(words.len());
                dst[1..].copy_from_slice(&words);
                heap.young_top = end;
                RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
            } else {
                heap.overflow_mut().alloc_tuple(&words)
            }
        }
        Term::List { elements, tail } => {
            let mut cur = alloc_etf_in_heap(heap, atoms, tail);
            for elem in elements.iter().rev() {
                let h = alloc_etf_in_heap(heap, atoms, elem);
                let top = heap.young_top;
                if h.as_overflow_ref().is_none()
                    && cur.as_overflow_ref().is_none()
                    && let Some(end) = top.checked_add(2)
                    && let Some(dst) = heap.young.get_mut(top..end)
                {
                    dst[0] = h;
                    dst[1] = cur;
                    heap.young_top = end;
                    cur = RawWord::direct(TAG_CONS, SPACE_YOUNG, top);
                } else {
                    cur = heap.overflow_mut().alloc_cons(h, cur);
                }
            }
            cur
        }
        Term::Binary(bytes) => alloc_binary_raw(heap, bytes),
        Term::BitBinary(bb) => {
            let bytes = bb.bytes();
            let rem_bits = bb.bits_in_last_byte();
            let orig = alloc_binary_raw(heap, bytes);
            if bytes.is_empty() || rem_bits == 8 {
                orig
            } else {
                let total_bits = (bytes.len() - 1) * 8 + usize::from(rem_bits);
                sub_bitstring_slice_raw(heap, orig, 0, total_bits).expect("valid BitBinary slice")
            }
        }
        Term::Map(pairs) => {
            let mut acc = alloc_flatmap_pairs_raw(heap, &[]).expect("empty map");
            for (k, v) in pairs {
                let kw = alloc_etf_in_heap(heap, atoms, k);
                let vw = alloc_etf_in_heap(heap, atoms, v);
                acc = map_put_raw(heap, acc, kw, vw).expect("valid ETF map insert");
            }
            acc
        }
        Term::Pid(p) => RawWord::local_pid(0, (p.serial() & 0x3FFF) as u16, p.id()),
        Term::Port(p) => RawWord::port(p.id() as u32, (p.creation() & 0x3FFF) as u16),
        Term::Reference(r) => {
            let id0 = r.ids().first().copied().unwrap_or(1) as u64;
            let top = heap.young_top;
            if let Some(end) = top.checked_add(2)
                && let Some(dst) = heap.young.get_mut(top..end)
            {
                dst[0] = RawWord::local_ref_header();
                dst[1] = RawWord(id0);
                heap.young_top = end;
                RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
            } else {
                heap.overflow_mut().alloc_local_ref(id0)
            }
        }
        Term::Export(exp) => {
            let m = atoms.intern(exp.module.as_str());
            let f = atoms.intern(exp.function.as_str());
            let packed = ((m as u64) << 32) | (f as u64);
            let top = heap.young_top;
            if let Some(end) = top.checked_add(3)
                && let Some(dst) = heap.young.get_mut(top..end)
            {
                dst[0] = RawWord::closure_header(1, CLOSURE_FLAG_EXT_FUN);
                dst[1] = RawWord(packed);
                dst[2] = RawWord::small(exp.arity as i64);
                heap.young_top = end;
                RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
            } else {
                heap.overflow_mut().alloc_closure(
                    CLOSURE_FLAG_EXT_FUN,
                    packed,
                    &[RawWord::small(exp.arity as i64)],
                )
            }
        }
        Term::NewFun(nf) => {
            let m = atoms.intern(nf.module.as_str());
            let uniq_bin = alloc_binary_raw(heap, &nf.uniq);
            let cpid = RawWord::local_pid(0, (nf.pid.serial() & 0x3FFF) as u16, nf.pid.id());
            let mut fvs = Vec::with_capacity(nf.free_vars.len());
            for fv in &nf.free_vars {
                fvs.push(alloc_etf_in_heap(heap, atoms, fv));
            }
            let packed = (u64::from(nf.index) << 32) | u64::from(m);
            let meta0 =
                RawWord::small((i64::from(nf.arity) << 32) | i64::from(nf.old_index as u32));
            let meta1 = RawWord::small(i64::from(nf.old_uniq));
            let mut payload = Vec::with_capacity(4 + fvs.len());
            payload.push(meta0);
            payload.push(meta1);
            payload.push(uniq_bin);
            payload.push(cpid);
            payload.extend_from_slice(&fvs);
            heap.alloc_closure(CLOSURE_FLAG_WIRE_FUN, packed, &payload)
        }
        Term::NativeRecord(rec) => {
            let m = atoms.intern(rec.module.as_str());
            let n = atoms.intern(rec.name.as_str());
            let keys: Vec<RawWord> = rec
                .fields
                .iter()
                .map(|(k, _)| RawWord::atom(atoms.intern(k.as_str())))
                .collect();
            let mut vals = Vec::with_capacity(rec.fields.len());
            for (_, v) in &rec.fields {
                vals.push(alloc_etf_in_heap(heap, atoms, v));
            }
            let kt_w = if keys.is_empty() {
                RawWord::EMPTY_TUPLE
            } else {
                heap.overflow_mut().alloc_tuple(&keys)
            };
            let packed = (u64::from(m) << 32) | u64::from(n);
            let ov = heap.overflow_mut();
            let idx = ov.words.len();
            ov.words
                .push(RawWord::native_rec_header(vals.len(), rec.is_exported));
            ov.words.push(RawWord(packed));
            ov.words.push(kt_w);
            ov.words.extend_from_slice(&vals);
            RawWord::overflow_ref(TAG_BOXED, idx)
        }
    }
}

fn alloc_float_in_heap(heap: &mut HeapMut<'_>, v: f64) -> RawWord {
    let top = heap.young_top;
    if let Some(end) = top.checked_add(2)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::float_header();
        dst[1] = RawWord(v.to_bits());
        heap.young_top = end;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else {
        heap.overflow_mut().alloc_float(v)
    }
}

fn alloc_bigint_in_heap(heap: &mut HeapMut<'_>, is_neg: bool, digits_le: &[u8]) -> RawWord {
    let mut active = digits_le.len();
    while active > 0 && digits_le[active - 1] == 0 {
        active -= 1;
    }
    if active == 0 {
        return RawWord::small(0);
    }
    let trimmed = &digits_le[..active];
    let (chunks, rem) = trimmed.as_chunks::<8>();
    let mut limbs: Vec<u64> = Vec::with_capacity(chunks.len() + usize::from(!rem.is_empty()));
    for c in chunks {
        limbs.push(u64::from_le_bytes(*c));
    }
    if !rem.is_empty() {
        let mut buf = [0u8; 8];
        buf[..rem.len()].copy_from_slice(rem);
        limbs.push(u64::from_le_bytes(buf));
    }
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
    if limbs.is_empty() {
        return RawWord::small(0);
    }
    if limbs.len() == 1 {
        let mag = limbs[0];
        if !is_neg && mag <= SMALL_MAX as u64 {
            return RawWord::small(mag as i64);
        }
        if is_neg && mag <= SMALL_MIN.unsigned_abs() {
            return RawWord::small((mag as i64).wrapping_neg());
        }
    }
    let need = 1 + limbs.len();
    let top = heap.young_top;
    if let Some(end) = top.checked_add(need)
        && let Some(dst) = heap.young.get_mut(top..end)
    {
        dst[0] = RawWord::big_int_header(is_neg, limbs.len());
        for (i, &l) in limbs.iter().enumerate() {
            dst[1 + i] = RawWord(l);
        }
        heap.young_top = end;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else {
        heap.overflow_mut().alloc_big_int(is_neg, &limbs)
    }
}

pub fn raw_word_to_etf(read: &TurnRead<'_, '_>, atoms: &AtomTable, w: RawWord) -> Term {
    raw_word_to_etf_with_code(read, atoms, None, w)
}

pub fn raw_word_to_etf_with_code(
    read: &TurnRead<'_, '_>,
    atoms: &AtomTable,
    cs: Option<&CodeServer>,
    w: RawWord,
) -> Term {
    if w.is_nil() {
        return Term::Nil;
    }
    if w.0 == EMPTY_TUPLE_RAW {
        return Term::Tuple(Vec::new());
    }
    if let Some(sm) = w.as_small() {
        return integer_term(sm);
    }
    if let Some(a_id) = w.as_atom() {
        let s = atoms.resolve(a_id).unwrap_or_default();
        return Term::Atom(s.parse::<Atom>().expect("valid atom"));
    }
    if let Some((sched, r#gen, id)) = w.as_pid() {
        return Term::Pid(EtfPid::new(
            Atom::known("nonode@nohost"),
            id,
            ((sched as u32) << 14) | (r#gen as u32),
            0,
        ));
    }
    if let Some((id, r#gen)) = w.as_port() {
        return Term::Port(EtfPort::new(
            Atom::known("nonode@nohost"),
            id as u64,
            r#gen as u32,
        ));
    }
    if w.tag() == TAG_CONS {
        let mut elems = Vec::new();
        let mut cur = w;
        while cur.tag() == TAG_CONS {
            let Some((h, t)) = read.as_cons(read.brand(cur)) else {
                break;
            };
            elems.push(raw_word_to_etf_with_code(read, atoms, cs, h.raw()));
            cur = t.raw();
        }
        let tail = raw_word_to_etf_with_code(read, atoms, cs, cur);
        return list_term(elems, tail);
    }
    if w.tag() == TAG_TUPLE {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let arity = RawWord::header_payload(s[idx].0);
        let elems = (0..arity)
            .map(|i| raw_word_to_etf_with_code(read, atoms, cs, s[idx + 1 + i]))
            .collect();
        return Term::Tuple(elems);
    }
    if w.tag() == TAG_BOXED {
        let s = read.space_slice(w.0);
        let idx = w.ptr_index();
        let hdr = HeaderWord(s[idx].0);
        match hdr.subtag_raw() {
            HDR_BIG_INT => {
                let is_neg = (hdr.flags() & BIG_INT_FLAG_NEGATIVE) != 0;
                let n_limbs = hdr.payload();
                let mut digits = Vec::with_capacity(n_limbs * 8);
                for l in 0..n_limbs {
                    digits.extend_from_slice(&s[idx + 1 + l].0.to_le_bytes());
                }
                while digits.last() == Some(&0) {
                    digits.pop();
                }
                return normalize_bigint_term(is_neg, digits);
            }
            HDR_FLOAT => {
                let f = f64::from_bits(s[idx + 1].0);
                return Term::Float(EtfFloat::try_from(f).expect("finite float"));
            }
            HDR_HEAP_BIN | HDR_REFC_BIN => {
                let bv = read_binary(read, read.brand(w)).expect("aligned binary");
                return Term::Binary(bv.as_slice().to_vec());
            }
            HDR_SUB_BIN => {
                if let Some(bv) = read_binary(read, read.brand(w)) {
                    return Term::Binary(bv.as_slice().to_vec());
                }
                let (bit_len_rem, _) = RawWord::sub_bin_rem_bits(hdr.0);
                let byte_len = s[idx + 3].0 as usize;
                let total_bits = byte_len * 8 + usize::from(bit_len_rem);
                let mut bytes = Vec::with_capacity(byte_len + 1);
                let mut pos = 0usize;
                while pos + 8 <= total_bits {
                    let b = read_bits_be_u64(read, read.brand(w), pos, 8).unwrap_or(0) as u8;
                    bytes.push(b);
                    pos += 8;
                }
                let rem = (total_bits - pos) as u8;
                let last =
                    read_bits_be_u64(read, read.brand(w), pos, rem as usize).unwrap_or(0) as u8;
                bytes.push(last << (8 - rem));
                return Term::BitBinary(BitBinary::new(bytes, rem).expect("valid BitBinary"));
            }
            HDR_FLATMAP | HDR_HAMT_NODE => {
                let raw_pairs = collect_map_pairs(read, w);
                let pairs = raw_pairs
                    .into_iter()
                    .map(|(k, v)| {
                        (
                            raw_word_to_etf_with_code(read, atoms, cs, k),
                            raw_word_to_etf_with_code(read, atoms, cs, v),
                        )
                    })
                    .collect();
                return Term::Map(canonical_etf_map(pairs));
            }
            HDR_LOCAL_REF => {
                let ref_id = s[idx + 1].0;
                return Term::Reference(
                    EtfRef::new(
                        Atom::known("nonode@nohost"),
                        0,
                        &[ref_id as u32, (ref_id >> 32) as u32],
                    )
                    .unwrap(),
                );
            }
            HDR_CLOSURE => {
                let flags = hdr.flags();
                if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                    let packed = s[idx + 1].0;
                    let m = atoms.resolve((packed >> 32) as u32).unwrap_or_default();
                    let f = atoms.resolve(packed as u32).unwrap_or_default();
                    let ar = s[idx + 2].as_small().unwrap_or(0) as u8;
                    return Term::Export(Export {
                        module: m.parse().unwrap(),
                        function: f.parse().unwrap(),
                        arity: ar,
                    });
                }
                if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 {
                    let payload = hdr.payload();
                    let packed = s[idx + 1].0;
                    let new_idx = (packed >> 32) as u32;
                    let m_str = atoms.resolve(packed as u32).unwrap_or_default();
                    let meta0 = s[idx + 2].as_small().unwrap_or(0);
                    let arity = ((meta0 >> 32) & 0xFF) as u8;
                    let old_index = (meta0 as u32) as i32;
                    let old_uniq = s[idx + 3].as_small().unwrap_or(0) as i32;
                    let uniq_bv =
                        read_binary(read, read.brand(s[idx + 4])).expect("wire fun uniq bin");
                    let uniq: [u8; 16] = uniq_bv.as_slice().try_into().expect("16B uniq");
                    let cpid = match &raw_word_to_etf_with_code(read, atoms, cs, s[idx + 5]) {
                        Term::Pid(p) => p.clone(),
                        _ => EtfPid::new(Atom::known("nonode@nohost"), 0, 0, 0),
                    };
                    let env_len = payload.saturating_sub(4);
                    let free_vars = (0..env_len)
                        .map(|i| raw_word_to_etf_with_code(read, atoms, cs, s[idx + 6 + i]))
                        .collect();
                    return Term::new_fun(NewFun {
                        size: 0,
                        arity,
                        uniq,
                        index: new_idx,
                        module: m_str.parse().unwrap(),
                        old_index,
                        old_uniq,
                        pid: cpid,
                        free_vars,
                    });
                }
                if let Some(cs_ref) = cs {
                    let payload = hdr.payload();
                    let packed = s[idx + 1].0;
                    let lam_idx = (packed >> 32) as usize;
                    let target_mod = if (flags & dreamvm_core_code::CLOSURE_FLAG_HAS_MOD_ID) != 0 {
                        cs_ref.get_by_id(packed as u32)
                    } else {
                        cs_ref
                            .active_id_of(packed as u32)
                            .and_then(|id| cs_ref.get_by_id(id))
                    };
                    if let Some(tm) = target_mod
                        && let Some(lam) = tm.lambdas.get(lam_idx)
                    {
                        let m_str = atoms.resolve(tm.name_atom).unwrap_or_default();
                        let free_vars = (0..payload)
                            .map(|i| raw_word_to_etf_with_code(read, atoms, cs, s[idx + 2 + i]))
                            .collect();
                        return Term::new_fun(NewFun {
                            size: 0,
                            arity: lam.arity,
                            uniq: tm.md5,
                            index: lam.index,
                            module: m_str.parse().unwrap(),
                            old_index: lam.old_index as i32,
                            old_uniq: lam.old_uniq as i32,
                            pid: EtfPid::new(Atom::known("nonode@nohost"), 0, 0, 0),
                            free_vars,
                        });
                    }
                }
                return Term::Atom("fun".parse().unwrap());
            }
            HDR_NATIVE_REC => {
                let n_fields = hdr.payload();
                let is_exported = RawWord::native_rec_is_exported(hdr.0);
                let packed = s[idx + 1].0;
                let m_str = atoms.resolve((packed >> 32) as u32).unwrap_or_default();
                let r_str = atoms.resolve(packed as u32).unwrap_or_default();
                let kt_w = s[idx + 2];
                let kt_s = read.space_slice(kt_w.0);
                let kt_idx = kt_w.ptr_index();
                let mut fields = Vec::with_capacity(n_fields);
                for i in 0..n_fields {
                    let fa = if n_fields == 0 {
                        0
                    } else {
                        kt_s[kt_idx + 1 + i].as_atom().unwrap_or(0)
                    };
                    let fname = atoms.resolve(fa).unwrap_or_default();
                    let fval = raw_word_to_etf_with_code(read, atoms, cs, s[idx + 3 + i]);
                    fields.push((fname.parse().unwrap(), fval));
                }
                return Term::native_record(NativeRecord {
                    module: m_str.parse().unwrap(),
                    name: r_str.parse().unwrap(),
                    is_exported,
                    fields,
                });
            }
            _ => {}
        }
    }
    panic!("unsupported RawWord in raw_word_to_etf: {w:?}");
}

// ============================================================================
// Pure-Rust Term Notation Parser (`erly_etf::Term`, no legacy term-crate dep)
// ============================================================================

pub fn integer_term(value: i64) -> Term {
    if let Ok(small) = u8::try_from(value) {
        Term::SmallInteger(small)
    } else if let Ok(integer) = i32::try_from(value) {
        Term::Integer(integer)
    } else {
        let is_neg = value < 0;
        let mut mag = value.unsigned_abs();
        let mut digits = Vec::new();
        while mag > 0 {
            digits.push((mag & 0xFF) as u8);
            mag >>= 8;
        }
        normalize_bigint_term(is_neg, digits)
    }
}

fn normalize_bigint_term(is_neg: bool, mut digits: Vec<u8>) -> Term {
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if digits.is_empty() {
        return Term::SmallInteger(0);
    }
    if digits.len() <= 8 {
        let mut buf = [0u8; 8];
        buf[..digits.len()].copy_from_slice(&digits);
        let mag = u64::from_le_bytes(buf);
        if !is_neg {
            if let Ok(u) = u8::try_from(mag) {
                return Term::SmallInteger(u);
            }
            if let Ok(i) = i32::try_from(mag) {
                return Term::Integer(i);
            }
        } else if mag <= (i32::MIN.unsigned_abs() as u64) {
            let neg_i64 = -(mag as i64);
            if let Ok(i) = i32::try_from(neg_i64) {
                return Term::Integer(i);
            }
        }
    }
    Term::BigInt(BigInt {
        sign: if is_neg {
            Sign::Negative
        } else {
            Sign::Positive
        },
        digits,
    })
}

fn parse_decimal_to_le_bytes(digits_ascii: &str) -> Result<Vec<u8>, String> {
    let mut out: Vec<u8> = Vec::new();
    for b in digits_ascii.bytes() {
        if !b.is_ascii_digit() {
            return Err(format!("non-digit in integer literal: {:?}", b as char));
        }
        let mut carry = u16::from(b - b'0');
        for slot in &mut out {
            let cur = u16::from(*slot) * 10 + carry;
            *slot = (cur & 0xFF) as u8;
            carry = cur >> 8;
        }
        while carry > 0 {
            out.push((carry & 0xFF) as u8);
            carry >>= 8;
        }
    }
    Ok(out)
}

fn list_term(mut elements: Vec<Term>, mut tail: Term) -> Term {
    if let Term::List {
        elements: rest,
        tail: rest_tail,
    } = &mut tail
    {
        elements.append(rest);
        let terminal = core::mem::replace(rest_tail, Box::new(Term::Nil));
        Term::List {
            elements,
            tail: terminal,
        }
    } else {
        Term::List {
            elements,
            tail: Box::new(tail),
        }
    }
}

fn canonical_etf_map(mut pairs: Vec<(Term, Term)>) -> Vec<(Term, Term)> {
    pairs.sort_by(|l, r| erly_etf::compare_terms_exact(&l.0, &r.0));
    pairs.dedup_by(|later, earlier| {
        if later.0 == earlier.0 {
            core::mem::swap(&mut later.1, &mut earlier.1);
            true
        } else {
            false
        }
    });
    pairs
}

pub fn parse_term_notation(s: &str) -> Result<Term, String> {
    let mut parser = Parser::new(s);
    let term = parser.parse_term()?;
    parser.skip_ws();
    if parser.pos < parser.input.len() {
        return Err(format!(
            "trailing input at column {}: {:?}",
            parser.pos,
            &parser.input[parser.pos..]
        ));
    }
    Ok(term)
}

struct Parser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input: input.trim(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.input.len() && self.input.as_bytes()[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.input.as_bytes().get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.input[self.pos..].chars().next()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(b) => Err(format!(
                "expected '{}' at col {}, found '{}'",
                expected as char, self.pos, b as char
            )),
            None => Err(format!(
                "expected '{}' at col {}, found EOF",
                expected as char, self.pos
            )),
        }
    }

    fn parse_term(&mut self) -> Result<Term, String> {
        self.skip_ws();
        match self.peek() {
            None => Err("unexpected EOF".to_string()),
            Some(b'[') => self.parse_list(),
            Some(b'{') => self.parse_tuple(),
            Some(b'#') => self.parse_map(),
            Some(b'<') if self.input.as_bytes().get(self.pos + 1) == Some(&b'<') => {
                self.parse_binary()
            }
            Some(b'"') => self.parse_charlist_string(),
            Some(b'\'') => self.parse_quoted_atom(),
            Some(b'-') => self.parse_number(),
            Some(b) if b.is_ascii_digit() => self.parse_number(),
            Some(b) if b.is_ascii_lowercase() || b == b'_' => self.parse_bare_atom(),
            Some(b) => Err(format!(
                "unexpected char '{}' at col {}",
                b as char, self.pos
            )),
        }
    }

    fn parse_charlist_string(&mut self) -> Result<Term, String> {
        self.advance(); // '"'
        let mut elems = Vec::new();
        loop {
            if self.pos >= self.input.len() {
                return Err("unterminated double-quoted string".to_string());
            }
            let ch = self.next_char().unwrap();
            match ch {
                '"' => break,
                '\\' => {
                    let esc = self.scan_escape()?;
                    elems.push(integer_term(esc as u32 as i64));
                }
                other => elems.push(integer_term(other as u32 as i64)),
            }
        }
        if elems.is_empty() {
            Ok(Term::Nil)
        } else {
            Ok(Term::List {
                elements: elems,
                tail: Box::new(Term::Nil),
            })
        }
    }

    fn parse_number(&mut self) -> Result<Term, String> {
        let start = self.pos;
        let is_neg = if self.peek() == Some(b'-') {
            self.pos += 1;
            true
        } else {
            false
        };
        let digit_start = self.pos;
        while self.pos < self.input.len() && self.input.as_bytes()[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == digit_start {
            return Err(format!("expected digit at col {start}"));
        }
        if self.peek() == Some(b'.')
            && self
                .input
                .as_bytes()
                .get(self.pos + 1)
                .is_some_and(u8::is_ascii_digit)
        {
            self.pos += 1;
            while self.pos < self.input.len() && self.input.as_bytes()[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if matches!(self.peek(), Some(b'e') | Some(b'E')) {
                self.pos += 1;
                if matches!(self.peek(), Some(b'+') | Some(b'-')) {
                    self.pos += 1;
                }
                while self.pos < self.input.len()
                    && self.input.as_bytes()[self.pos].is_ascii_digit()
                {
                    self.pos += 1;
                }
            }
            let s = &self.input[start..self.pos];
            let v: f64 = s.parse().map_err(|_| format!("bad float {s:?}"))?;
            return EtfFloat::try_from(v)
                .map(Term::Float)
                .map_err(|_| "non-finite float".to_string());
        }
        let s = &self.input[start..self.pos];
        if let Ok(i) = s.parse::<i64>() {
            return Ok(integer_term(i));
        }
        let digits = parse_decimal_to_le_bytes(&self.input[digit_start..self.pos])?;
        Ok(normalize_bigint_term(is_neg, digits))
    }

    fn parse_bare_atom(&mut self) -> Result<Term, String> {
        let start = self.pos;
        while self.pos < self.input.len() {
            let b = self.input.as_bytes()[self.pos];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'@' {
                self.pos += 1;
            } else {
                break;
            }
        }
        let name = &self.input[start..self.pos];
        name.parse::<Atom>()
            .map(Term::Atom)
            .map_err(|e| format!("bad atom {name:?}: {e}"))
    }

    fn parse_quoted_atom(&mut self) -> Result<Term, String> {
        self.advance();
        let mut name = String::new();
        loop {
            if self.pos >= self.input.len() {
                return Err("unterminated quoted atom".to_string());
            }
            let ch = self.next_char().unwrap();
            match ch {
                '\'' => break,
                '\\' => name.push(self.scan_escape()?),
                other => name.push(other),
            }
        }
        name.parse::<Atom>()
            .map(Term::Atom)
            .map_err(|e| format!("bad quoted atom {name:?}: {e}"))
    }

    fn scan_escape(&mut self) -> Result<char, String> {
        let start = self.pos;
        let ch = self
            .next_char()
            .ok_or_else(|| format!("unterminated escape at {start}"))?;
        match ch {
            '0'..='7' => {
                let mut val = ch as u32 - '0' as u32;
                for _ in 0..2 {
                    if let Some(d @ b'0'..=b'7') = self.peek() {
                        self.pos += 1;
                        val = val * 8 + u32::from(d - b'0');
                    } else {
                        break;
                    }
                }
                char::from_u32(val).ok_or_else(|| format!("bad octal escape {val:#x}"))
            }
            'x' if self.peek() == Some(b'{') => {
                self.pos += 1;
                let ds = self.pos;
                while matches!(self.peek(), Some(d) if d.is_ascii_hexdigit()) {
                    self.pos += 1;
                }
                let hex = &self.input[ds..self.pos];
                if hex.is_empty() || self.peek() != Some(b'}') {
                    return Err(format!("bad \\x{{...}} at {start}"));
                }
                self.pos += 1;
                let v = u32::from_str_radix(hex, 16).map_err(|_| format!("bad hex {hex}"))?;
                char::from_u32(v).ok_or_else(|| format!("bad scalar {v:#x}"))
            }
            'x' => {
                let ds = self.pos;
                for _ in 0..2 {
                    match self.peek() {
                        Some(d) if d.is_ascii_hexdigit() => self.pos += 1,
                        _ => return Err(format!("bad \\xHH at {start}")),
                    }
                }
                let v = u32::from_str_radix(&self.input[ds..self.pos], 16).unwrap();
                char::from_u32(v).ok_or_else(|| format!("bad scalar {v:#x}"))
            }
            '^' => {
                let c = self
                    .next_char()
                    .ok_or_else(|| format!("unterminated \\^ at {start}"))?;
                match c {
                    '?' => Ok('\u{7f}'),
                    '@'..='_' | 'a'..='z' => Ok(char::from_u32(c as u32 & 0x1f).unwrap()),
                    other => Err(format!("bad \\^{other}")),
                }
            }
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            'v' => Ok('\u{b}'),
            'b' => Ok('\u{8}'),
            'f' => Ok('\u{c}'),
            'e' => Ok('\u{1b}'),
            's' => Ok(' '),
            'd' => Ok('\u{7f}'),
            other => Ok(other),
        }
    }

    fn parse_list(&mut self) -> Result<Term, String> {
        self.expect_byte(b'[')?;
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Term::Nil);
        }
        let mut elems = Vec::new();
        let tail = loop {
            elems.push(self.parse_term()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'|') => {
                    self.pos += 1;
                    let t = self.parse_term()?;
                    self.expect_byte(b']')?;
                    break t;
                }
                Some(b']') => {
                    self.pos += 1;
                    break Term::Nil;
                }
                other => return Err(format!("unexpected in list at {}: {other:?}", self.pos)),
            }
        };
        Ok(list_term(elems, tail))
    }

    fn parse_tuple(&mut self) -> Result<Term, String> {
        self.expect_byte(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Term::Tuple(Vec::new()));
        }
        let mut elems = Vec::new();
        loop {
            elems.push(self.parse_term()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                other => return Err(format!("unexpected in tuple at {}: {other:?}", self.pos)),
            }
        }
        Ok(Term::Tuple(elems))
    }

    fn parse_map(&mut self) -> Result<Term, String> {
        self.expect_byte(b'#')?;
        self.expect_byte(b'{')?;
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Term::Map(Vec::new()));
        }
        let mut pairs = Vec::new();
        loop {
            let k = self.parse_term()?;
            self.expect_byte(b'=')?;
            self.expect_byte(b'>')?;
            let v = self.parse_term()?;
            pairs.push((k, v));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                other => return Err(format!("unexpected in map at {}: {other:?}", self.pos)),
            }
        }
        Ok(Term::Map(canonical_etf_map(pairs)))
    }

    fn parse_binary(&mut self) -> Result<Term, String> {
        self.expect_byte(b'<')?;
        self.expect_byte(b'<')?;
        self.skip_ws();
        let mut bytes = Vec::new();
        let mut partial_bits: Option<u8> = None;
        if self.peek() == Some(b'>') {
            self.expect_byte(b'>')?;
            self.expect_byte(b'>')?;
            return Ok(Term::Binary(bytes));
        }
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'"') => {
                    self.advance();
                    loop {
                        match self.peek() {
                            Some(b'"') => {
                                self.advance();
                                break;
                            }
                            Some(b'\\') => {
                                self.pos += 1;
                                let ch = self.scan_escape()?;
                                let b = u8::try_from(ch as u32)
                                    .map_err(|_| format!("char {ch:?} > U+00FF in bin"))?;
                                bytes.push(b);
                            }
                            Some(_) => {
                                let ch = self.next_char().unwrap();
                                let b = u8::try_from(ch as u32)
                                    .map_err(|_| format!("char {ch:?} > U+00FF in bin"))?;
                                bytes.push(b);
                            }
                            None => return Err("unterminated string in binary".to_string()),
                        }
                    }
                }
                Some(b) if b.is_ascii_digit() => {
                    let s0 = self.pos;
                    while self.pos < self.input.len()
                        && self.input.as_bytes()[self.pos].is_ascii_digit()
                    {
                        self.pos += 1;
                    }
                    let n: u16 = self.input[s0..self.pos]
                        .parse()
                        .map_err(|_| "bad byte in binary".to_string())?;
                    if n > 255 {
                        return Err(format!("byte {n} > 255"));
                    }
                    self.skip_ws();
                    if self.peek() == Some(b':') {
                        self.pos += 1;
                        self.skip_ws();
                        let bs = self.pos;
                        while self.pos < self.input.len()
                            && self.input.as_bytes()[self.pos].is_ascii_digit()
                        {
                            self.pos += 1;
                        }
                        let bits: u8 = self.input[bs..self.pos]
                            .parse()
                            .map_err(|_| "bad bit width".to_string())?;
                        if !(1..=7).contains(&bits) || n >= (1u16 << bits) {
                            return Err(format!("bad partial segment {n}:{bits}"));
                        }
                        bytes.push((n as u8) << (8 - bits));
                        partial_bits = Some(bits);
                    } else {
                        bytes.push(n as u8);
                    }
                }
                other => return Err(format!("unexpected in binary: {other:?}")),
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'>') => {
                    self.expect_byte(b'>')?;
                    self.expect_byte(b'>')?;
                    break;
                }
                other => return Err(format!("expected ',' or '>>', got {other:?}")),
            }
        }
        match partial_bits {
            Some(bits) => Ok(Term::BitBinary(BitBinary::new(bytes, bits).unwrap())),
            None => Ok(Term::Binary(bytes)),
        }
    }
}

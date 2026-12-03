//! Live differential oracle backed by [`crate::toolchain`]'s persistent
//! canonical C-BEAM worker pool ([`OtpOraclePool`]).
//!
//! Unlike [`crate::replay`], which compares against pre-recorded TOML fixtures,
//! [`OtpOracle`] and [`Vm::assert_matches_otp`] execute the same module and
//! arguments on DREAM and on the pinned canonical C BEAM in parallelizable,
//! millisecond-latency loopback IPC calls.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use dreamvm_core_heap::etf_wire::{
    EtfDecodeOpts, EtfEncodeOpts, VmIdentity, decode_etf_v131_to_detached, encode_etf_v131,
};
use dreamvm_core_heap::region::TurnRead;
use dreamvm_core_word::{AtomTable, BrandWord, NodeIdentityTable};
use dreamvm_host_runtime::EvalError;
use dreamvm_nif::{
    ExceptionClass, OwnedTerm, TurnByteScratch, TurnDecoder, encode_to_detached_slab_with_node,
};
use erly_symbols::Atom;

use crate::source::Compiled;
use crate::toolchain::{OtpOracleOutcome, OtpOraclePool};
use crate::{DEFAULT_CALL_TIMEOUT, TestVmError, Vm};

/// Result of one call or expression evaluated on DREAM or on the canonical
/// C-BEAM oracle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OracleCallOutcome {
    /// The call returned a term normally.
    Value(OwnedTerm),
    /// The call raised an uncaught exception.
    Raised {
        /// Exception class (`error`, `exit`, or `throw`).
        class: ExceptionClass,
        /// The exact exception reason term.
        reason: OwnedTerm,
    },
}

/// Side-by-side results from running the same call on DREAM and on C BEAM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DifferentialOutcome {
    /// What DREAM produced.
    pub dream: OracleCallOutcome,
    /// What the canonical C-BEAM oracle produced.
    pub otp: OracleCallOutcome,
}

impl DifferentialOutcome {
    /// Whether DREAM and C BEAM agreed on outcome kind and exact BEAM term
    /// equality (`=:=`).
    #[must_use]
    pub fn matches(&self) -> bool {
        self.dream == self.otp
    }
}

enum OraclePoolRef {
    Global(&'static OtpOraclePool),
    Owned(Arc<OtpOraclePool>),
}

impl OraclePoolRef {
    fn as_pool(&self) -> &OtpOraclePool {
        match self {
            Self::Global(pool) => pool,
            Self::Owned(pool) => pool,
        }
    }
}

/// Handle to a warm, self-healing canonical C-BEAM differential oracle pool.
///
/// Use [`OtpOracle::global`] to share one process-wide worker pool across tests
/// in the same binary, or [`OtpOracle::new`] for a dedicated pool whose workers
/// are killed and reaped when the handle drops.
#[derive(Clone)]
pub struct OtpOracle {
    pool: Arc<OraclePoolRef>,
}

impl std::fmt::Debug for OtpOracle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OtpOracle")
            .field("pool", self.pool.as_pool())
            .finish()
    }
}

impl OtpOracle {
    /// Borrow the process-wide shared canonical C-BEAM oracle pool.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Oracle`] when the pinned canonical C-BEAM
    /// installation cannot be discovered or verified.
    pub fn global() -> Result<Self, TestVmError> {
        let pool = OtpOraclePool::global().map_err(crate::toolchain::OtpOracleError::from)?;
        Ok(Self {
            pool: Arc::new(OraclePoolRef::Global(pool)),
        })
    }

    /// Create a dedicated canonical C-BEAM oracle pool with at most
    /// `max_workers` concurrent worker OS processes. A `max_workers` of zero
    /// retains one worker, so the pool always has capacity to run at least
    /// one oracle at a time.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Oracle`] when the pinned canonical C-BEAM
    /// installation cannot be discovered or verified.
    pub fn new(max_workers: usize) -> Result<Self, TestVmError> {
        let pool =
            OtpOraclePool::new(max_workers).map_err(crate::toolchain::OtpOracleError::from)?;
        Ok(Self {
            pool: Arc::new(OraclePoolRef::Owned(Arc::new(pool))),
        })
    }

    /// Compile inline Erlang module source using the canonical pinned C-BEAM
    /// compiler (`compile:forms(Forms, [binary, return_errors, deterministic])`).
    ///
    /// Unlike [`Vm::compile_erl`], this produces independent reference bytecode
    /// compiled by C BEAM rather than DREAM itself, with content-hashed caching
    /// inside the shared oracle pool.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Oracle`] when OTP discovery fails or C BEAM
    /// rejects the source or times out.
    pub fn compile_erl_fixture(source: &str) -> Result<Compiled, TestVmError> {
        Self::global()?.compile_erl(source, DEFAULT_CALL_TIMEOUT)
    }

    /// Compile inline Erlang module source on this oracle pool with an explicit
    /// deadline.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Oracle`] when C BEAM rejects the source or times
    /// out.
    pub fn compile_erl(&self, source: &str, timeout: Duration) -> Result<Compiled, TestVmError> {
        let compiled = self.pool.as_pool().compile_erl(source, timeout)?;
        Ok(Compiled {
            module: compiled.module,
            bytes: compiled.bytes,
        })
    }

    /// Evaluate an Erlang expression sequence (ending with `.`) on a canonical
    /// C-BEAM worker.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Oracle`] on syntax, timeout, or IPC errors, or
    /// [`TestVmError::Decode`] if the returned ETF cannot be decoded.
    pub fn eval_erl(
        &self,
        expr: &str,
        timeout: Duration,
    ) -> Result<OracleCallOutcome, TestVmError> {
        let raw = self.pool.as_pool().eval_erl(expr, timeout)?;
        decode_oracle_outcome(raw)
    }

    /// Load temporary `(module_name, beam_bytes)` images onto a canonical
    /// C-BEAM worker, apply `module:function(args)`, and unload the temporary
    /// modules afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::Encode`] if an argument cannot be encoded to ETF,
    /// [`TestVmError::Oracle`] on timeout or IPC failures, or
    /// [`TestVmError::Decode`] if the reply ETF cannot be decoded.
    pub fn apply(
        &self,
        beams: &[(&str, &[u8])],
        module: &str,
        function: &str,
        args: &[OwnedTerm],
        timeout: Duration,
    ) -> Result<OracleCallOutcome, TestVmError> {
        self.apply_with_env(beams, &[], &[], module, function, args, timeout)
    }

    /// Like [`Self::apply`], also forwarding extra code-path `ebin` directories
    /// and OTP applications to start on the C-BEAM oracle worker.
    ///
    /// # Errors
    ///
    /// As [`Self::apply`].
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_with_env(
        &self,
        beams: &[(&str, &[u8])],
        code_paths: &[&Path],
        applications: &[&str],
        module: &str,
        function: &str,
        args: &[OwnedTerm],
        timeout: Duration,
    ) -> Result<OracleCallOutcome, TestVmError> {
        let args_etf = args
            .iter()
            .map(owned_term_to_etf)
            .collect::<Result<Vec<_>, _>>()?;
        let raw = self.pool.as_pool().apply_etf_with_env(
            beams,
            code_paths,
            applications,
            module,
            function,
            &args_etf,
            timeout,
        )?;
        decode_oracle_outcome(raw)
    }

    pub(crate) fn eval_erl_with_env(
        &self,
        beams: &[(&str, &[u8])],
        code_paths: &[&Path],
        applications: &[&str],
        expr: &str,
        timeout: Duration,
    ) -> Result<OracleCallOutcome, TestVmError> {
        let raw = self.pool.as_pool().eval_erl_with_env(
            beams,
            code_paths,
            applications,
            expr,
            timeout,
        )?;
        decode_oracle_outcome(raw)
    }
}

impl Vm {
    /// Run `module:function(args)` on DREAM and on the canonical pinned C-BEAM
    /// oracle, returning both outcomes without panicking on mismatch.
    ///
    /// Modules loaded into this [`Vm`] via [`Vm::load`], [`Vm::load_beam`], or
    /// [`Vm::load_erl`], along with configured library directories, embedded
    /// archives, and started applications, are forwarded to the oracle worker
    /// for the duration of the call so both runtimes evaluate under the same
    /// environment.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError::CallTimeout`] or [`TestVmError::Boot`] for DREAM
    /// execution failures other than raised exceptions / `undef`, or
    /// [`TestVmError::Oracle`] when the canonical C-BEAM oracle cannot run.
    pub fn compare_with_otp(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
    ) -> Result<DifferentialOutcome, TestVmError> {
        self.compare_with_otp_with_timeout(module, function, args, DEFAULT_CALL_TIMEOUT)
    }

    /// Like [`Vm::compare_with_otp`], with an explicit per-side deadline.
    ///
    /// # Errors
    ///
    /// As [`Vm::compare_with_otp`].
    pub fn compare_with_otp_with_timeout(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
        timeout: Duration,
    ) -> Result<DifferentialOutcome, TestVmError> {
        let dream = match self.call_with_timeout(module, function, args, timeout) {
            Ok(value) => OracleCallOutcome::Value(value),
            Err(TestVmError::Eval(EvalError::Raised { class, reason, .. })) => {
                OracleCallOutcome::Raised { class, reason }
            }
            Err(TestVmError::Eval(EvalError::Undef { .. })) => OracleCallOutcome::Raised {
                class: ExceptionClass::Error,
                reason: OwnedTerm::from_atom(Atom::known("undef")),
            },
            Err(other) => return Err(other),
        };

        let oracle = OtpOracle::global()?;
        let staged = self.stage_oracle_env()?;
        let code_paths: Vec<&Path> = staged.code_paths.iter().map(PathBuf::as_path).collect();
        let apps: Vec<&str> = self.applications.iter().map(String::as_str).collect();
        let beams: Vec<(&str, &[u8])> = self
            .modules
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        let otp =
            oracle.apply_with_env(&beams, &code_paths, &apps, module, function, args, timeout)?;

        Ok(DifferentialOutcome { dream, otp })
    }

    /// Run `module:function(args)` on both DREAM and the canonical pinned
    /// C-BEAM oracle, panicking with a structural diff when they disagree.
    ///
    /// Returns DREAM's [`OwnedTerm`] when both sides return equal values, or
    /// `Err(TestVmError::Eval(EvalError::Raised { .. }))` when both sides raise
    /// the exact same exception class and reason.
    ///
    /// # Errors
    ///
    /// Returns setup, timeout, or oracle toolchain errors as in
    /// [`Vm::compare_with_otp`], or `TestVmError::Eval(EvalError::Raised { .. })`
    /// when both engines raised the same exception.
    ///
    /// # Panics
    ///
    /// Panics with a formatted term diff when DREAM and C BEAM disagree.
    pub fn assert_matches_otp(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
    ) -> Result<OwnedTerm, TestVmError> {
        self.assert_matches_otp_with_timeout(module, function, args, DEFAULT_CALL_TIMEOUT)
    }

    /// Like [`Vm::assert_matches_otp`], with an explicit per-side deadline.
    ///
    /// # Errors
    ///
    /// As [`Vm::assert_matches_otp`].
    ///
    /// # Panics
    ///
    /// Panics with a formatted term diff when DREAM and C BEAM disagree.
    pub fn assert_matches_otp_with_timeout(
        &self,
        module: &str,
        function: &str,
        args: &[OwnedTerm],
        timeout: Duration,
    ) -> Result<OwnedTerm, TestVmError> {
        let diff = self.compare_with_otp_with_timeout(module, function, args, timeout)?;
        if !diff.matches() {
            panic!(
                "DREAM diverged from canonical OTP on {module}:{function}/{}:\n  DREAM: {}\n  OTP:   {}",
                args.len(),
                format_outcome(&diff.dream),
                format_outcome(&diff.otp),
            );
        }
        match diff.dream {
            OracleCallOutcome::Value(value) => Ok(value),
            OracleCallOutcome::Raised { class, reason } => {
                Err(TestVmError::Eval(EvalError::Raised {
                    class,
                    reason,
                    stacktrace: OwnedTerm::nil(),
                }))
            }
        }
    }

    /// Evaluate an Erlang expression sequence (ending with `.`) on both DREAM
    /// and the canonical pinned C-BEAM oracle, returning both outcomes.
    ///
    /// # Errors
    ///
    /// Returns [`TestVmError`] on syntax, timeout, missing OTP code path, or
    /// oracle startup/IPC failures.
    pub fn compare_with_otp_eval(
        &self,
        erl_expr: &str,
        timeout: Duration,
    ) -> Result<DifferentialOutcome, TestVmError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let dream = match self.with_runtime_until(deadline, timeout, |node, deadline| {
            crate::source::SourceCall::with_deadline(node, timeout, deadline)
                .eval_erl(erl_expr, &[])
        }) {
            Ok(value) => OracleCallOutcome::Value(value),
            Err(TestVmError::Eval(EvalError::Raised { class, reason, .. })) => {
                OracleCallOutcome::Raised { class, reason }
            }
            Err(TestVmError::Eval(EvalError::Undef { .. })) => OracleCallOutcome::Raised {
                class: ExceptionClass::Error,
                reason: OwnedTerm::from_atom(Atom::known("undef")),
            },
            Err(other) => return Err(other),
        };
        let oracle = OtpOracle::global()?;
        let staged = self.stage_oracle_env()?;
        let code_paths: Vec<&Path> = staged.code_paths.iter().map(PathBuf::as_path).collect();
        let apps: Vec<&str> = self.applications.iter().map(String::as_str).collect();
        let beams: Vec<(&str, &[u8])> = self
            .modules
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
            .collect();
        let otp = oracle.eval_erl_with_env(&beams, &code_paths, &apps, erl_expr, timeout)?;
        Ok(DifferentialOutcome { dream, otp })
    }

    fn stage_oracle_env(&self) -> Result<StagedOracleEnv, TestVmError> {
        let mut code_paths = Vec::new();
        for dir in &self.library_dirs {
            collect_library_ebin_dirs(dir, &mut code_paths);
        }
        let mut temp_root = None;
        if !self.embedded_archives.is_empty() {
            static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);
            let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "dreamvm_oracle_stage_{}_{}",
                std::process::id(),
                seq
            ));
            std::fs::create_dir_all(&root)
                .map_err(|err| TestVmError::Oracle(crate::toolchain::OtpOracleError::Io(err)))?;
            let guard = TempDirGuard(root.clone());
            for (idx, archive) in self.embedded_archives.iter().enumerate() {
                let arc_root = root.join(format!("arc_{idx}"));
                let virtual_root = archive.root().trim_end_matches('/');
                for virtual_ebin in archive.lib_ebin_dirs() {
                    let v_str = virtual_ebin.to_string_lossy();
                    let rel = v_str
                        .strip_prefix(virtual_root)
                        .unwrap_or(&v_str)
                        .trim_start_matches('/');
                    let host_ebin = arc_root.join(rel);
                    std::fs::create_dir_all(&host_ebin).map_err(|err| {
                        TestVmError::Oracle(crate::toolchain::OtpOracleError::Io(err))
                    })?;
                    if let Some(entries) = archive.list_dir(&virtual_ebin) {
                        for entry in entries {
                            let v_file = virtual_ebin.join(&entry);
                            if let Some(bytes) = archive.read_file(&v_file) {
                                std::fs::write(host_ebin.join(&entry), bytes).map_err(|err| {
                                    TestVmError::Oracle(crate::toolchain::OtpOracleError::Io(err))
                                })?;
                            }
                        }
                    }
                    code_paths.push(host_ebin);
                }
            }
            temp_root = Some(guard);
        }
        Ok(StagedOracleEnv {
            code_paths,
            _temp_root: temp_root,
        })
    }
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct StagedOracleEnv {
    code_paths: Vec<PathBuf>,
    _temp_root: Option<TempDirGuard>,
}

fn collect_library_ebin_dirs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut subdirs = Vec::new();
    let mut has_direct_beam_or_app = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let ebin = path.join("ebin");
            if ebin.is_dir() {
                subdirs.push(ebin);
            }
        } else if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && matches!(ext, "beam" | "app")
        {
            has_direct_beam_or_app = true;
        }
    }
    subdirs.sort();
    if has_direct_beam_or_app {
        out.push(dir.to_path_buf());
    }
    out.extend(subdirs);
}

fn decode_oracle_outcome(raw: OtpOracleOutcome) -> Result<OracleCallOutcome, TestVmError> {
    match raw {
        OtpOracleOutcome::Value(etf) => Ok(OracleCallOutcome::Value(etf_to_owned_term(&etf)?)),
        OtpOracleOutcome::Raised { class, reason_etf } => {
            let class = match class.as_str() {
                "error" => ExceptionClass::Error,
                "exit" => ExceptionClass::Exit,
                "throw" => ExceptionClass::Throw,
                other => {
                    return Err(TestVmError::Oracle(
                        crate::toolchain::OtpOracleError::Protocol(format!(
                            "unexpected exception class `{other}`"
                        )),
                    ));
                }
            };
            let reason = etf_to_owned_term(&reason_etf)?;
            Ok(OracleCallOutcome::Raised { class, reason })
        }
    }
}

struct OracleTables {
    atoms: Arc<AtomTable>,
    nodes: Arc<NodeIdentityTable>,
    local_node: Atom,
    local_id: VmIdentity,
}

impl OracleTables {
    fn fresh() -> Self {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let local_node = Atom::known("nonode@nohost");
        let local_id = VmIdentity::new(&atoms, local_node.as_str(), 0);
        Self {
            atoms,
            nodes,
            local_node,
            local_id,
        }
    }

    fn shared() -> (Arc<AtomTable>, Arc<NodeIdentityTable>, Atom, VmIdentity) {
        static CACHE: OnceLock<RwLock<OracleTables>> = OnceLock::new();
        let lock = CACHE.get_or_init(|| RwLock::new(Self::fresh()));
        {
            let guard = lock.read().unwrap_or_else(|e| e.into_inner());
            if guard.atoms.len() <= 32_768 {
                return (
                    Arc::clone(&guard.atoms),
                    Arc::clone(&guard.nodes),
                    guard.local_node.clone(),
                    guard.local_id.clone(),
                );
            }
        }
        let mut guard = lock.write().unwrap_or_else(|e| e.into_inner());
        if guard.atoms.len() > 32_768 {
            *guard = Self::fresh();
        }
        (
            Arc::clone(&guard.atoms),
            Arc::clone(&guard.nodes),
            guard.local_node.clone(),
            guard.local_id.clone(),
        )
    }
}

pub(crate) fn owned_term_to_etf(term: &OwnedTerm) -> Result<Vec<u8>, TestVmError> {
    let (atoms, nodes, local_node, local) = OracleTables::shared();
    let slab = encode_to_detached_slab_with_node(
        term,
        Arc::clone(&atoms),
        None,
        Some(&nodes),
        &local_node,
        0,
    )?;
    slab.with_turn_read(&[], |read, root| {
        encode_etf_v131(
            read,
            root.raw(),
            &atoms,
            &nodes,
            &local,
            EtfEncodeOpts {
                deterministic: true,
                local: false,
            },
        )
    })
    .map_err(|err| {
        TestVmError::Oracle(crate::toolchain::OtpOracleError::Protocol(format!(
            "encode argument to ETF: {err:?}"
        )))
    })
}

pub(crate) fn etf_to_owned_term(bytes: &[u8]) -> Result<OwnedTerm, TestVmError> {
    let (atoms, nodes, local_node, local) = OracleTables::shared();
    let (slab, consumed) = decode_etf_v131_to_detached(
        bytes,
        &atoms,
        &nodes,
        &local,
        None,
        EtfDecodeOpts::default(),
    )
    .map_err(|err| {
        TestVmError::Oracle(crate::toolchain::OtpOracleError::Protocol(format!(
            "decode oracle ETF reply: {err:?}"
        )))
    })?;
    if consumed != bytes.len() {
        return Err(TestVmError::Oracle(
            crate::toolchain::OtpOracleError::Protocol(format!(
                "trailing bytes in oracle ETF reply: consumed {consumed} of {} bytes",
                bytes.len()
            )),
        ));
    }

    let scratch = TurnByteScratch::new();
    let read = TurnRead::new([&[], &[], &[], &slab.words], &slab.bins);
    let root = BrandWord::from_raw_unchecked_brand(slab.root);
    let dec = TurnDecoder::new(&read, &atoms, &scratch)
        .with_local_node(&local_node, 0)
        .with_vm_arcs(&atoms, None, Some(&nodes))
        .with_node_table(&nodes);
    Ok(dec.decode::<OwnedTerm>(root)?)
}

fn format_outcome(outcome: &OracleCallOutcome) -> String {
    match outcome {
        OracleCallOutcome::Value(term) => format!("Ok({})", format_term(term)),
        OracleCallOutcome::Raised { class, reason } => {
            format!("Raised({}:{})", class.as_str(), format_term(reason))
        }
    }
}

fn format_term(term: &OwnedTerm) -> String {
    owned_term_to_etf(term)
        .ok()
        .and_then(|bytes| erly_etf::decode_with_prefix(&bytes).ok())
        .map_or_else(|| format!("{term:?}"), |etf| format!("{etf:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_oracle_outcome_rejects_trailing_etf_bytes() {
        let value = OwnedTerm::from_i64(42);
        let valid_etf = owned_term_to_etf(&value).expect("encode ETF term");
        assert_eq!(
            decode_oracle_outcome(OtpOracleOutcome::Value(valid_etf.clone())).unwrap(),
            OracleCallOutcome::Value(value.clone())
        );

        let mut trailing_value = valid_etf.clone();
        trailing_value.push(0x00);
        let err = decode_oracle_outcome(OtpOracleOutcome::Value(trailing_value))
            .expect_err("trailing bytes after ETF term must fail");
        assert!(
            matches!(
                err,
                TestVmError::Oracle(crate::toolchain::OtpOracleError::Protocol(ref msg))
                    if msg.contains("trailing bytes")
            ),
            "expected protocol error for trailing bytes, got {err:?}"
        );

        let mut trailing_reason = valid_etf;
        trailing_reason.push(0xAA);
        let err = decode_oracle_outcome(OtpOracleOutcome::Raised {
            class: "error".to_owned(),
            reason_etf: trailing_reason,
        })
        .expect_err("trailing bytes after raised reason ETF must fail");
        assert!(
            matches!(
                err,
                TestVmError::Oracle(crate::toolchain::OtpOracleError::Protocol(ref msg))
                    if msg.contains("trailing bytes")
            ),
            "expected protocol error for trailing reason bytes, got {err:?}"
        );
    }
}

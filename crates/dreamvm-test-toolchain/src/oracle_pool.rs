//! Self-healing pool of persistent canonical C-BEAM oracle workers.
//!
//! Each worker is a verified pinned C-BEAM `erl` process spawned inside its own
//! bounded process group and connected back to Rust over an ephemeral
//! `127.0.0.1:0` loopback TCP socket using `{packet, 4}` framing. Keeping the
//! control protocol off `standard_io` ensures `io:format`, `erlang:display`, or
//! OTP `logger` writes inside evaluated Erlang expressions never corrupt wire
//! framing.
//!
//! Every request runs inside an isolated `spawn_monitor` process on the worker.
//! If a request times out or encounters a transport error, the worker's
//! [`BoundedChild`] is dropped immediately, killing and reaping its entire
//! process group, and the next request spawns a clean replacement.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::bounded::{BoundedChild, try_spawn_bounded};
use crate::sha256::sha256_chunks;
use crate::{OtpInstallation, OtpToolchainError, PINNED_OTP_VERSION, scrubbed_erl};

/// Maximum workers spawned by [`OtpOraclePool::global`].
const DEFAULT_MAX_WORKERS: usize = 4;

/// Maximum time to wait for a newly spawned C-BEAM worker to connect back.
const WORKER_BOOT_TIMEOUT: Duration = Duration::from_secs(15);

/// Sanity bound on a single `{packet, 4}` response frame (64 MiB).
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

const OP_EVAL_ERL: u8 = 1;
const OP_APPLY_ETF: u8 = 2;
const OP_COMPILE_ERL: u8 = 3;
const OP_APPLY_ETF_ENV: u8 = 4;
const OP_EVAL_ERL_ENV: u8 = 5;

const ETF_VERSION_MAGIC: u8 = 131;

const RES_OK_VALUE: u8 = 0;
const RES_RAISED: u8 = 1;
const RES_COMPILE_OK: u8 = 2;
const RES_SYNTAX_ERR: u8 = 3;
const RES_COMPILE_ERR: u8 = 4;
const RES_PROTO_ERR: u8 = 5;

/// Result of evaluating an expression or applying an MFA on the C-BEAM oracle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OtpOracleOutcome {
    /// The evaluation returned a term, encoded in deterministic OTP ETF v131.
    Value(Vec<u8>),
    /// The evaluation raised an uncaught exception.
    Raised {
        /// Exception class: `"error"`, `"exit"`, or `"throw"`.
        class: String,
        /// Exception reason encoded in deterministic OTP ETF v131.
        reason_etf: Vec<u8>,
    },
}

/// An Erlang module compiled by the canonical C-BEAM `compile:forms/2` oracle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtpCompiledModule {
    /// The module name declared by `-module(Name).`.
    pub module: String,
    /// The deterministic `.beam` bytecode produced by C BEAM.
    pub bytes: Vec<u8>,
}

/// Failure while communicating with or compiling on an [`OtpOraclePool`].
#[derive(Debug, thiserror::Error)]
pub enum OtpOracleError {
    /// The pinned canonical C-BEAM toolchain could not be resolved or verified.
    #[error("OTP oracle toolchain error: {0}")]
    Toolchain(#[from] OtpToolchainError),
    /// A worker OS process could not be started or failed to connect back.
    #[error("failed to start C-BEAM oracle worker: {detail}")]
    WorkerStartup {
        /// Diagnostic detail, including captured output when available.
        detail: String,
    },
    /// The request exceeded its deadline waiting for a worker or for a reply.
    #[error("C-BEAM oracle request timed out after {timeout:?}")]
    Timeout {
        /// Caller-supplied timeout.
        timeout: Duration,
    },
    /// I/O error on the loopback framing socket.
    #[error("C-BEAM oracle IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// Malformed or unexpected reply frame from the oracle worker.
    #[error("C-BEAM oracle protocol error: {0}")]
    Protocol(String),
    /// Erlang source failed to scan or parse on the oracle.
    #[error("erlang syntax error: {0}")]
    Syntax(String),
    /// `compile:forms/2` rejected the module on the oracle.
    #[error("erlang compile error:\n{0}")]
    Compile(String),
}

struct OracleWorker {
    stream: TcpStream,
    _child: BoundedChild,
}

#[derive(Default)]
struct PoolState {
    idle: Vec<OracleWorker>,
    in_use: usize,
}

/// A bounded, self-healing pool of persistent canonical C-BEAM oracle workers.
///
/// Workers are spawned lazily on demand up to `max_workers` and reused across
/// requests over loopback `{packet, 4}` TCP. Dropping the pool immediately
/// kills and reaps every idle worker's process group.
pub struct OtpOraclePool {
    erl: PathBuf,
    max_workers: usize,
    state: Mutex<PoolState>,
    cv: Condvar,
    compile_cache: Mutex<HashMap<[u8; 32], OtpCompiledModule>>,
}

impl std::fmt::Debug for OtpOraclePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OtpOraclePool")
            .field("erl", &self.erl)
            .field("max_workers", &self.max_workers)
            .finish_non_exhaustive()
    }
}

struct CheckedOutWorker<'a> {
    pool: &'a OtpOraclePool,
    worker: Option<OracleWorker>,
}

impl<'a> CheckedOutWorker<'a> {
    fn worker_mut(&mut self) -> &mut OracleWorker {
        self.worker.as_mut().expect("checked-out worker is present")
    }

    fn return_healthy(mut self) {
        if let Some(worker) = self.worker.take() {
            let mut guard = self
                .pool
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.idle.push(worker);
            guard.in_use = guard.in_use.saturating_sub(1);
            self.pool.cv.notify_one();
        }
    }
}

impl Drop for CheckedOutWorker<'_> {
    fn drop(&mut self) {
        // If `return_healthy` was not called, drop the worker (killing and
        // reaping its BoundedChild process group) before releasing the slot.
        if let Some(worker) = self.worker.take() {
            drop(worker);
            let mut guard = self
                .pool
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.in_use = guard.in_use.saturating_sub(1);
            self.pool.cv.notify_one();
        }
    }
}

/// Releases an `in_use` reservation if worker spawning fails or unwinds.
struct SpawnReservation<'a> {
    pool: &'a OtpOraclePool,
    active: bool,
}

impl<'a> SpawnReservation<'a> {
    fn into_checked_out(mut self, worker: OracleWorker) -> CheckedOutWorker<'a> {
        self.active = false;
        CheckedOutWorker {
            pool: self.pool,
            worker: Some(worker),
        }
    }
}

impl Drop for SpawnReservation<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut guard = self
                .pool
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.in_use = guard.in_use.saturating_sub(1);
            self.pool.cv.notify_one();
        }
    }
}

impl Drop for OtpOraclePool {
    fn drop(&mut self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.idle.clear();
    }
}

impl OtpOraclePool {
    /// Return the process-wide shared oracle pool backed by the discovered
    /// canonical C-BEAM installation.
    ///
    /// Workers are created lazily on first use. When the host test process
    /// exits, the OS closes the loopback sockets and each Erlang worker halts
    /// immediately on socket EOF.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError`] when the pinned C-BEAM installation cannot
    /// be discovered or fails [`OtpInstallation::require_canonical_beam`].
    pub fn global() -> Result<&'static Self, OtpToolchainError> {
        static GLOBAL: OnceLock<OtpOraclePool> = OnceLock::new();
        if let Some(pool) = GLOBAL.get() {
            return Ok(pool);
        }
        let otp = OtpInstallation::discover()?;
        let pool = Self::from_installation(&otp, default_max_workers())?;
        Ok(GLOBAL.get_or_init(|| pool))
    }

    /// Create a dedicated oracle pool backed by the discovered canonical C-BEAM
    /// installation with at most `max_workers` concurrent worker processes.
    /// A `max_workers` of zero retains one worker, so the pool always has
    /// capacity to run at least one oracle at a time.
    ///
    /// Dropping the returned pool kills and reaps all idle worker process
    /// groups immediately.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError`] when the pinned C-BEAM installation cannot
    /// be discovered or fails [`OtpInstallation::require_canonical_beam`].
    pub fn new(max_workers: usize) -> Result<Self, OtpToolchainError> {
        let otp = OtpInstallation::discover()?;
        Self::from_installation(&otp, max_workers)
    }

    /// Create a dedicated oracle pool from an explicit [`OtpInstallation`]
    /// with at most `max_workers` concurrent worker processes. A
    /// `max_workers` of zero retains one worker, so the pool always has
    /// capacity to run at least one oracle at a time.
    ///
    /// Verifies [`OtpInstallation::require_canonical_beam`] before returning.
    ///
    /// # Errors
    ///
    /// Returns [`OtpToolchainError`] when `otp` is not canonical C BEAM or has
    /// no `erl` executable.
    pub fn from_installation(
        otp: &OtpInstallation,
        max_workers: usize,
    ) -> Result<Self, OtpToolchainError> {
        otp.require_canonical_beam()?;
        let erl = otp.executable("erl")?;
        Ok(Self {
            erl,
            max_workers: max_workers.max(1),
            state: Mutex::new(PoolState::default()),
            cv: Condvar::new(),
            compile_cache: Mutex::new(HashMap::new()),
        })
    }

    /// Scan, parse, and evaluate an Erlang expression sequence (ending with `.`)
    /// inside an isolated monitored process on a canonical C-BEAM worker.
    ///
    /// # Errors
    ///
    /// Returns [`OtpOracleError::Syntax`] when the expression fails to scan or
    /// parse, [`OtpOracleError::Timeout`] when evaluation exceeds `timeout`
    /// (killing and replacing the wedged worker), or a startup/IPC error if the
    /// worker could not be reached.
    pub fn eval_erl(
        &self,
        expr: &str,
        timeout: Duration,
    ) -> Result<OtpOracleOutcome, OtpOracleError> {
        let mut payload = Vec::with_capacity(1 + expr.len());
        payload.push(OP_EVAL_ERL);
        payload.extend_from_slice(expr.as_bytes());

        self.round_trip_with(&payload, timeout, true, parse_eval_reply)
    }

    /// Evaluate an Erlang expression sequence (ending with `.`) with temporary
    /// modules, extra code-path directories, and optional started OTP
    /// applications on a canonical C-BEAM worker.
    ///
    /// When `applications` is non-empty, the worker is retired after replying
    /// so started application state never leaks into subsequent pooled calls.
    ///
    /// # Errors
    ///
    /// As [`Self::eval_erl`], plus [`OtpOracleError::Protocol`] if an extra
    /// code path is not valid UTF-8 or a requested application fails to start.
    pub fn eval_erl_with_env(
        &self,
        beams: &[(&str, &[u8])],
        code_paths: &[&Path],
        applications: &[&str],
        expr: &str,
        timeout: Duration,
    ) -> Result<OtpOracleOutcome, OtpOracleError> {
        if beams.is_empty() && code_paths.is_empty() && applications.is_empty() {
            return self.eval_erl(expr, timeout);
        }
        let mut payload = Vec::with_capacity(64 + expr.len());
        payload.push(OP_EVAL_ERL_ENV);
        push_env_prefix(&mut payload, code_paths, applications, beams)?;
        push_bytes(&mut payload, expr.as_bytes(), "expression")?;

        let reusable = applications.is_empty();
        self.round_trip_with(&payload, timeout, reusable, parse_eval_reply)
    }

    /// Load any supplied `(module_name, beam_bytes)` images onto a canonical
    /// C-BEAM worker, decode `args_etf` via `binary_to_term/1`, apply
    /// `module:function(Args)` inside an isolated monitored process, and unload
    /// the temporary modules afterwards.
    ///
    /// # Errors
    ///
    /// Returns [`OtpOracleError::Timeout`] when execution exceeds `timeout`
    /// (killing and replacing the wedged worker), or a startup/IPC/protocol
    /// error if loading or communication fails.
    pub fn apply_etf(
        &self,
        beams: &[(&str, &[u8])],
        module: &str,
        function: &str,
        args_etf: &[Vec<u8>],
        timeout: Duration,
    ) -> Result<OtpOracleOutcome, OtpOracleError> {
        let mut payload = Vec::with_capacity(64);
        payload.push(OP_APPLY_ETF);
        push_u32(&mut payload, beams.len(), "beam module count")?;
        for (name, bytes) in beams {
            push_bytes(&mut payload, name.as_bytes(), "beam module name")?;
            push_bytes(&mut payload, bytes, "beam module bytes")?;
        }
        push_bytes(&mut payload, module.as_bytes(), "module name")?;
        push_bytes(&mut payload, function.as_bytes(), "function name")?;
        push_u32(&mut payload, args_etf.len(), "argument count")?;
        for arg in args_etf {
            push_bytes(&mut payload, arg, "ETF argument")?;
        }

        self.round_trip_with(&payload, timeout, true, parse_eval_reply)
    }

    /// Like [`Self::apply_etf`], additionally forwarding extra code-path
    /// directories and OTP applications to start before evaluating
    /// `module:function(Args)`.
    ///
    /// When `applications` is non-empty, the worker is retired after replying
    /// so started application state never leaks into subsequent pooled calls.
    ///
    /// # Errors
    ///
    /// As [`Self::apply_etf`], plus [`OtpOracleError::Protocol`] if an extra
    /// code path is not valid UTF-8 or a requested application fails to start.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_etf_with_env(
        &self,
        beams: &[(&str, &[u8])],
        code_paths: &[&Path],
        applications: &[&str],
        module: &str,
        function: &str,
        args_etf: &[Vec<u8>],
        timeout: Duration,
    ) -> Result<OtpOracleOutcome, OtpOracleError> {
        if code_paths.is_empty() && applications.is_empty() {
            return self.apply_etf(beams, module, function, args_etf, timeout);
        }
        let mut payload = Vec::with_capacity(96);
        payload.push(OP_APPLY_ETF_ENV);
        push_env_prefix(&mut payload, code_paths, applications, beams)?;
        push_bytes(&mut payload, module.as_bytes(), "module name")?;
        push_bytes(&mut payload, function.as_bytes(), "function name")?;
        push_u32(&mut payload, args_etf.len(), "argument count")?;
        for arg in args_etf {
            push_bytes(&mut payload, arg, "ETF argument")?;
        }

        let reusable = applications.is_empty();
        self.round_trip_with(&payload, timeout, reusable, parse_eval_reply)
    }

    /// Compile inline Erlang module source through C BEAM's `erl_scan`,
    /// `erl_parse:parse_form/1`, and
    /// `compile:forms(Forms, [binary, return_errors, deterministic])`.
    ///
    /// This is a forms pipeline over already-supplied text: it does not run
    /// the source-file preprocessor (`epp`), so include directives and
    /// `-define` macro definitions are not processed. Source is compiled
    /// exactly as scanned.
    ///
    /// Successful compilations are cached in memory by
    /// `SHA-256(PINNED_OTP_VERSION || source)`.
    ///
    /// # Errors
    ///
    /// Returns [`OtpOracleError::Syntax`] or [`OtpOracleError::Compile`] when
    /// OTP rejects the source, [`OtpOracleError::Timeout`] when compilation
    /// exceeds `timeout`, or a startup/IPC error if the worker fails.
    pub fn compile_erl(
        &self,
        source: &str,
        timeout: Duration,
    ) -> Result<OtpCompiledModule, OtpOracleError> {
        let key = sha256_chunks(&[PINNED_OTP_VERSION.as_bytes(), b"\0", source.as_bytes()]);
        if let Some(cached) = self
            .compile_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .cloned()
        {
            return Ok(cached);
        }

        let mut payload = Vec::with_capacity(1 + source.len());
        payload.push(OP_COMPILE_ERL);
        payload.extend_from_slice(source.as_bytes());

        let compiled = self.round_trip_with(&payload, timeout, true, parse_compile_reply)?;
        self.compile_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, compiled.clone());
        Ok(compiled)
    }

    fn round_trip_with<T>(
        &self,
        payload: &[u8],
        timeout: Duration,
        reusable_after_ok: bool,
        parse: impl FnOnce(&[u8]) -> Result<T, OtpOracleError>,
    ) -> Result<T, OtpOracleError> {
        let deadline = checked_deadline(timeout);
        let mut checked = self.checkout(deadline, timeout)?;
        let reply = exchange_frame(&mut checked.worker_mut().stream, payload, deadline, timeout)?;
        if reply.is_empty() {
            // Dropping `checked` kills and reaps the broken worker.
            return Err(OtpOracleError::Protocol("empty reply frame".to_owned()));
        }
        let parsed = parse(&reply);
        match &parsed {
            // Only return the worker after reply framing and validation succeed
            // (or for clean application-level syntax/compile diagnostics).
            // Protocol errors, timeouts, I/O errors, or stateful app runs
            // discard the worker so subsequent requests get a clean BEAM node.
            Ok(_) | Err(OtpOracleError::Syntax(_)) | Err(OtpOracleError::Compile(_))
                if reusable_after_ok =>
            {
                checked.return_healthy();
            }
            _ => {}
        }
        parsed
    }

    fn checkout(
        &self,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<CheckedOutWorker<'_>, OtpOracleError> {
        let reservation = {
            let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(worker) = guard.idle.pop() {
                    guard.in_use += 1;
                    return Ok(CheckedOutWorker {
                        pool: self,
                        worker: Some(worker),
                    });
                }
                if guard.in_use < self.max_workers {
                    guard.in_use += 1;
                    break SpawnReservation {
                        pool: self,
                        active: true,
                    };
                }
                let now = Instant::now();
                if now >= deadline {
                    return Err(OtpOracleError::Timeout { timeout });
                }
                let remaining = deadline.saturating_duration_since(now);
                let (next_guard, _) = self
                    .cv
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next_guard;
            }
        };

        let worker = self.spawn_worker(deadline, timeout)?;
        Ok(reservation.into_checked_out(worker))
    }

    fn spawn_worker(
        &self,
        request_deadline: Instant,
        timeout: Duration,
    ) -> Result<OracleWorker, OtpOracleError> {
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|err| OtpOracleError::WorkerStartup {
                detail: format!("bind loopback listener: {err}"),
            })?;
        let port = listener
            .local_addr()
            .map_err(|err| OtpOracleError::WorkerStartup {
                detail: format!("read ephemeral listener port: {err}"),
            })?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|err| OtpOracleError::WorkerStartup {
                detail: format!("set listener nonblocking: {err}"),
            })?;

        let script = worker_bootstrap_script(port);
        let mut cmd = scrubbed_erl(&self.erl);
        cmd.args([
            "-noinput",
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            &script,
        ]);
        let mut child =
            try_spawn_bounded(&mut cmd).map_err(|err| OtpOracleError::WorkerStartup {
                detail: format!("spawn oracle erl ({}): {err}", self.erl.display()),
            })?;

        let boot_deadline = checked_deadline(WORKER_BOOT_TIMEOUT);
        let effective_deadline = boot_deadline.min(request_deadline);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    if child.try_exited() {
                        let run = child.wait(Duration::from_secs(1));
                        return Err(OtpOracleError::WorkerStartup {
                            detail: format!(
                                "oracle erl exited during boot ({}): {}",
                                run.status,
                                run.combined()
                            ),
                        });
                    }
                    let now = Instant::now();
                    if now >= effective_deadline {
                        if now >= request_deadline && request_deadline < boot_deadline {
                            return Err(OtpOracleError::Timeout { timeout });
                        }
                        let run = child.wait(Duration::from_millis(200));
                        return Err(OtpOracleError::WorkerStartup {
                            detail: format!(
                                "oracle erl did not connect back within {WORKER_BOOT_TIMEOUT:?}: {}",
                                run.combined()
                            ),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(err) => {
                    return Err(OtpOracleError::WorkerStartup {
                        detail: format!("accept oracle worker connection: {err}"),
                    });
                }
            }
        };

        stream
            .set_nonblocking(false)
            .map_err(|err| OtpOracleError::WorkerStartup {
                detail: format!("set oracle socket blocking: {err}"),
            })?;
        stream
            .set_nodelay(true)
            .map_err(|err| OtpOracleError::WorkerStartup {
                detail: format!("set TCP_NODELAY on oracle socket: {err}"),
            })?;

        Ok(OracleWorker {
            stream,
            _child: child,
        })
    }
}

fn checked_deadline(timeout: Duration) -> Instant {
    const FOREVER: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);
    let now = Instant::now();
    now.checked_add(timeout)
        .or_else(|| now.checked_add(FOREVER))
        .expect("the monotonic clock represents a century ahead")
}

fn default_max_workers() -> usize {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(DEFAULT_MAX_WORKERS)
        .min(DEFAULT_MAX_WORKERS)
}

fn push_u32(buf: &mut Vec<u8>, value: usize, label: &str) -> Result<(), OtpOracleError> {
    let value = u32::try_from(value)
        .map_err(|_| OtpOracleError::Protocol(format!("{label} exceeds u32::MAX")))?;
    buf.extend_from_slice(&value.to_be_bytes());
    Ok(())
}

fn push_bytes(buf: &mut Vec<u8>, bytes: &[u8], label: &str) -> Result<(), OtpOracleError> {
    push_u32(buf, bytes.len(), label)?;
    buf.extend_from_slice(bytes);
    Ok(())
}

fn push_env_prefix(
    buf: &mut Vec<u8>,
    code_paths: &[&Path],
    applications: &[&str],
    beams: &[(&str, &[u8])],
) -> Result<(), OtpOracleError> {
    push_u32(buf, code_paths.len(), "code path count")?;
    for path in code_paths {
        let utf8 = path.to_str().ok_or_else(|| {
            OtpOracleError::Protocol(format!(
                "oracle code path is not valid UTF-8: {}",
                path.display()
            ))
        })?;
        push_bytes(buf, utf8.as_bytes(), "code path")?;
    }
    push_u32(buf, applications.len(), "application count")?;
    for app in applications {
        push_bytes(buf, app.as_bytes(), "application name")?;
    }
    push_u32(buf, beams.len(), "beam module count")?;
    for (name, bytes) in beams {
        push_bytes(buf, name.as_bytes(), "beam module name")?;
        push_bytes(buf, bytes, "beam module bytes")?;
    }
    Ok(())
}

fn exchange_frame(
    stream: &mut TcpStream,
    payload: &[u8],
    deadline: Instant,
    timeout: Duration,
) -> Result<Vec<u8>, OtpOracleError> {
    let len = u32::try_from(payload.len())
        .map_err(|_| OtpOracleError::Protocol("request payload exceeds u32::MAX".to_owned()))?;
    write_all_until(stream, &len.to_be_bytes(), deadline, timeout)?;
    write_all_until(stream, payload, deadline, timeout)?;

    let mut header = [0u8; 4];
    read_exact_until(stream, &mut header, deadline, timeout)?;
    let reply_len = u32::from_be_bytes(header) as usize;
    if reply_len > MAX_FRAME_BYTES {
        return Err(OtpOracleError::Protocol(format!(
            "reply frame length {reply_len} exceeds cap {MAX_FRAME_BYTES}"
        )));
    }
    let mut reply = vec![0u8; reply_len];
    read_exact_until(stream, &mut reply, deadline, timeout)?;
    Ok(reply)
}

fn remaining_or_timeout(deadline: Instant, timeout: Duration) -> Result<Duration, OtpOracleError> {
    let now = Instant::now();
    if now >= deadline {
        return Err(OtpOracleError::Timeout { timeout });
    }
    Ok(deadline.saturating_duration_since(now))
}

fn write_all_until(
    stream: &mut TcpStream,
    mut buf: &[u8],
    deadline: Instant,
    timeout: Duration,
) -> Result<(), OtpOracleError> {
    while !buf.is_empty() {
        let rem = remaining_or_timeout(deadline, timeout)?;
        stream.set_write_timeout(Some(rem))?;
        match stream.write(buf) {
            Ok(0) => {
                return Err(OtpOracleError::Io(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "oracle worker closed socket while writing request",
                )));
            }
            Ok(n) => buf = &buf[n..],
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(OtpOracleError::Timeout { timeout });
            }
            Err(err) => return Err(OtpOracleError::Io(err)),
        }
    }
    Ok(())
}

fn read_exact_until(
    stream: &mut TcpStream,
    mut buf: &mut [u8],
    deadline: Instant,
    timeout: Duration,
) -> Result<(), OtpOracleError> {
    while !buf.is_empty() {
        let rem = remaining_or_timeout(deadline, timeout)?;
        stream.set_read_timeout(Some(rem))?;
        match stream.read(buf) {
            Ok(0) => {
                return Err(OtpOracleError::Io(std::io::Error::new(
                    ErrorKind::UnexpectedEof,
                    "oracle worker closed socket before sending reply",
                )));
            }
            Ok(n) => {
                let (_, rest) = buf.split_at_mut(n);
                buf = rest;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(OtpOracleError::Timeout { timeout });
            }
            Err(err) => return Err(OtpOracleError::Io(err)),
        }
    }
    Ok(())
}

fn parse_eval_reply(reply: &[u8]) -> Result<OtpOracleOutcome, OtpOracleError> {
    let (&tag, rest) = reply
        .split_first()
        .ok_or_else(|| OtpOracleError::Protocol("empty reply frame".to_owned()))?;
    match tag {
        RES_OK_VALUE => {
            if rest.first() != Some(&ETF_VERSION_MAGIC) {
                return Err(OtpOracleError::Protocol(
                    "invalid ETF v131 magic in value reply frame".to_owned(),
                ));
            }
            Ok(OtpOracleOutcome::Value(rest.to_vec()))
        }
        RES_RAISED => {
            if rest.len() < 2 {
                return Err(OtpOracleError::Protocol(
                    "truncated raised-exception frame".to_owned(),
                ));
            }
            let class_len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
            let body = &rest[2..];
            if body.len() < class_len {
                return Err(OtpOracleError::Protocol(
                    "truncated exception class in reply frame".to_owned(),
                ));
            }
            let class = String::from_utf8(body[..class_len].to_vec()).map_err(|err| {
                OtpOracleError::Protocol(format!("non-UTF-8 exception class: {err}"))
            })?;
            if !matches!(class.as_str(), "error" | "exit" | "throw") {
                return Err(OtpOracleError::Protocol(format!(
                    "unexpected exception class `{class}` in reply frame"
                )));
            }
            let reason_etf = &body[class_len..];
            if reason_etf.first() != Some(&ETF_VERSION_MAGIC) {
                return Err(OtpOracleError::Protocol(
                    "invalid ETF v131 magic in raised-exception reason".to_owned(),
                ));
            }
            Ok(OtpOracleOutcome::Raised {
                class,
                reason_etf: reason_etf.to_vec(),
            })
        }
        RES_SYNTAX_ERR => Err(OtpOracleError::Syntax(
            String::from_utf8_lossy(rest).into_owned(),
        )),
        RES_COMPILE_ERR => Err(OtpOracleError::Compile(
            String::from_utf8_lossy(rest).into_owned(),
        )),
        RES_PROTO_ERR => Err(OtpOracleError::Protocol(
            String::from_utf8_lossy(rest).into_owned(),
        )),
        other => Err(OtpOracleError::Protocol(format!(
            "unexpected eval reply tag {other}"
        ))),
    }
}

fn parse_compile_reply(reply: &[u8]) -> Result<OtpCompiledModule, OtpOracleError> {
    let (&tag, rest) = reply
        .split_first()
        .ok_or_else(|| OtpOracleError::Protocol("empty compile reply frame".to_owned()))?;
    match tag {
        RES_COMPILE_OK => {
            if rest.len() < 2 {
                return Err(OtpOracleError::Protocol(
                    "truncated compile-ok frame".to_owned(),
                ));
            }
            let mod_len = u16::from_be_bytes([rest[0], rest[1]]) as usize;
            let body = &rest[2..];
            if body.len() < mod_len {
                return Err(OtpOracleError::Protocol(
                    "truncated module name in compile-ok frame".to_owned(),
                ));
            }
            let module = String::from_utf8(body[..mod_len].to_vec()).map_err(|err| {
                OtpOracleError::Protocol(format!("non-UTF-8 compiled module name: {err}"))
            })?;
            if module.is_empty() {
                return Err(OtpOracleError::Protocol(
                    "empty module name in compile-ok frame".to_owned(),
                ));
            }
            let bytes = &body[mod_len..];
            if bytes.len() < 12 || &bytes[0..4] != b"FOR1" || &bytes[8..12] != b"BEAM" {
                return Err(OtpOracleError::Protocol(
                    "invalid BEAM container in compile-ok frame".to_owned(),
                ));
            }
            Ok(OtpCompiledModule {
                module,
                bytes: bytes.to_vec(),
            })
        }
        RES_SYNTAX_ERR => Err(OtpOracleError::Syntax(
            String::from_utf8_lossy(rest).into_owned(),
        )),
        RES_COMPILE_ERR => Err(OtpOracleError::Compile(
            String::from_utf8_lossy(rest).into_owned(),
        )),
        RES_PROTO_ERR => Err(OtpOracleError::Protocol(
            String::from_utf8_lossy(rest).into_owned(),
        )),
        other => Err(OtpOracleError::Protocol(format!(
            "unexpected compile reply tag {other}"
        ))),
    }
}

fn worker_bootstrap_script(port: u16) -> String {
    format!(
        r#"
Port = {port},
{{ok, Sock}} = gen_tcp:connect({{127,0,0,1}}, Port, [binary, {{packet, 4}}, {{active, false}}, {{nodelay, true}}]),
FmtInfo = fun
    ({{Loc, Mod, Desc}}) ->
        LocStr = case Loc of
            {{L, C}} -> io_lib:format("~p:~p", [L, C]);
            L -> io_lib:format("~p", [L])
        end,
        unicode:characters_to_binary([LocStr, ": ", Mod:format_error(Desc)]);
    (Other) ->
        unicode:characters_to_binary(io_lib:format("~p", [Other]))
end,
SplitForms = fun Split(Toks) ->
    case lists:splitwith(fun(T) -> element(1, T) =/= dot end, Toks) of
        {{[], []}} -> [];
        {{Form, [Dot | Rest]}} -> [Form ++ [Dot] | Split(Rest)];
        {{Form, []}} -> [Form]
    end
end,
ParseForms = fun PF([], Acc) -> {{ok, lists:reverse(Acc)}};
    PF([C | Rest], Acc) ->
        case erl_parse:parse_form(C) of
            {{ok, F}} -> PF(Rest, [F | Acc]);
            {{error, Info}} -> {{error, FmtInfo(Info)}}
        end
end,
ReadBytes = fun(<<Len:32/big, Data:Len/binary, Rest/binary>>) -> {{Data, Rest}} end,
ReadStrings = fun RS(0, Bin, Acc) -> {{lists:reverse(Acc), Bin}};
    RS(N, Bin, Acc) ->
        {{StrBin, Bin1}} = ReadBytes(Bin),
        RS(N - 1, Bin1, [StrBin | Acc])
end,
ReadBeams = fun RB(0, Bin, Acc) -> {{lists:reverse(Acc), Bin}};
    RB(N, Bin, Acc) ->
        {{Name, Bin1}} = ReadBytes(Bin),
        {{Code, Bin2}} = ReadBytes(Bin1),
        RB(N - 1, Bin2, [{{Name, Code}} | Acc])
end,
ReadArgs = fun RA(0, Bin, Acc) -> {{lists:reverse(Acc), Bin}};
    RA(N, Bin, Acc) ->
        {{ArgBin, Bin1}} = ReadBytes(Bin),
        RA(N - 1, Bin1, [binary_to_term(ArgBin) | Acc])
end,
RunIsolated = fun(Fun) ->
    Parent = self(),
    {{Pid, Ref}} = spawn_monitor(fun() ->
        try Fun() of
            Val -> Parent ! {{oracle_done, self(), {{ok, erlang:term_to_binary(Val, [deterministic])}}}}
        catch
            Class:Reason ->
                Parent ! {{oracle_done, self(), {{raised, atom_to_binary(Class, utf8), erlang:term_to_binary(Reason, [deterministic])}}}}
        end
    end),
    receive
        {{oracle_done, Pid, Res}} ->
            receive {{'DOWN', Ref, process, Pid, _}} -> ok end,
            Res;
        {{'DOWN', Ref, process, Pid, Reason}} ->
            {{raised, <<"exit">>, erlang:term_to_binary(Reason, [deterministic])}}
    end
end,
WithEnv = fun(PathBins, AppBins, Beams, BodyFun) ->
    OrigPath = code:get_path(),
    ExtraPaths = [P || P <- [unicode:characters_to_list(B) || B <- PathBins], not lists:member(P, OrigPath)],
    lists:foreach(fun(P) -> code:add_pathz(P) end, ExtraPaths),
    PreLoaded = case ExtraPaths of
        [] -> [];
        _ -> [M || {{M, _}} <- code:all_loaded()]
    end,
    LoadRes = lists:foldl(fun
        ({{NameBin, CodeBin}}, {{ok, Loaded}}) ->
            ModAtom = binary_to_atom(NameBin, utf8),
            code:purge(ModAtom),
            code:delete(ModAtom),
            code:purge(ModAtom),
            case code:load_binary(ModAtom, atom_to_list(ModAtom) ++ ".beam", CodeBin) of
                {{module, ModAtom}} -> {{ok, [ModAtom | Loaded]}};
                {{error, Err}} -> {{error, {{Err, Loaded}}}}
            end;
        (_, Err) -> Err
    end, {{ok, []}}, Beams),
    Cleanup = fun(Loaded) ->
        lists:foreach(fun(M) -> code:purge(M), code:delete(M), code:purge(M) end, Loaded),
        case ExtraPaths of
            [] -> ok;
            _ ->
                lists:foreach(fun({{M, _}}) ->
                    case lists:member(M, PreLoaded) orelse code:is_sticky(M) of
                        true -> ok;
                        false -> code:purge(M), code:delete(M), code:purge(M)
                    end
                end, code:all_loaded()),
                code:set_path(OrigPath)
        end
    end,
    case LoadRes of
        {{ok, Loaded}} ->
            AppRes = lists:foldl(fun
                (AppBin, ok) ->
                    AppAtom = binary_to_atom(AppBin, utf8),
                    case application:ensure_all_started(AppAtom) of
                        {{ok, _}} -> ok;
                        {{error, Reason}} -> {{error, {{AppAtom, Reason}}}}
                    end;
                (_, Err) -> Err
            end, ok, AppBins),
            case AppRes of
                ok ->
                    Out = BodyFun(),
                    Cleanup(Loaded),
                    Out;
                {{error, {{AppAtom, Reason}}}} ->
                    Cleanup(Loaded),
                    Msg = unicode:characters_to_binary(io_lib:format("application:ensure_all_started(~p) failed: ~p", [AppAtom, Reason])),
                    {{proto_err, Msg}}
            end;
        {{error, {{Err, Loaded}}}} ->
            Cleanup(Loaded),
            Msg = unicode:characters_to_binary(io_lib:format("code:load_binary failed: ~p", [Err])),
            {{proto_err, Msg}}
    end
end,
SendOutcome = fun
    ({{ok, ValBin}}) ->
        gen_tcp:send(Sock, <<0, ValBin/binary>>);
    ({{raised, ClassBin, ReasonBin}}) ->
        gen_tcp:send(Sock, <<1, (byte_size(ClassBin)):16/big, ClassBin/binary, ReasonBin/binary>>)
end,
Loop = fun L() ->
    case gen_tcp:recv(Sock, 0) of
        {{ok, <<1, SrcBin/binary>>}} ->
            case erl_scan:string(unicode:characters_to_list(SrcBin)) of
                {{ok, Ts, _}} ->
                    case erl_parse:parse_exprs(Ts) of
                        {{ok, Exprs}} ->
                            Res = RunIsolated(fun() -> {{value, V, _}} = erl_eval:exprs(Exprs, []), V end),
                            ok = SendOutcome(Res);
                        {{error, Info}} ->
                            ok = gen_tcp:send(Sock, <<3, (FmtInfo(Info))/binary>>)
                    end;
                {{error, Info, _}} ->
                    ok = gen_tcp:send(Sock, <<3, (FmtInfo(Info))/binary>>)
            end,
            L();
        {{ok, <<2, BeamCount:32/big, Rest0/binary>>}} ->
            {{Beams, Rest1}} = ReadBeams(BeamCount, Rest0, []),
            {{ModBin, Rest2}} = ReadBytes(Rest1),
            {{FunBin, Rest3}} = ReadBytes(Rest2),
            <<ArgCount:32/big, Rest4/binary>> = Rest3,
            {{Args, <<>>}} = ReadArgs(ArgCount, Rest4, []),
            LoadRes = lists:foldl(fun
                ({{NameBin, CodeBin}}, {{ok, Loaded}}) ->
                    ModAtom = binary_to_atom(NameBin, utf8),
                    code:purge(ModAtom),
                    code:delete(ModAtom),
                    code:purge(ModAtom),
                    case code:load_binary(ModAtom, atom_to_list(ModAtom) ++ ".beam", CodeBin) of
                        {{module, ModAtom}} -> {{ok, [ModAtom | Loaded]}};
                        {{error, Err}} -> {{error, {{Err, Loaded}}}}
                    end;
                (_, Err) -> Err
            end, {{ok, []}}, Beams),
            case LoadRes of
                {{ok, Loaded}} ->
                    Mod = binary_to_atom(ModBin, utf8),
                    Fun = binary_to_atom(FunBin, utf8),
                    Res = RunIsolated(fun() -> apply(Mod, Fun, Args) end),
                    lists:foreach(fun(M) -> code:purge(M), code:delete(M), code:purge(M) end, Loaded),
                    ok = SendOutcome(Res);
                {{error, {{Err, Loaded}}}} ->
                    lists:foreach(fun(M) -> code:purge(M), code:delete(M), code:purge(M) end, Loaded),
                    Msg = unicode:characters_to_binary(io_lib:format("code:load_binary failed: ~p", [Err])),
                    ok = gen_tcp:send(Sock, <<5, Msg/binary>>)
            end,
            L();
        {{ok, <<3, SrcBin/binary>>}} ->
            case erl_scan:string(unicode:characters_to_list(SrcBin)) of
                {{ok, Ts, _}} ->
                    case ParseForms(SplitForms(Ts), []) of
                        {{ok, Forms}} ->
                            case compile:forms(Forms, [binary, return_errors, deterministic]) of
                                {{ok, Mod, Bin}} ->
                                    ModBin = atom_to_binary(Mod, utf8),
                                    ok = gen_tcp:send(Sock, <<2, (byte_size(ModBin)):16/big, ModBin/binary, Bin/binary>>);
                                {{error, Errors, _Warnings}} ->
                                    Lines = [FmtInfo(I) || {{_File, Infos}} <- Errors, I <- Infos],
                                    Msg = unicode:characters_to_binary(lists:join(<<"\n">>, Lines)),
                                    ok = gen_tcp:send(Sock, <<4, Msg/binary>>);
                                Other ->
                                    Msg = unicode:characters_to_binary(io_lib:format("~p", [Other])),
                                    ok = gen_tcp:send(Sock, <<4, Msg/binary>>)
                            end;
                        {{error, Msg}} ->
                            ok = gen_tcp:send(Sock, <<3, Msg/binary>>)
                    end;
                {{error, Info, _}} ->
                    ok = gen_tcp:send(Sock, <<3, (FmtInfo(Info))/binary>>)
            end,
            L();
        {{ok, <<4, PathCount:32/big, E0/binary>>}} ->
            {{PathBins, E1}} = ReadStrings(PathCount, E0, []),
            <<AppCount:32/big, E2/binary>> = E1,
            {{AppBins, E3}} = ReadStrings(AppCount, E2, []),
            <<BeamCount:32/big, E4/binary>> = E3,
            {{Beams, E5}} = ReadBeams(BeamCount, E4, []),
            {{ModBin, E6}} = ReadBytes(E5),
            {{FunBin, E7}} = ReadBytes(E6),
            <<ArgCount:32/big, E8/binary>> = E7,
            {{Args, <<>>}} = ReadArgs(ArgCount, E8, []),
            case WithEnv(PathBins, AppBins, Beams, fun() ->
                Mod = binary_to_atom(ModBin, utf8),
                Fun = binary_to_atom(FunBin, utf8),
                {{outcome, RunIsolated(fun() -> apply(Mod, Fun, Args) end)}}
            end) of
                {{outcome, Res}} -> ok = SendOutcome(Res);
                {{proto_err, Msg}} -> ok = gen_tcp:send(Sock, <<5, Msg/binary>>)
            end,
            L();
        {{ok, <<5, PathCount:32/big, E0/binary>>}} ->
            {{PathBins, E1}} = ReadStrings(PathCount, E0, []),
            <<AppCount:32/big, E2/binary>> = E1,
            {{AppBins, E3}} = ReadStrings(AppCount, E2, []),
            <<BeamCount:32/big, E4/binary>> = E3,
            {{Beams, E5}} = ReadBeams(BeamCount, E4, []),
            {{SrcBin, <<>>}} = ReadBytes(E5),
            case erl_scan:string(unicode:characters_to_list(SrcBin)) of
                {{ok, Ts, _}} ->
                    case erl_parse:parse_exprs(Ts) of
                        {{ok, Exprs}} ->
                            case WithEnv(PathBins, AppBins, Beams, fun() ->
                                {{outcome, RunIsolated(fun() -> {{value, V, _}} = erl_eval:exprs(Exprs, []), V end)}}
                            end) of
                                {{outcome, Res}} -> ok = SendOutcome(Res);
                                {{proto_err, Msg}} -> ok = gen_tcp:send(Sock, <<5, Msg/binary>>)
                            end;
                        {{error, Info}} ->
                            ok = gen_tcp:send(Sock, <<3, (FmtInfo(Info))/binary>>)
                    end;
                {{error, Info, _}} ->
                    ok = gen_tcp:send(Sock, <<3, (FmtInfo(Info))/binary>>)
            end,
            L();
        {{ok, _Unknown}} ->
            ok = gen_tcp:send(Sock, <<5, "unknown opcode">>),
            L();
        {{error, _}} ->
            halt(0)
    end
end,
Loop().
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn checked_deadline_handles_duration_max_without_panicking() {
        let deadline = checked_deadline(Duration::MAX);
        assert!(deadline > Instant::now());
    }

    #[test]
    fn spawn_worker_propagates_missing_binary_as_worker_startup_error() {
        let pool = OtpOraclePool {
            erl: PathBuf::from("/nonexistent/dreamvm-missing-erl-binary"),
            max_workers: 1,
            state: Mutex::new(PoolState::default()),
            cv: Condvar::new(),
            compile_cache: Mutex::new(HashMap::new()),
        };
        let err = pool
            .eval_erl("1 + 1.", Duration::from_secs(2))
            .expect_err("missing erl executable must return WorkerStartup error, not panic");
        assert!(
            matches!(err, OtpOracleError::WorkerStartup { ref detail } if detail.contains("spawn oracle erl")),
            "expected WorkerStartup, got {err:?}"
        );
        // Reservation must be released cleanly on spawn failure.
        let guard = pool.state.lock().unwrap();
        assert_eq!(guard.in_use, 0);
        assert!(guard.idle.is_empty());
    }

    #[test]
    fn corrupt_reply_discards_worker_instead_of_returning_it_to_pool() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock worker");
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept client");
            let mut hdr = [0u8; 4];
            sock.read_exact(&mut hdr).expect("read req hdr");
            let req_len = u32::from_be_bytes(hdr) as usize;
            let mut req = vec![0u8; req_len];
            sock.read_exact(&mut req).expect("read req body");
            // Reply with RES_OK_VALUE but bogus non-ETF payload (magic != 131).
            let bad_reply = [RES_OK_VALUE, 0x00, 0xFF];
            let len = (bad_reply.len() as u32).to_be_bytes();
            sock.write_all(&len).unwrap();
            sock.write_all(&bad_reply).unwrap();
        });

        let stream = TcpStream::connect(addr).expect("connect mock worker");
        let mut sleep_cmd = Command::new("/bin/sh");
        sleep_cmd.args(["-c", "sleep 30"]);
        let child = try_spawn_bounded(&mut sleep_cmd).expect("spawn dummy child");

        let pool = OtpOraclePool {
            erl: PathBuf::from("/nonexistent/should-not-spawn"),
            max_workers: 1,
            state: Mutex::new(PoolState {
                idle: vec![OracleWorker {
                    stream,
                    _child: child,
                }],
                in_use: 0,
            }),
            cv: Condvar::new(),
            compile_cache: Mutex::new(HashMap::new()),
        };

        let err = pool
            .eval_erl("1 + 1.", Duration::from_secs(2))
            .expect_err("corrupt reply frame must return Protocol error");
        assert!(
            matches!(err, OtpOracleError::Protocol(_)),
            "expected Protocol error, got {err:?}"
        );
        server.join().expect("mock server thread finishes");

        let guard = pool.state.lock().unwrap();
        assert_eq!(guard.in_use, 0, "worker slot must be released");
        assert!(
            guard.idle.is_empty(),
            "corrupted worker must be discarded, not returned to idle pool"
        );
    }

    #[test]
    fn single_deadline_spans_checkout_wait_and_round_trip() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock worker");
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept client");
            let mut hdr = [0u8; 4];
            if sock.read_exact(&mut hdr).is_err() {
                return;
            }
            let req_len = u32::from_be_bytes(hdr) as usize;
            let mut req = vec![0u8; req_len];
            if sock.read_exact(&mut req).is_err() {
                return;
            }
            // Hold the reply longer than the remaining post-checkout budget.
            std::thread::sleep(Duration::from_millis(250));
            let ok_reply = [RES_OK_VALUE, ETF_VERSION_MAGIC, 97, 1];
            let len = (ok_reply.len() as u32).to_be_bytes();
            let _ = sock.write_all(&len);
            let _ = sock.write_all(&ok_reply);
        });

        let stream = TcpStream::connect(addr).expect("connect mock worker");
        let mut sleep_cmd = Command::new("/bin/sh");
        sleep_cmd.args(["-c", "sleep 30"]);
        let child = try_spawn_bounded(&mut sleep_cmd).expect("spawn dummy child");

        // Start with the single slot occupied (`in_use = 1`, `idle = []`),
        // then release the worker after 120 ms while the caller has a 200 ms
        // total timeout. A fresh 200 ms post-checkout timeout would wait up to
        // ~320 ms and succeed; a shared deadline times out near 200 ms.
        let pool = std::sync::Arc::new(OtpOraclePool {
            erl: PathBuf::from("/nonexistent/should-not-spawn"),
            max_workers: 1,
            state: Mutex::new(PoolState {
                idle: Vec::new(),
                in_use: 1,
            }),
            cv: Condvar::new(),
            compile_cache: Mutex::new(HashMap::new()),
        });

        let pool_release = std::sync::Arc::clone(&pool);
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            let mut guard = pool_release.state.lock().unwrap();
            guard.idle.push(OracleWorker {
                stream,
                _child: child,
            });
            guard.in_use = 0;
            pool_release.cv.notify_one();
        });

        let started = Instant::now();
        let err = pool
            .eval_erl("1.", Duration::from_millis(200))
            .expect_err("shared checkout + round_trip deadline must time out");
        let elapsed = started.elapsed();
        assert!(
            matches!(err, OtpOracleError::Timeout { timeout } if timeout == Duration::from_millis(200)),
            "expected Timeout(200ms), got {err:?}"
        );
        assert!(
            elapsed < Duration::from_millis(320),
            "total elapsed {elapsed:?} should track the shared 200 ms deadline"
        );
        releaser.join().expect("releaser joins");
        server.join().expect("mock server joins");
    }

    #[test]
    fn parse_replies_validate_etf_and_beam_framing() {
        assert!(matches!(
            parse_eval_reply(&[RES_OK_VALUE, 0x01]),
            Err(OtpOracleError::Protocol(_))
        ));
        assert!(matches!(
            parse_eval_reply(&[RES_RAISED, 0, 5, b'b', b'o', b'g', b'u', b's', 131, 97, 1]),
            Err(OtpOracleError::Protocol(_))
        ));
        assert!(matches!(
            parse_eval_reply(&[RES_RAISED, 0, 5, b'e', b'r', b'r', b'o', b'r', 0x00]),
            Err(OtpOracleError::Protocol(_))
        ));
        assert!(matches!(
            parse_compile_reply(&[RES_COMPILE_OK, 0, 1, b'm', b'N', b'O', b'P', b'E']),
            Err(OtpOracleError::Protocol(_))
        ));
    }
}

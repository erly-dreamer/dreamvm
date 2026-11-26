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
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use crate::toolchain::bounded::{BoundedChild, spawn_bounded};
use crate::toolchain::sha256::sha256_chunks;
use crate::toolchain::{OtpInstallation, OtpToolchainError, PINNED_OTP_VERSION, scrubbed_erl};

/// Maximum workers spawned by [`OtpOraclePool::global`].
const DEFAULT_MAX_WORKERS: usize = 4;

/// Maximum time to wait for a newly spawned C-BEAM worker to connect back.
const WORKER_BOOT_TIMEOUT: Duration = Duration::from_secs(15);

/// Sanity bound on a single `{packet, 4}` response frame (64 MiB).
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

const OP_EVAL_ERL: u8 = 1;
const OP_APPLY_ETF: u8 = 2;
const OP_COMPILE_ERL: u8 = 3;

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

        let reply = self.round_trip(&payload, timeout)?;
        parse_eval_reply(&reply)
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

        let reply = self.round_trip(&payload, timeout)?;
        parse_eval_reply(&reply)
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

        let reply = self.round_trip(&payload, timeout)?;
        let compiled = parse_compile_reply(&reply)?;
        self.compile_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key, compiled.clone());
        Ok(compiled)
    }

    fn round_trip(&self, payload: &[u8], timeout: Duration) -> Result<Vec<u8>, OtpOracleError> {
        let mut checked = self.checkout(timeout)?;
        let deadline = Instant::now() + timeout;
        let result = exchange_frame(&mut checked.worker_mut().stream, payload, deadline, timeout);
        match result {
            Ok(reply) => {
                // Only protocol-corrupt frames discard the worker; valid
                // application replies (values, exceptions, syntax/compile
                // diagnostics) leave the worker clean and reusable.
                if reply.is_empty() {
                    return Err(OtpOracleError::Protocol("empty reply frame".to_owned()));
                }
                checked.return_healthy();
                Ok(reply)
            }
            Err(error) => {
                // Dropping `checked` kills and reaps the wedged/broken worker.
                Err(error)
            }
        }
    }

    fn checkout(&self, wait_timeout: Duration) -> Result<CheckedOutWorker<'_>, OtpOracleError> {
        let deadline = Instant::now() + wait_timeout;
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
                    return Err(OtpOracleError::Timeout {
                        timeout: wait_timeout,
                    });
                }
                let remaining = deadline.saturating_duration_since(now);
                let (next_guard, _) = self
                    .cv
                    .wait_timeout(guard, remaining)
                    .unwrap_or_else(PoisonError::into_inner);
                guard = next_guard;
            }
        };

        let worker = self.spawn_worker()?;
        Ok(reservation.into_checked_out(worker))
    }

    fn spawn_worker(&self) -> Result<OracleWorker, OtpOracleError> {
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
        let mut child = spawn_bounded(&mut cmd);

        let deadline = Instant::now() + WORKER_BOOT_TIMEOUT;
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
                    if Instant::now() >= deadline {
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
        RES_OK_VALUE => Ok(OtpOracleOutcome::Value(rest.to_vec())),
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
            let reason_etf = body[class_len..].to_vec();
            Ok(OtpOracleOutcome::Raised { class, reason_etf })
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
            let bytes = body[mod_len..].to_vec();
            Ok(OtpCompiledModule { module, bytes })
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

//! `FileLive` connection type and BIF wrappers.

use std::time::{Duration, Instant};

use rizer_erldist::{DistEvent, DistMessage, HandshakeIdentity, PeerInfo};
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_etf::Term;
use rizer_file::{
    FileInfo, RpcEnvelope, encode_list_dir_call, encode_read_file_call, encode_read_file_info_call,
    parse_list_dir_reply, parse_read_file_info_reply, parse_read_file_reply,
};
use rizer_rpc::{LocalCaller, PendingId, Rpc, Status};
use rizer_symbols::NodeName;

use crate::error::FileLiveError;

/// Default cap for `read_file`: 16 MiB.
///
/// This is a correctness bound, not a security limit. It prevents accidentally
/// consuming unbounded heap when reading a large file. Use
/// [`FileLive::read_file_with_max`] to override.
pub const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;

pub(crate) const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// A live connection to a remote BEAM node for file-system inspection.
///
/// Wraps `file:read_file/1`, `file:list_dir/1`, and
/// `file:read_file_info/1` via the BEAM distribution protocol.
///
/// Generic over the control-plane adapter so tests can substitute a
/// recording mock; production code uses the default [`DistConnection`]
/// adapter via [`FileLive::connect`].
pub struct FileLive<A: Adapter = DistConnection> {
    adapter: A,
    rpc: Rpc,
    peer_info: PeerInfo,
    rpc_timeout: Duration,
}

impl FileLive<DistConnection> {
    /// Connect to a remote BEAM node and prepare for file-system queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the [`Rpc`] state machine.
    ///
    /// Entry point: standalone Mode-A consumer per ADR 0022. The identity
    /// is fabricated (`LocalCaller::try_from(local)`); no `rizer-node` needed.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, FileLiveError> {
        let conn = rizer_erldist_blocking::connect(local, peer, cookie, options)
            .map_err(FileLiveError::Connect)?;
        let peer_info = conn.peer().clone();
        let lc = LocalCaller::try_from(local)
            .expect("caller-supplied HandshakeIdentity must carry non-zero creation for distribution-tier RPC");
        let rpc = Rpc::new(lc, false);
        Ok(Self {
            adapter: conn,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        })
    }
}

impl<A: Adapter> FileLive<A> {
    /// Build a `FileLive` from caller-supplied parts.
    ///
    /// First-class entry point for non-default transports (TLS, bespoke
    /// adapters) and for tests using `MockAdapter`. Production code that
    /// wants plaintext dist uses [`FileLive::connect`].
    ///
    /// Per ADR 0024, `with_node` is the upcoming entry point for sharing an
    /// existing `rizer-node` adapter; `with_adapter` is the current
    /// low-level building block.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self {
            adapter,
            rpc,
            peer_info,
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
        }
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`FileLiveError::RpcTimeout`]).
    /// Defaults to [`DEFAULT_RPC_TIMEOUT`] (5s).
    pub fn rpc_timeout(&self) -> Duration {
        self.rpc_timeout
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.rpc_timeout = timeout;
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        &self.peer_info
    }

    /// Explicit close. Equivalent to letting `FileLive` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        drop(self);
    }

    // ----- read_file -----

    /// Read a remote file via `file:read_file(Path)`.
    ///
    /// Returns the raw byte contents on success. Applies a default cap of
    /// [`DEFAULT_MAX_BYTES`] (16 MiB). Use [`read_file_with_max`] to
    /// override the cap.
    ///
    /// Returns `Err(FileLiveError::Codec(FileError::Posix { reason: Enoent }))` when
    /// the file does not exist.
    ///
    /// Reference: `kernel/src/file.erl:1075-1076`.
    ///
    /// [`read_file_with_max`]: FileLive::read_file_with_max
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>, FileLiveError> {
        self.read_file_with_max(path, DEFAULT_MAX_BYTES)
    }

    /// Read a remote file via `file:read_file(Path)` with an explicit byte cap.
    ///
    /// Use this when you know the file size is bounded by something other than
    /// the 16 MiB default. The cap is enforced after the file is fetched, so
    /// network I/O still occurs for the full file even if `max_bytes` is
    /// smaller than the file size.
    ///
    /// Returns `Err(FileLiveError::Codec(FileError::FileTooLarge { .. }))` when
    /// the binary exceeds `max_bytes`.
    ///
    /// Reference: `kernel/src/file.erl:1075-1076`.
    pub fn read_file_with_max(
        &mut self,
        path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FileLiveError> {
        let env = encode_read_file_call(path);
        let reply = self.run_rpc(env)?;
        parse_read_file_reply(reply, Some(max_bytes)).map_err(Into::into)
    }

    // ----- list_dir -----

    /// List the entries in a remote directory via `file:list_dir(Dir)`.
    ///
    /// Returns the list of filenames (decoded from charlists to `String`s).
    /// OTP's `list_dir/1` does not include `.` or `..`.
    ///
    /// Returns `Err(FileLiveError::Codec(FileError::Posix { reason: Enoent }))` when
    /// the directory does not exist, or `Enotdir` when `Dir` is not a
    /// directory.
    ///
    /// Reference: `kernel/src/file.erl:1044-1045`.
    pub fn list_dir(&mut self, path: &str) -> Result<Vec<String>, FileLiveError> {
        let env = encode_list_dir_call(path);
        let reply = self.run_rpc(env)?;
        parse_list_dir_reply(reply).map_err(Into::into)
    }

    // ----- read_file_info -----

    /// Stat a remote file via `file:read_file_info(Path)`.
    ///
    /// Returns a [`FileInfo`] mirroring the `#file_info{}` record. Time
    /// fields use the local calendar tuple form (`{{Y,M,D},{H,Mi,S}}`),
    /// which is OTP's default for the one-argument form.
    ///
    /// Returns `Err(FileLiveError::Codec(FileError::Posix { reason: Enoent }))` when
    /// the path does not exist.
    ///
    /// Reference: `kernel/src/file.erl:665-666`.
    pub fn read_file_info(&mut self, path: &str) -> Result<FileInfo, FileLiveError> {
        let env = encode_read_file_info_call(path);
        let reply = self.run_rpc(env)?;
        parse_read_file_info_reply(reply).map_err(Into::into)
    }

    // ----- internal -----

    /// Drive one RPC round-trip through the adapter.
    fn run_rpc(&mut self, env: RpcEnvelope) -> Result<Term, FileLiveError> {
        let RpcEnvelope {
            module,
            function,
            args,
            label,
        } = env;
        let (pending_id, msg) = self.rpc.call(module, function, args);
        send_msg(&mut self.adapter, msg)?;
        drive_pending(
            &mut self.adapter,
            &mut self.rpc,
            pending_id,
            label,
            self.rpc_timeout,
        )
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn send_msg<A: Adapter>(adapter: &mut A, msg: DistMessage) -> Result<(), FileLiveError> {
    adapter
        .send(msg)
        .map_err(|e| FileLiveError::Adapter(Box::new(e)))
}

fn poll_events<A: Adapter>(
    adapter: &mut A,
    timeout: Duration,
) -> Result<Vec<DistEvent>, FileLiveError> {
    adapter
        .poll(timeout)
        .map_err(|e| FileLiveError::Adapter(Box::new(e)))
}

fn drive_pending<A: Adapter>(
    adapter: &mut A,
    rpc: &mut Rpc,
    pending_id: PendingId,
    label: &'static str,
    rpc_timeout: Duration,
) -> Result<Term, FileLiveError> {
    let deadline = Instant::now() + rpc_timeout;
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            return Err(FileLiveError::RpcTimeout { call: label });
        }
        let events = poll_events(adapter, remaining.min(Duration::from_millis(200)))?;
        for ev in &events {
            rpc.on_event(ev);
        }
        while let Some(out) = rpc.take_outbound() {
            send_msg(adapter, out)?;
        }
        match rpc.poll(pending_id) {
            Status::Ready(reply) => return Ok(reply),
            Status::Pending => {
                if Instant::now() >= deadline {
                    return Err(FileLiveError::RpcTimeout { call: label });
                }
            }
            Status::Unknown => return Err(FileLiveError::NodeDown { call: label }),
        }
    }
}

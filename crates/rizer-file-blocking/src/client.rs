//! `FileClient` connection type and BIF wrappers.

use std::time::Duration;

use rizer_erldist::HandshakeIdentity;
use rizer_erldist::PeerInfo;
use rizer_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use rizer_file::{
    FileInfo, FileTimeFormat, encode_list_dir_call, encode_read_file_call,
    encode_read_file_info_call, encode_read_file_info_with_opts_call, parse_list_dir_reply,
    parse_read_file_info_reply, parse_read_file_reply,
};
use rizer_rpc::Rpc;
use rizer_rpc_blocking::BlockingClient;
use rizer_symbols::NodeName;

use crate::error::FileClientError;

/// Default cap for `read_file`: 16 MiB.
///
/// This is a correctness bound, not a security limit. It prevents accidentally
/// consuming unbounded heap when reading a large file. Use
/// [`FileClient::read_file_with_max`] to override.
pub const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;

/// A live connection to a remote BEAM node for file-system inspection.
///
/// Wraps `file:read_file/1`, `file:list_dir/1`, and
/// `file:read_file_info/1` via the BEAM distribution protocol.
///
/// A thin newtype over the shared [`BlockingClient`] (which owns the adapter,
/// the RPC correlation state machine, and the per-call timeout); this type
/// adds the typed file-query surface. Generic over the control-plane adapter
/// so tests can substitute a recording mock; production code uses the default
/// [`DistConnection`] adapter via [`FileClient::connect`].
pub struct FileClient<A: Adapter = DistConnection>(BlockingClient<A, FileClientError>);

impl FileClient<DistConnection> {
    /// Connect to a remote BEAM node and prepare for file-system queries.
    ///
    /// Performs the full EPMD lookup + dist handshake via
    /// [`rizer_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
    ///
    /// Entry point: standalone Mode-A consumer per ADR 0022. The identity
    /// is fabricated (`LocalCaller::try_from(local)`); no `rizer-node-blocking` needed.
    pub fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &ConnectOptions,
    ) -> Result<Self, FileClientError> {
        BlockingClient::connect(local, peer, cookie, options).map(Self)
    }
}

impl<A: Adapter> FileClient<A> {
    /// Build a `FileClient` from caller-supplied parts.
    ///
    /// First-class entry point for non-default transports (TLS, bespoke
    /// adapters) and for tests using `MockAdapter`. Production code that
    /// wants plaintext dist uses [`FileClient::connect`].
    ///
    /// Per ADR 0024, `with_node` is the upcoming entry point for sharing an
    /// existing `rizer-node-blocking` adapter; `with_adapter` is the current
    /// low-level building block.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(BlockingClient::with_adapter(adapter, rpc, peer_info))
    }

    /// The per-call RPC timeout (the round-trip deadline each query waits
    /// for a reply before returning [`FileClientError::RpcTimeout`]).
    /// Defaults to 5s.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout. Tool builders tune this to their
    /// deployment: a short timeout for interactive use, a longer one for
    /// slow operations. Applies to every subsequent query on this client.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// The validated identity of the remote peer.
    pub fn peer(&self) -> &PeerInfo {
        self.0.peer()
    }

    /// Explicit close. Equivalent to letting `FileClient` drop;
    /// surfaced for symmetry with `rizer-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- read_file -----

    /// Read a remote file via `file:read_file(Path)`.
    ///
    /// Returns the raw byte contents on success. Applies a default cap of
    /// [`DEFAULT_MAX_BYTES`] (16 MiB). Use [`read_file_with_max`] to
    /// override the cap.
    ///
    /// Returns `Err(FileClientError::Codec(FileError::Posix { reason: Enoent }))` when
    /// the file does not exist.
    ///
    /// Reference: `kernel/src/file.erl:1075-1076`.
    ///
    /// [`read_file_with_max`]: FileClient::read_file_with_max
    pub fn read_file(&mut self, path: &str) -> Result<Vec<u8>, FileClientError> {
        self.read_file_with_max(path, DEFAULT_MAX_BYTES)
    }

    /// Read a remote file via `file:read_file(Path)` with an explicit byte cap.
    ///
    /// Use this when you know the file size is bounded by something other than
    /// the 16 MiB default. The cap is enforced after the file is fetched, so
    /// network I/O still occurs for the full file even if `max_bytes` is
    /// smaller than the file size.
    ///
    /// Returns `Err(FileClientError::Codec(FileError::FileTooLarge { .. }))` when
    /// the binary exceeds `max_bytes`.
    ///
    /// Reference: `kernel/src/file.erl:1075-1076`.
    pub fn read_file_with_max(
        &mut self,
        path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FileClientError> {
        let reply = self.0.run_rpc(encode_read_file_call(path))?;
        parse_read_file_reply(reply, Some(max_bytes)).map_err(Into::into)
    }

    // ----- list_dir -----

    /// List the entries in a remote directory via `file:list_dir(Dir)`.
    ///
    /// Returns the list of filenames (decoded from charlists to `String`s).
    /// OTP's `list_dir/1` does not include `.` or `..`.
    ///
    /// Returns `Err(FileClientError::Codec(FileError::Posix { reason: Enoent }))` when
    /// the directory does not exist, or `Enotdir` when `Dir` is not a
    /// directory.
    ///
    /// Reference: `kernel/src/file.erl:1044-1045`.
    pub fn list_dir(&mut self, path: &str) -> Result<Vec<String>, FileClientError> {
        let reply = self.0.run_rpc(encode_list_dir_call(path))?;
        parse_list_dir_reply(reply).map_err(Into::into)
    }

    // ----- read_file_info -----

    /// Stat a remote file via `file:read_file_info(Path)`.
    ///
    /// Returns a [`FileInfo`] mirroring the `#file_info{}` record. Time
    /// fields use `FileTime::Calendar` (local calendar tuple form), which is
    /// OTP's default for the one-argument form.
    ///
    /// Returns `Err(FileClientError::Codec(FileError::Posix { reason: Enoent }))` when
    /// the path does not exist.
    ///
    /// Reference: `kernel/src/file.erl:665-666`.
    pub fn read_file_info(&mut self, path: &str) -> Result<FileInfo, FileClientError> {
        let reply = self.0.run_rpc(encode_read_file_info_call(path))?;
        parse_read_file_info_reply(reply).map_err(Into::into)
    }

    /// Stat a remote file via `file:read_file_info(Path, [Opts])`.
    ///
    /// Like [`read_file_info`], but allows the caller to specify the time
    /// representation via `time_format`. Use [`FileTimeFormat::Posix`] to
    /// receive POSIX epoch seconds in the `atime`, `mtime`, and `ctime`
    /// fields (`FileTime::Posix { seconds }`), which is more useful for
    /// cross-machine / cross-timezone comparisons.
    ///
    /// Returns `Err(FileClientError::Codec(FileError::Posix { reason: Enoent }))` when
    /// the path does not exist.
    ///
    /// Reference: `kernel/src/file.erl:655-666`, `file.erl:342-343`.
    ///
    /// [`read_file_info`]: FileClient::read_file_info
    pub fn read_file_info_with_opts(
        &mut self,
        path: &str,
        time_format: FileTimeFormat,
    ) -> Result<FileInfo, FileClientError> {
        let reply = self
            .0
            .run_rpc(encode_read_file_info_with_opts_call(path, time_format))?;
        parse_read_file_info_reply(reply).map_err(Into::into)
    }
}

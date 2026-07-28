//! `FileClient` connection type and BIF wrappers.

use std::time::Duration;

use erly_erldist::HandshakeIdentity;
use erly_erldist::PeerInfo;
use erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use erly_file::{
    FileInfo, FileTimeFormat, encode_list_dir_call, encode_read_file_call,
    encode_read_file_info_call, encode_read_file_info_with_opts_call, parse_list_dir_reply,
    parse_read_file_info_reply, parse_read_file_reply,
};
use erly_rpc::Rpc;
use erly_rpc_blocking::BlockingClient;
use erly_symbols::NodeName;

use crate::error::FileClientError;

/// Default cap for `read_file`: 16 MiB.
///
/// Bounds heap use when reading a file whose size is not known in advance.
/// This is a memory bound, not a defence against untrusted input. Override
/// per-call with [`FileClient::read_file_with_max`].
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
    /// [`erly_erldist_blocking::connect`], then synthesises the local
    /// caller identity for the RPC state machine.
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
    /// Constructor for sharing an existing adapter across multiple BIF families
    /// or wiring a non-default transport (TLS, bespoke). Bypasses
    /// [`FileClient::connect`] when the caller already holds an
    /// authenticated `(adapter, rpc, peer_info)` triple, letting several client
    /// constructors share a single connection without re-running EPMD lookup +
    /// dist handshake. Also the entry point tests use to drive the lifecycle
    /// through a recording `erly_otp_harness::mock::MockAdapter`.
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
    /// surfaced for symmetry with `erly-erldist-blocking::DistConnection`.
    pub fn close(self) {
        self.0.close();
    }

    // ----- read_file -----

    /// Read a remote file via `file:read_file(Path)`.
    ///
    /// Returns the raw byte contents on success. Applies a default cap of
    /// `DEFAULT_MAX_BYTES` (16 MiB). Use [`read_file_with_max`] to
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
    /// fields that OTP defines use `Some(FileTime::Calendar { .. })` (local
    /// calendar tuple form), which is OTP's default for the one-argument form.
    /// Any record field returned as the atom `undefined` is `None`.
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
    /// fields (`Some(FileTime::Posix { seconds })` when defined), which is
    /// more useful for cross-machine / cross-timezone comparisons.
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

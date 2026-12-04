//! `FileClient` connection type and BIF wrappers.

use std::time::Duration;

use crate::deps::erly_erldist::HandshakeIdentity;
use crate::deps::erly_erldist::PeerInfo;
use crate::deps::erly_erldist_blocking::{Adapter, ConnectOptions, DistConnection};
use crate::deps::erly_rpc::Rpc;
use crate::deps::erly_rpc_blocking::BlockingClient;
use crate::file::{
    FileDateTime, FileInfo, FileInfoOptions, FileTimeFormat, WriteFileOption,
    encode_change_mode_call, encode_change_owner_call, encode_change_time_call,
    encode_del_dir_call, encode_delete_call, encode_list_dir_call, encode_make_dir_call,
    encode_make_link_call, encode_make_symlink_call, encode_read_file_call,
    encode_read_file_info_call, encode_read_file_info_with_options_call, encode_read_link_call,
    encode_read_link_info_call, encode_read_link_info_with_options_call, encode_rename_call,
    encode_write_file_call, encode_write_file_with_options_call, parse_file_info_reply,
    parse_list_dir_reply, parse_mutation_reply, parse_read_file_info_reply, parse_read_file_reply,
    parse_read_link_reply,
};
use erly_symbols::NodeName;

use crate::file::blocking::error::FileClientError;
use crate::file::decoding::parse_file_info_reply_matching_format;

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
    /// Validates the local caller identity first, rejecting a zero
    /// creation before any network I/O, then performs the full EPMD
    /// lookup + dist handshake via [`erly_dist::blocking::connect`].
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
    /// through a recording `dreamvm_test_support::otp_harness::mock::MockAdapter`.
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
    /// surfaced for symmetry with `erly_dist::blocking::DistConnection`.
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
        self.read_file_info_with_options(
            path,
            FileInfoOptions {
                time_format,
                raw: false,
            },
        )
    }

    /// Stat a remote file with the complete OTP file-info option set.
    pub fn read_file_info_with_options(
        &mut self,
        path: &str,
        options: FileInfoOptions,
    ) -> Result<FileInfo, FileClientError> {
        let time_format = options.time_format;
        let reply = self
            .0
            .run_rpc(encode_read_file_info_with_options_call(path, options))?;
        parse_file_info_reply_matching_format(reply, "file:read_file_info/2", time_format)
            .map_err(Into::into)
    }

    /// Write bytes to a remote file, replacing existing contents.
    pub fn write_file(&mut self, path: &str, bytes: &[u8]) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_write_file_call(path, bytes))?;
        parse_mutation_reply(reply, "file:write_file/2").map_err(Into::into)
    }

    /// Write bytes to a remote file with typed `file:write_file/3` modes.
    pub fn write_file_with_options(
        &mut self,
        path: &str,
        bytes: &[u8],
        options: &[WriteFileOption],
    ) -> Result<(), FileClientError> {
        let reply = self
            .0
            .run_rpc(encode_write_file_with_options_call(path, bytes, options))?;
        parse_mutation_reply(reply, "file:write_file/3").map_err(Into::into)
    }

    /// Delete a remote file.
    pub fn delete(&mut self, path: &str) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_delete_call(path))?;
        parse_mutation_reply(reply, "file:delete/1").map_err(Into::into)
    }

    /// Rename or move a remote file or directory.
    pub fn rename(&mut self, source: &str, destination: &str) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_rename_call(source, destination))?;
        parse_mutation_reply(reply, "file:rename/2").map_err(Into::into)
    }

    /// Create one remote directory. Parent directories must already exist.
    pub fn make_dir(&mut self, path: &str) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_make_dir_call(path))?;
        parse_mutation_reply(reply, "file:make_dir/1").map_err(Into::into)
    }

    /// Delete an empty remote directory.
    pub fn del_dir(&mut self, path: &str) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_del_dir_call(path))?;
        parse_mutation_reply(reply, "file:del_dir/1").map_err(Into::into)
    }

    /// Change a remote file's numeric owner ID.
    pub fn change_owner(&mut self, path: &str, uid: i32) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_change_owner_call(path, uid))?;
        parse_mutation_reply(reply, "file:change_owner/2").map_err(Into::into)
    }

    /// Change a remote file's permission mode.
    pub fn change_mode(&mut self, path: &str, mode: i32) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_change_mode_call(path, mode))?;
        parse_mutation_reply(reply, "file:change_mode/2").map_err(Into::into)
    }

    /// Change a remote file's modification time.
    pub fn change_time(&mut self, path: &str, mtime: FileDateTime) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_change_time_call(path, mtime))?;
        parse_mutation_reply(reply, "file:change_time/2").map_err(Into::into)
    }

    /// Read a symbolic link target without following the link.
    pub fn read_link(&mut self, path: &str) -> Result<String, FileClientError> {
        let reply = self.0.run_rpc(encode_read_link_call(path))?;
        parse_read_link_reply(reply).map_err(Into::into)
    }

    /// Read metadata without following a symbolic link.
    pub fn read_link_info(&mut self, path: &str) -> Result<FileInfo, FileClientError> {
        let reply = self.0.run_rpc(encode_read_link_info_call(path))?;
        parse_file_info_reply(reply, "file:read_link_info/1").map_err(Into::into)
    }

    /// Read link metadata with explicit time and raw options.
    pub fn read_link_info_with_options(
        &mut self,
        path: &str,
        options: FileInfoOptions,
    ) -> Result<FileInfo, FileClientError> {
        let time_format = options.time_format;
        let reply = self
            .0
            .run_rpc(encode_read_link_info_with_options_call(path, options))?;
        parse_file_info_reply_matching_format(reply, "file:read_link_info/2", time_format)
            .map_err(Into::into)
    }

    /// Create a hard link on the remote node.
    pub fn make_link(&mut self, existing: &str, new: &str) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_make_link_call(existing, new))?;
        parse_mutation_reply(reply, "file:make_link/2").map_err(Into::into)
    }

    /// Create a symbolic link on the remote node.
    pub fn make_symlink(&mut self, existing: &str, new: &str) -> Result<(), FileClientError> {
        let reply = self.0.run_rpc(encode_make_symlink_call(existing, new))?;
        parse_mutation_reply(reply, "file:make_symlink/2").map_err(Into::into)
    }
}

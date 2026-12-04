//! Async file capability client.

use std::time::Duration;

use crate::deps::erly_erldist::{AsyncAdapter, HandshakeIdentity, PeerInfo};
use crate::deps::erly_rpc::{LocalCaller, Rpc};
use crate::deps::erly_rpc_tokio::{AsyncClient, ShutdownResult};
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

use crate::file::decoding::parse_file_info_reply_matching_format;
use crate::file::tokio::FileTokioClientError;

/// Default `read_file` response cap of 16 MiB.
pub const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Async tokio client for OTP's whole-file and path operations.
pub struct FileTokioClient<A: AsyncAdapter + Send + 'static>(
    AsyncClient<A, FileTokioClientError>,
    PeerInfo,
);

impl FileTokioClient<crate::deps::erly_erldist_tokio::DistConnection> {
    /// Connect to a remote BEAM node. A local identity with a zero
    /// creation is rejected with [`FileTokioClientError::ZeroCreation`]
    /// before any network I/O.
    pub async fn connect(
        local: &HandshakeIdentity,
        peer: &NodeName,
        cookie: &str,
        options: &crate::deps::erly_erldist_tokio::ConnectOptions,
    ) -> Result<Self, FileTokioClientError> {
        let caller = LocalCaller::try_from(local).map_err(FileTokioClientError::ZeroCreation)?;
        let connection = crate::deps::erly_erldist_tokio::connect(local, peer, cookie, options)
            .await
            .map_err(FileTokioClientError::Connect)?;
        let peer_info = connection.peer().clone();
        Ok(Self(
            AsyncClient::spawn(connection, Rpc::new(caller, false)),
            peer_info,
        ))
    }
}

impl<A: AsyncAdapter + Send + 'static> FileTokioClient<A> {
    /// Construct from an authenticated adapter, RPC state, and peer identity.
    pub fn with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self {
        Self(AsyncClient::spawn(adapter, rpc), peer_info)
    }

    /// Return the per-call RPC timeout.
    pub fn rpc_timeout(&self) -> Duration {
        self.0.rpc_timeout()
    }

    /// Set the per-call RPC timeout.
    pub fn set_rpc_timeout(&mut self, timeout: Duration) {
        self.0.set_rpc_timeout(timeout);
    }

    /// Return the validated peer identity.
    pub fn peer(&self) -> &PeerInfo {
        &self.1
    }

    /// Shut down the async driver.
    pub async fn close(self) -> ShutdownResult {
        self.0.shutdown().await
    }

    /// Read a file with the default response cap.
    pub async fn read_file(&self, path: &str) -> Result<Vec<u8>, FileTokioClientError> {
        self.read_file_with_max(path, DEFAULT_MAX_BYTES).await
    }

    /// Read a file with an explicit response cap.
    pub async fn read_file_with_max(
        &self,
        path: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FileTokioClientError> {
        let reply = self.0.run_rpc(encode_read_file_call(path)).await?;
        parse_read_file_reply(reply, Some(max_bytes)).map_err(Into::into)
    }

    /// List a directory.
    pub async fn list_dir(&self, path: &str) -> Result<Vec<String>, FileTokioClientError> {
        let reply = self.0.run_rpc(encode_list_dir_call(path)).await?;
        parse_list_dir_reply(reply).map_err(Into::into)
    }

    /// Read file metadata using OTP's default local calendar times.
    pub async fn read_file_info(&self, path: &str) -> Result<FileInfo, FileTokioClientError> {
        let reply = self.0.run_rpc(encode_read_file_info_call(path)).await?;
        parse_read_file_info_reply(reply).map_err(Into::into)
    }

    /// Read file metadata with an explicit time representation.
    pub async fn read_file_info_with_opts(
        &self,
        path: &str,
        time_format: FileTimeFormat,
    ) -> Result<FileInfo, FileTokioClientError> {
        self.read_file_info_with_options(
            path,
            FileInfoOptions {
                time_format,
                raw: false,
            },
        )
        .await
    }

    /// Read file metadata with all supported OTP options.
    pub async fn read_file_info_with_options(
        &self,
        path: &str,
        options: FileInfoOptions,
    ) -> Result<FileInfo, FileTokioClientError> {
        let time_format = options.time_format;
        let reply = self
            .0
            .run_rpc(encode_read_file_info_with_options_call(path, options))
            .await?;
        parse_file_info_reply_matching_format(reply, "file:read_file_info/2", time_format)
            .map_err(Into::into)
    }

    /// Write bytes, replacing existing contents.
    pub async fn write_file(&self, path: &str, bytes: &[u8]) -> Result<(), FileTokioClientError> {
        let reply = self.0.run_rpc(encode_write_file_call(path, bytes)).await?;
        parse_mutation_reply(reply, "file:write_file/2").map_err(Into::into)
    }

    /// Write bytes with typed `file:write_file/3` modes.
    pub async fn write_file_with_options(
        &self,
        path: &str,
        bytes: &[u8],
        options: &[WriteFileOption],
    ) -> Result<(), FileTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_write_file_with_options_call(path, bytes, options))
            .await?;
        parse_mutation_reply(reply, "file:write_file/3").map_err(Into::into)
    }

    /// Delete a file.
    pub async fn delete(&self, path: &str) -> Result<(), FileTokioClientError> {
        let reply = self.0.run_rpc(encode_delete_call(path)).await?;
        parse_mutation_reply(reply, "file:delete/1").map_err(Into::into)
    }

    /// Rename or move a path.
    pub async fn rename(
        &self,
        source: &str,
        destination: &str,
    ) -> Result<(), FileTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_rename_call(source, destination))
            .await?;
        parse_mutation_reply(reply, "file:rename/2").map_err(Into::into)
    }

    /// Create a directory.
    pub async fn make_dir(&self, path: &str) -> Result<(), FileTokioClientError> {
        let reply = self.0.run_rpc(encode_make_dir_call(path)).await?;
        parse_mutation_reply(reply, "file:make_dir/1").map_err(Into::into)
    }

    /// Delete an empty directory.
    pub async fn del_dir(&self, path: &str) -> Result<(), FileTokioClientError> {
        let reply = self.0.run_rpc(encode_del_dir_call(path)).await?;
        parse_mutation_reply(reply, "file:del_dir/1").map_err(Into::into)
    }

    /// Change a file's numeric owner ID.
    pub async fn change_owner(&self, path: &str, uid: i32) -> Result<(), FileTokioClientError> {
        let reply = self.0.run_rpc(encode_change_owner_call(path, uid)).await?;
        parse_mutation_reply(reply, "file:change_owner/2").map_err(Into::into)
    }

    /// Change permission mode bits.
    pub async fn change_mode(&self, path: &str, mode: i32) -> Result<(), FileTokioClientError> {
        let reply = self.0.run_rpc(encode_change_mode_call(path, mode)).await?;
        parse_mutation_reply(reply, "file:change_mode/2").map_err(Into::into)
    }

    /// Change modification time.
    pub async fn change_time(
        &self,
        path: &str,
        mtime: FileDateTime,
    ) -> Result<(), FileTokioClientError> {
        let reply = self.0.run_rpc(encode_change_time_call(path, mtime)).await?;
        parse_mutation_reply(reply, "file:change_time/2").map_err(Into::into)
    }

    /// Read a symbolic link target.
    pub async fn read_link(&self, path: &str) -> Result<String, FileTokioClientError> {
        let reply = self.0.run_rpc(encode_read_link_call(path)).await?;
        parse_read_link_reply(reply).map_err(Into::into)
    }

    /// Read metadata without following a symbolic link.
    pub async fn read_link_info(&self, path: &str) -> Result<FileInfo, FileTokioClientError> {
        let reply = self.0.run_rpc(encode_read_link_info_call(path)).await?;
        parse_file_info_reply(reply, "file:read_link_info/1").map_err(Into::into)
    }

    /// Read link metadata with explicit file-info options.
    pub async fn read_link_info_with_options(
        &self,
        path: &str,
        options: FileInfoOptions,
    ) -> Result<FileInfo, FileTokioClientError> {
        let time_format = options.time_format;
        let reply = self
            .0
            .run_rpc(encode_read_link_info_with_options_call(path, options))
            .await?;
        parse_file_info_reply_matching_format(reply, "file:read_link_info/2", time_format)
            .map_err(Into::into)
    }

    /// Create a hard link.
    pub async fn make_link(&self, existing: &str, new: &str) -> Result<(), FileTokioClientError> {
        let reply = self.0.run_rpc(encode_make_link_call(existing, new)).await?;
        parse_mutation_reply(reply, "file:make_link/2").map_err(Into::into)
    }

    /// Create a symbolic link.
    pub async fn make_symlink(
        &self,
        existing: &str,
        new: &str,
    ) -> Result<(), FileTokioClientError> {
        let reply = self
            .0
            .run_rpc(encode_make_symlink_call(existing, new))
            .await?;
        parse_mutation_reply(reply, "file:make_symlink/2").map_err(Into::into)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
    use erly_symbols::NodeName;

    use super::*;

    /// A local identity with creation 0 is rejected with `ZeroCreation`
    /// before any transport setup: no EPMD lookup or handshake runs, so
    /// an unreachable peer cannot preempt the local-identity error.
    #[tokio::test]
    async fn connect_rejects_zero_creation_before_transport_setup() {
        let local = HandshakeIdentity::new(
            NodeName::parse("erly@127.0.0.1").expect("valid node name"),
            0,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        let peer = NodeName::parse("nosuchpeer@127.0.0.1").expect("valid node name");
        let result = FileTokioClient::connect(
            &local,
            &peer,
            "cookie",
            &crate::deps::erly_erldist_tokio::ConnectOptions::default(),
        )
        .await;
        let Err(err) = result else {
            panic!("expected ZeroCreation before transport setup, got Ok");
        };
        assert!(
            matches!(err, FileTokioClientError::ZeroCreation(_)),
            "expected ZeroCreation before transport setup, got {err:?}"
        );
    }
}

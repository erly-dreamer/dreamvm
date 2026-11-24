//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP `file` queries.

use erly_etf::Term;

use super::{
    FileError, FileInfo, FileInfoOptions, encode_list_dir_call, encode_read_file_call,
    encode_read_file_info_with_options_call, encode_read_link_call,
    encode_read_link_info_with_options_call, parse_file_info_reply, parse_list_dir_reply,
    parse_read_file_reply, parse_read_link_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};

/// Typed `file:read_file(Path)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadFile {
    /// File path on the remote node.
    pub path: String,
}

impl RpcCall for ReadFile {
    type Output = Vec<u8>;
    type Error = FileError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_read_file_call(&self.path))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_read_file_reply(reply, None)
    }
}

/// Typed `file:list_dir(Path)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListDir {
    /// Directory path on the remote node.
    pub path: String,
}

impl RpcCall for ListDir {
    type Output = Vec<String>;
    type Error = FileError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_list_dir_call(&self.path))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_list_dir_reply(reply)
    }
}

/// Typed `file:read_file_info(Path, Options)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadFileInfo {
    /// Target path on the remote node.
    pub path: String,
    /// Query options.
    pub options: FileInfoOptions,
}

impl RpcCall for ReadFileInfo {
    type Output = FileInfo;
    type Error = FileError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_read_file_info_with_options_call(
            &self.path,
            self.options,
        ))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_file_info_reply(reply, "file:read_file_info")
    }
}

/// Typed `file:read_link_info(Path, Options)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadLinkInfo {
    /// Target symlink path on the remote node.
    pub path: String,
    /// Query options.
    pub options: FileInfoOptions,
}

impl RpcCall for ReadLinkInfo {
    type Output = FileInfo;
    type Error = FileError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_read_link_info_with_options_call(
            &self.path,
            self.options,
        ))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_file_info_reply(reply, "file:read_link_info")
    }
}

/// Typed `file:read_link(Path)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadLink {
    /// Target symlink path on the remote node.
    pub path: String,
}

impl RpcCall for ReadLink {
    type Output = String;
    type Error = FileError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_read_link_call(&self.path))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_read_link_reply(reply)
    }
}

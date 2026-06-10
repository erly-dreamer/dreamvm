//! [`ModuleEntry`]: one entry in the consumer-supplied module table.

use std::path::PathBuf;

/// One entry in the consumer-supplied module table.
///
/// Describes a single module that the [`CodeHost`](crate::CodeHost) presents
/// to peer queries. The host returns `{Module, Binary, Filename}` for
/// `get_object_code` queries and `{file, Filename}` for `is_loaded` queries.
///
/// # OTP reference
///
/// `code_server:get_object_code/2` returns `{Binary, File, State}` where
/// `Binary` is the object code bytes and `File` is the absolute path string.
/// Reference: `code_server.erl:1112-1126`.
#[derive(Debug, Clone)]
pub struct ModuleEntry {
    /// The module atom name, e.g. `Atom::from_utf8(b"mymod")`.
    pub module: erly_symbols::Atom,
    /// The BEAM object code bytes.
    pub object_code: Vec<u8>,
    /// The source file path presented to querying peers.
    ///
    /// OTP expects an absolute filename; erly does not enforce this but
    /// recommends absolute paths for cross-node compatibility.
    pub source_path: PathBuf,
}

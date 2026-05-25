//! [`ModuleEntry`]: one entry in the consumer-supplied module table (tokio variant).

use std::path::PathBuf;

/// One entry in the consumer-supplied module table.
///
/// Identical to `rizer-code-host-blocking::ModuleEntry`. The two crates
/// duplicate the type rather than sharing a common crate because the host
/// machinery differs substantially between runtimes.
#[derive(Debug, Clone)]
pub struct ModuleEntry {
    /// The module atom name.
    pub module: rizer_symbols::Atom,
    /// The BEAM object code bytes.
    pub object_code: Vec<u8>,
    /// The source file path presented to querying peers.
    pub source_path: PathBuf,
}

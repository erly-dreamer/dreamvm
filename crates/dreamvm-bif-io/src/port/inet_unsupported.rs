//! Stands in for the `tcp_inet` and `udp_inet` drivers on hosts that are not
//! Unix: opening one fails with `badarg`, as for a driver OTP has not got.

use std::sync::Arc;

use dreamvm_core_actor::io_port_driver::{DirectoryIoTrapHost, PortConfig, PortError, PortTable};
use dreamvm_core_code::CodeServer;
use dreamvm_core_word::{AtomTable, RawWord};

use crate::net::FdCustodyTable;

/// Which driver a port runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InetProto {
    /// `tcp_inet`.
    Tcp,
    /// `udp_inet`.
    Udp,
}

/// The VM's current code server.
pub type CodeServerSource = Arc<dyn Fn() -> Arc<CodeServer> + Send + Sync>;

/// The drivers' shared state: none.
pub struct InetHost;

impl InetHost {
    /// A host whose opens all fail.
    #[must_use]
    pub fn new(
        _table: Arc<PortTable>,
        _trap: Arc<DirectoryIoTrapHost>,
        _atom_table: Arc<AtomTable>,
        _code: CodeServerSource,
    ) -> Self {
        Self
    }

    /// As [`Self::new`].
    #[must_use]
    pub fn with_fd_custody(
        _table: Arc<PortTable>,
        _trap: Arc<DirectoryIoTrapHost>,
        _atom_table: Arc<AtomTable>,
        _code: CodeServerSource,
        _custody: Arc<FdCustodyTable>,
    ) -> Self {
        Self
    }

    /// Does nothing: no port is open.
    pub fn stop(&self) {}

    pub(crate) fn set_on_close(&self, _cb: impl Fn(RawWord) + Send + Sync + 'static) {}

    /// Does nothing: no port sends files.
    pub fn set_sendfile_source_lookup(
        &self,
        _lookup: Option<dreamvm_resources::SendfileSourceLookup>,
    ) {
    }

    /// Does nothing: no port monitors a process.
    pub fn on_process_exit(&self, _pid: RawWord) {}

    pub(crate) fn around_command<R>(&self, command: impl FnOnce() -> R) -> R {
        command()
    }

    /// Opens nothing.
    ///
    /// # Errors
    /// Always [`PortError::BadArg`].
    pub fn open(
        self: &Arc<Self>,
        _proto: InetProto,
        _sched_home: u16,
        _owner: RawWord,
        _binary_io: bool,
        _config: PortConfig,
    ) -> Result<RawWord, PortError> {
        Err(PortError::BadArg)
    }
}

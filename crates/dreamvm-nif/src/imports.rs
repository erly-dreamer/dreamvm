//! Typed calls from Rust into BEAM modules (`#[beam_module]`).

use core::marker::PhantomData;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{AtomTable, NodeIdentityTable};
use erly_symbols::Atom;

use crate::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, TurnByteScratch, TurnDecoder,
    encode_to_detached_slab_with_node,
};
use crate::types::BeamException;

/// Why a typed import did not produce its value.
#[derive(Debug)]
pub enum ImportError {
    /// The target `M:F/A` is not exported.
    Undef {
        /// Target module.
        module: String,
        /// Target function.
        function: String,
        /// Target arity.
        arity: u32,
    },
    /// The imported MFA raised an uncaught BEAM exception.
    Raised(BeamException),
    /// The caller-supplied timeout elapsed before a reply arrived.
    Timeout,
    /// The runtime does not include a BEAM execution engine (`feature = "beam"` disabled).
    Unavailable,
    /// Encoding an import argument failed.
    Encode(CoreEncodeError),
    /// Decoding the import reply failed.
    Decode(CoreDecodeError),
    /// The call could not be dispatched onto the VM.
    Dispatch {
        /// Underlying runtime dispatch error.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The VM stopped before the imported call completed.
    VmStopped,
    /// The runtime returned an invalid reply envelope.
    InvalidReply,
}

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Undef {
                module,
                function,
                arity,
            } => write!(f, "undef: {module}:{function}/{arity} is not exported"),
            Self::Raised(exception) => write!(f, "import raised {exception}"),
            Self::Timeout => f.write_str("import timed out"),
            Self::Unavailable => {
                f.write_str("import requires a BEAM-enabled runtime (`feature = \"beam\"`)")
            }
            Self::Encode(err) => write!(f, "import argument encode failed: {err}"),
            Self::Decode(err) => write!(f, "import reply decode failed: {err}"),
            Self::Dispatch { source } => write!(f, "import dispatch failed: {source}"),
            Self::VmStopped => f.write_str("VM stopped before import completed"),
            Self::InvalidReply => f.write_str("invalid import reply"),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Raised(exception) => Some(exception),
            Self::Encode(err) => Some(err),
            Self::Decode(err) => Some(err),
            Self::Dispatch { source } => Some(source.as_ref()),
            _ => None,
        }
    }
}

/// Compile-time MFA registration emitted by `#[beam_module]`.
#[derive(Debug, Clone, Copy)]
pub struct BeamImportRegistration {
    /// Target module name (`"Elixir.Foo"` or lowercase Erlang atom).
    pub module: &'static str,
    /// Target function name.
    pub function: &'static str,
    /// Target arity.
    pub arity: u32,
}

inventory::collect!(BeamImportRegistration);

/// Iterate every registered import (`#[beam_module]` / `#[import]`).
pub fn registered_imports() -> impl Iterator<Item = &'static BeamImportRegistration> {
    inventory::iter::<BeamImportRegistration>.into_iter()
}

/// Self-contained reply slab returned by an import host together with the VM
/// tables needed to decode atoms, resources, and identities.
pub struct ImportReply {
    /// Detached reply term slab.
    pub slab: DetachedTermSlab,
    /// Target VM atom table.
    pub atoms: Arc<AtomTable>,
    /// Optional target VM shared cold resource table.
    pub resources: Option<Arc<SharedColdResourceTable>>,
    /// Optional target VM node identity table.
    pub nodes: Option<Arc<NodeIdentityTable>>,
    /// Target VM local node atom.
    pub local_node: Atom,
    /// Target VM creation number.
    pub creation: u32,
}

impl std::fmt::Debug for ImportReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportReply")
            .field("local_node", &self.local_node)
            .field("creation", &self.creation)
            .finish_non_exhaustive()
    }
}

/// Decode a typed return value `R` from an [`ImportReply`].
///
/// # Errors
///
/// Returns [`ImportError::Decode`] if the reply term does not match `R`.
#[doc(hidden)]
pub fn decode_import_reply<R>(reply: &ImportReply) -> Result<R, ImportError>
where
    R: for<'a> BeamDecode<'a>,
{
    let scratch = TurnByteScratch::new();
    reply
        .slab
        .with_turn_read(&[], |read, root| {
            let mut dec = TurnDecoder::new(read, &reply.atoms, &scratch)
                .with_local_node(&reply.local_node, reply.creation)
                .with_vm_arcs(&reply.atoms, reply.resources.as_ref(), reply.nodes.as_ref());
            if let Some(ref res) = reply.resources {
                dec = dec.with_shared_cold_table(res.as_ref());
            }
            if let Some(ref nodes) = reply.nodes {
                dec = dec.with_node_table(nodes.as_ref());
            }
            R::decode_beam(&dec, root)
        })
        .map_err(ImportError::Decode)
}

/// Prepared same-PID service import retaining encoded arguments without borrowing
/// the caller's callback context or local sources.
pub struct ProcessImport<T> {
    registration: &'static BeamImportRegistration,
    arguments: Vec<DetachedTermSlab>,
    _marker: PhantomData<fn() -> T>,
}

impl<T> std::fmt::Debug for ProcessImport<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessImport")
            .field("registration", &self.registration)
            .field("arity", &self.arguments.len())
            .finish()
    }
}

impl<T> ProcessImport<T> {
    /// Construct a prepared process import from encoded argument slabs.
    #[doc(hidden)]
    #[must_use]
    pub const fn new(
        registration: &'static BeamImportRegistration,
        arguments: Vec<DetachedTermSlab>,
    ) -> Self {
        Self {
            registration,
            arguments,
            _marker: PhantomData,
        }
    }

    /// Borrow the target MFA registration.
    #[must_use]
    pub const fn registration(&self) -> &'static BeamImportRegistration {
        self.registration
    }

    /// Consume into `(registration, arguments)`.
    #[must_use]
    pub fn into_parts(self) -> (&'static BeamImportRegistration, Vec<DetachedTermSlab>) {
        (self.registration, self.arguments)
    }
}

/// Encodes one borrowed import argument into a VM-bound [`DetachedTermSlab`].
pub trait ImportArgumentEncoder {
    /// Encode `value` using this host's VM atom, resource, and node tables.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] if BEAM imports are unavailable or encoding fails.
    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError>;
}

/// Helper for `ImportArgumentEncoder` implementations holding VM tables.
///
/// # Errors
///
/// Returns [`ImportError::Encode`] if `value` fails to encode.
pub fn encode_arg_with_vm_tables<T: BeamEncode>(
    value: &T,
    atoms: Arc<AtomTable>,
    resources: Option<Arc<SharedColdResourceTable>>,
    nodes: Option<&NodeIdentityTable>,
    local_node: &Atom,
    creation: u32,
) -> Result<DetachedTermSlab, ImportError> {
    encode_to_detached_slab_with_node(value, atoms, resources, nodes, local_node, creation)
        .map_err(ImportError::Encode)
}

/// Blocking isolated-process import host (`Node`).
pub trait BlockingImportHost: ImportArgumentEncoder {
    /// Invoke `registration` on an isolated BEAM process with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, timeout, or VM shutdown.
    fn invoke_import_blocking(
        &self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError>;
}

/// Async isolated-process import host (`Node`).
pub trait AsyncImportHost: ImportArgumentEncoder {
    /// Invoke `registration` asynchronously on an isolated BEAM process with `timeout`.
    fn invoke_import_async(
        &self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
        timeout: Duration,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_;
}

/// Cooperative fiber isolated-process import host (`Fiber`).
pub trait FiberImportHost: ImportArgumentEncoder {
    /// Invoke `registration` from a fiber on an isolated BEAM process with `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, timeout, or VM shutdown.
    fn invoke_import_fiber(
        &mut self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
        timeout: Duration,
    ) -> Result<ImportReply, ImportError>;
}

/// Exclusive process context capable of preparing same-PID `#[import(process)]` calls.
pub trait PrepareProcessImportHost: ImportArgumentEncoder {
    /// Verify that this runtime supports BEAM execution before encoding arguments.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError::Unavailable`] when BEAM execution is disabled.
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        Ok(())
    }
}

/// Async same-PID `#[import(process)]` host (`AsyncCtx`).
pub trait AsyncProcessImportHost: PrepareProcessImportHost + Send {
    /// Execute `registration` under the caller's own PID.
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_;
}

/// Blocking OS-thread same-PID `#[import(process)]` host (`ThreadCtx`).
pub trait BlockingProcessImportHost: PrepareProcessImportHost {
    /// Execute `registration` under the caller's own PID on its OS thread.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, or VM shutdown.
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
    ) -> Result<ImportReply, ImportError>;
}

/// Cooperative fiber same-PID `#[import(process)]` host (`Fiber`).
pub trait FiberProcessImportHost: PrepareProcessImportHost {
    /// Execute `registration` under the fiber's own PID.
    ///
    /// # Errors
    ///
    /// Returns [`ImportError`] on undef, exception, or VM shutdown.
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamImportRegistration,
        args: Vec<DetachedTermSlab>,
    ) -> Result<ImportReply, ImportError>;
}

/// Retires one encoded import argument for generated import wrappers.
///
/// A panicking `Drop` is held in `first_panic` instead of unwinding, so the
/// wrapper can retire every argument and then re-raise the first panic with
/// [`finish_import_retirement`].
#[doc(hidden)]
pub fn retire_import_argument<T>(
    value: T,
    first_panic: &mut Option<Box<dyn std::any::Any + Send>>,
) {
    let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _retired = value;
    }));
    if let Err(payload) = retired {
        first_panic.get_or_insert(payload);
    }
}

/// Re-raises the first panic [`retire_import_argument`] held, if any.
#[doc(hidden)]
pub fn finish_import_retirement(first_panic: Option<Box<dyn std::any::Any + Send>>) {
    if let Some(payload) = first_panic {
        std::panic::resume_unwind(payload);
    }
}

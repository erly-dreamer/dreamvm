//! Typed test servers backed by DREAM's gen-server runtime.

use dreamvm_host_runtime::ServiceContext as SvcCtx;

use std::marker::PhantomData;

use dreamvm_host_runtime::{
    HandleCall, NoMessage, ProcessHandle, ServiceStart, SpawnError, TypedCallReply, TypedGenServer,
};
use dreamvm_messaging::Request;
use dreamvm_nif::Decode;
use erly_symbols::{Atom, AtomError};

use crate::LiveVm;

/// Why [`stub_server`] could not start a server.
#[derive(Debug, thiserror::Error)]
pub enum StubServerError {
    /// The registered name exceeds the BEAM atom length limit.
    #[error("invalid stub server name: {source}")]
    InvalidName {
        /// The atom validation failure.
        #[source]
        source: AtomError,
    },

    /// DREAM could not register or start the server.
    #[error("could not start stub server {name:?}: {source}")]
    Spawn {
        /// The requested registered name.
        name: String,
        /// The runtime spawn failure.
        #[source]
        source: Box<SpawnError>,
    },
}

/// Start a typed test server in `vm` under `name`.
///
/// Calls use the normal DREAM gen-server mailbox,
/// registration, monitor, and reply paths; only the callback is reduced to a
/// closure. `R` is the same [`Request`] type used by application services, so
/// its associated reply type determines both the closure result and what
/// [`ProcessHandle::call_blocking`] decodes.
///
/// The closure may mutate captured state. It runs on the VM's service task and
/// must therefore be `Send + 'static`.
///
/// # Examples
///
/// ```
/// use dreamvm_test::{Decode, Encode, LiveVm, Request, stub_server};
///
/// #[derive(Decode, Encode)]
/// struct Double(i64);
///
/// impl Request for Double {
///     type Reply = i64;
/// }
///
/// let vm = LiveVm::new();
/// let doubler = stub_server::<Double>(&vm, "doubler", |request| request.0 * 2)?;
///
/// assert_eq!(
///     doubler.call_blocking(Double(21), std::time::Duration::from_secs(2))?,
///     42
/// );
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// Application protocol types can use the same `Encode` and `Decode` derives
/// here as they do through `dreamvm-native`. Implement `Request` to associate
/// the request with its reply type.
///
/// # Errors
///
/// Returns [`StubServerError::InvalidName`] when `name` is too long for a BEAM
/// atom. Returns [`StubServerError::Spawn`] when the VM has stopped or the name
/// is already registered.
pub fn stub_server<R>(
    vm: &LiveVm,
    name: &str,
    handler: impl FnMut(R) -> R::Reply + Send + 'static,
) -> Result<ProcessHandle, StubServerError>
where
    R: Request + Decode + Send + 'static,
    R::Reply: Send + 'static,
{
    let atom = name
        .parse::<Atom>()
        .map_err(|source| StubServerError::InvalidName { source })?;
    vm.node()
        .spawn_service_once_blocking(
            ServiceStart::typed(Stub::<R, _>::new(handler)).registered(atom),
        )
        .map_err(|source| StubServerError::Spawn {
            name: name.to_owned(),
            source: Box::new(source),
        })
}

struct Stub<R, F> {
    handler: F,
    request: PhantomData<fn(R)>,
}

impl<R, F> Stub<R, F> {
    fn new(handler: F) -> Self {
        Self {
            handler,
            request: PhantomData,
        }
    }
}

impl<R, F> HandleCall<R> for Stub<R, F>
where
    R: Request,
    F: FnMut(R) -> R::Reply,
{
    fn handle_call(&mut self, request: R, _: &mut SvcCtx<'_>) -> TypedCallReply<R::Reply, Self> {
        TypedCallReply::Reply((self.handler)(request))
    }
}

impl<R, F> TypedGenServer for Stub<R, F>
where
    R: Request + Decode + Send + 'static,
    R::Reply: Send + 'static,
    F: FnMut(R) -> R::Reply + Send + 'static,
{
    type Calls = R;
    type Cast = NoMessage;
    type Info = NoMessage;
}

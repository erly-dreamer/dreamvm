//! The `LiveView` trait: the Rust shape of the LiveView behaviour vertical
//! (mount, render, handle_event, handle_info).

use std::time::Duration;

use dreamvm_native::bif::{Exception, Term};
use dreamvm_native::codec::{ConvError, OwnedTerm};
use dreamvm_native::env::EnvOps;
use dreamvm_native::prelude::{Decode, Encode};
use dreamvm_native::process::atom;

use crate::event::LiveEvent;
use crate::template::Template;

/// A LiveView implemented in Rust and served through the DREAM-shipped
/// adapter module. Callbacks run inside the Phoenix channel process, on its
/// scheduler slot, exactly where Elixir LiveView callbacks run: keep them
/// bounded and non-blocking.
pub trait LiveView: Sized + Send + Sync + 'static {
    /// Registry key; the router's session `"dreamvm_view"` value.
    const NAME: &'static str;

    /// The typed assigns. Encodes to the socket's atom-keyed assigns map.
    type Assigns: Encode + Decode;

    /// Client events (`phx-click`, forms), enum-dispatched by event name.
    type Event: LiveEvent;

    /// Process messages (server push): timer ticks, PubSub payloads.
    /// A message that does not decode is dropped, mirroring the typed
    /// gen_server default for unknown info messages.
    type Info: Decode;

    fn template() -> &'static Template<Self::Assigns>;

    fn mount(
        params: Params,
        session: Session,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<Self::Assigns, ViewError>;

    fn handle_event(
        event: Self::Event,
        assigns: &mut Self::Assigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError>;

    fn handle_info(
        info: Self::Info,
        assigns: &mut Self::Assigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<(), ViewError> {
        let _ = (info, assigns, ctx);
        Ok(())
    }
}

/// Mount params: the router/live params map (string keys) or
/// `:not_mounted_at_router`. Decode into a typed struct when the shape is
/// stable; keep the owned term otherwise.
pub struct Params(pub OwnedTerm);

/// The route session map (string keys).
pub struct Session(pub OwnedTerm);

impl Params {
    pub fn decode<T: Decode>(&self) -> Result<T, ConvError> {
        self.0.decode()
    }
}

impl Session {
    pub fn decode<T: Decode>(&self) -> Result<T, ConvError> {
        self.0.decode()
    }
}

/// `handle_event`'s status: `{:noreply, socket}` or `{:reply, map, socket}`
/// after the adapter re-attaches the socket.
pub enum EventOutcome {
    NoReply,
    Reply(OwnedTerm),
}

impl EventOutcome {
    /// Reply to the client event. The value must encode to a map
    /// (phoenix_live_view 1.1.30 validates `{:reply, %{}, socket}`).
    pub fn reply<T: Encode>(value: &T) -> Self {
        EventOutcome::Reply(OwnedTerm::encode(value))
    }
}

/// The callback capability surface: non-suspending process effects on the
/// channel process, over the same `EnvOps` every environment-aware BIF gets.
pub struct ViewCtx<'a> {
    env: &'a mut dyn EnvOps,
}

impl<'a> ViewCtx<'a> {
    pub fn new(env: &'a mut dyn EnvOps) -> Self {
        Self { env }
    }

    /// Send `msg` to this view's channel process after `delay`; it arrives
    /// as `Self::Info`. This is the v0.8 server-push primitive (periodic
    /// ticks re-arm from `handle_info`).
    pub fn send_after<T: Encode>(&mut self, delay: Duration, msg: &T) -> Result<(), ViewError> {
        let dest = dreamvm_native::bif::encode_return(self.env.self_pid());
        let msg = dreamvm_native::bif::encode_return(OwnedTerm::encode(msg));
        self.env
            .send_after(&dest, delay.as_millis() as u64, msg)
            .map(|_| ())
            .map_err(|_| ViewError::custom("send_after failed"))
    }

    /// Send `msg` to this view's channel process now.
    pub fn send_self<T: Encode>(&mut self, msg: &T) -> Result<(), ViewError> {
        let dest = dreamvm_native::bif::encode_return(self.env.self_pid());
        let msg = dreamvm_native::bif::encode_return(OwnedTerm::encode(msg));
        self.env
            .send(&dest, msg)
            .map_err(|_| ViewError::custom("send failed"))
    }

    /// Escape hatch to the full non-suspending BIF environment.
    pub fn env(&mut self) -> &mut dyn EnvOps {
        self.env
    }
}

/// A callback failure. Becomes a BEAM exception in the channel process, so
/// the LiveView crashes and remounts exactly as a raising Elixir callback
/// would.
#[derive(Debug)]
pub enum ViewError {
    UnknownEvent(String),
    Decode(ConvError),
    Custom(String),
}

impl ViewError {
    pub fn unknown_event(name: &str) -> Self {
        ViewError::UnknownEvent(name.to_owned())
    }

    pub fn custom(message: impl Into<String>) -> Self {
        ViewError::Custom(message.into())
    }

    pub(crate) fn into_exception(self) -> Exception {
        let reason = match self {
            ViewError::UnknownEvent(name) => {
                dreamvm_native::bif::encode_return((atom("unknown_live_event"), name))
            }
            ViewError::Decode(error) => {
                dreamvm_native::bif::encode_return((atom("live_decode"), error.to_string()))
            }
            ViewError::Custom(message) => {
                dreamvm_native::bif::encode_return((atom("live_view"), message))
            }
        };
        Exception::error(reason)
    }
}

impl From<ConvError> for ViewError {
    fn from(error: ConvError) -> Self {
        ViewError::Decode(error)
    }
}

impl std::fmt::Display for ViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ViewError::UnknownEvent(name) => write!(f, "unknown live event {name:?}"),
            ViewError::Decode(error) => write!(f, "live view decode failed: {error}"),
            ViewError::Custom(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ViewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ViewError::Decode(error) => Some(error),
            _ => None,
        }
    }
}

/// Raise for a view key with no registration.
pub(crate) fn unknown_view(name: &str) -> Exception {
    Exception::error(dreamvm_native::bif::encode_return((
        atom("unknown_dreamvm_view"),
        name.to_owned(),
    )))
}

/// Convenience used by erased vtable shims.
pub(crate) fn term_to_owned(term: &Term) -> OwnedTerm {
    dreamvm_native::codec::TermRef::new(term).to_owned()
}

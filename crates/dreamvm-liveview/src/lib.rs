//! Typed Rust callbacks for Phoenix LiveView's original calling process.
//!
//! The socket owns persistent assigns. Each callback borrows its arguments,
//! decodes the declared fields, and returns updates to Phoenix's ordinary
//! assign machinery. Callbacks are synchronous and must remain bounded.
//! [`heex!`] compiles flat HTML with escaped `{@field}` text dynamics.
//!
//! Compile an escaped text template against a Rust struct:
//! ```
//! use dreamvm_liveview::{Assigns, heex};
//! #[derive(Assigns)]
//! struct Counter { count: i64 }
//! let template = heex!(Counter, "<p>{@count}</p>");
//! assert_eq!((template.slots[0].render)(&Counter { count: 42 }), "42");
//! ```
//!
//! Unknown template fields fail at Rust compile time:
//! ```compile_fail
//! use dreamvm_liveview::heex;
//! struct Assigns { count: i64 }
//! let _ = heex!(Assigns, "<p>{@missing}</p>");
//! ```
//!
//! Attribute slots are outside the supported escaped text subset:
//! ```compile_fail
//! use dreamvm_liveview::heex;
//! struct Assigns { label: String }
//! let _ = heex!(Assigns, "<div class={@label}>value</div>");
//! ```
//!
//! Raw-text elements use a different language and also reject dynamic slots:
//! ```compile_fail
//! use dreamvm_liveview::heex;
//! struct Assigns { label: String }
//! let _ = heex!(Assigns, "<script>{@label}</script>");
//! ```

mod dispatch;

dreamvm_native::bif::bif_module!("dreamvm_liveview");
pub mod html;

use dreamvm_native::bif::{BifArgs, MapValueRef};
use dreamvm_native::prelude::{Pid, atom};

pub use dreamvm_liveview_macro::{Assigns, LiveEvent, heex};
#[doc(hidden)]
pub use inventory;

/// Compiled flat HTML, with one more static segment than dynamic slots.
pub struct Template<A: 'static> {
    /// Literal HTML segments surrounding dynamic text.
    pub statics: &'static [&'static str],
    /// Stable identity for the static tree.
    pub fingerprint: u64,
    /// Typed escaped text slots and their assign dependencies.
    pub slots: &'static [Slot<A>],
}
/// One escaped text slot. Construct with [`heex!`].
pub struct Slot<A> {
    /// Assign name controlling whether the slot changed.
    pub field: &'static str,
    /// Render escaped text from typed assigns.
    pub render: fn(&A) -> String,
}

/// Scalar values supported by the first LiveView assigns and push protocol.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// Signed integer covering the full Rust `i64` range.
    Integer(i64),
    /// UTF-8 binary.
    Text(String),
    /// Canonical boolean atom.
    Bool(bool),
}
impl From<i64> for Value {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}
impl From<String> for Value {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}
impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::Text(value.into())
    }
}
impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

/// Callback or field conversion failure. The adapter receives `error:badarg`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewError {
    /// View name does not identify a registered view.
    UnknownView,
    /// Event name is outside the declared enum.
    UnknownEvent,
    /// The original term owner refuses a bounded field projection.
    ProjectionRefused,
    /// Required field is absent or has an incompatible scalar type.
    InvalidField,
}
impl std::fmt::Display for ViewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for ViewError {}

/// Decode one scalar while its original term remains borrowed.
pub trait Field: Sized {
    /// Read a declared field without retaining its process term.
    ///
    /// # Errors
    /// Returns `InvalidField` for an incompatible scalar value.
    fn read(value: MapValueRef<'_>) -> Result<Self, ViewError>;
}
impl Field for i64 {
    fn read(value: MapValueRef<'_>) -> Result<Self, ViewError> {
        value
            .as_i64()
            .map_err(|_| ViewError::ProjectionRefused)?
            .ok_or(ViewError::InvalidField)
    }
}
impl Field for String {
    fn read(value: MapValueRef<'_>) -> Result<Self, ViewError> {
        value
            .with_binary_bytes(|bytes| {
                std::str::from_utf8(bytes)
                    .map(str::to_owned)
                    .map_err(|_| ViewError::InvalidField)
            })
            .map_err(|_| ViewError::ProjectionRefused)?
            .ok_or(ViewError::InvalidField)?
    }
}
impl Field for bool {
    fn read(value: MapValueRef<'_>) -> Result<Self, ViewError> {
        match value
            .as_atom()
            .map_err(|_| ViewError::ProjectionRefused)?
            .as_ref()
            .map(|atom| atom.as_str())
        {
            Some("true") => Ok(true),
            Some("false") => Ok(false),
            _ => Err(ViewError::InvalidField),
        }
    }
}

/// Maximum candidate pairs examined by one synchronous field lookup.
/// Immutable maps use their existing hash route, so this is a work bound,
/// not a limit on total assigns or payload map size.
pub const MAX_MAP_PAIRS: usize = 4096;

/// Borrowed argument map. Only declared fields are projected and decoded.
#[derive(Clone, Copy)]
pub struct Payload<'call> {
    args: BifArgs<'call>,
    index: usize,
}
impl<'call> Payload<'call> {
    pub(crate) fn new(args: BifArgs<'call>, index: usize) -> Self {
        Self { args, index }
    }
    /// Decode a string-keyed client event, params, or session field.
    ///
    /// # Errors
    /// Returns a conversion error for a missing, incompatible or refused field.
    pub fn get<T: Field>(self, key: &str) -> Result<T, ViewError> {
        self.args
            .with_term_ref(self.index, |map| {
                map.with_binary_map_value(key.as_bytes(), MAX_MAP_PAIRS, T::read)
            })
            .map_err(|_| ViewError::ProjectionRefused)?
            .map_err(|_| ViewError::ProjectionRefused)?
            .ok_or(ViewError::InvalidField)?
    }
    /// Decode an atom-keyed socket assign.
    ///
    /// # Errors
    /// Returns a conversion error for a missing, incompatible or refused field.
    pub fn assign<T: Field>(self, key: &'static str) -> Result<T, ViewError> {
        self.args
            .with_term_ref(self.index, |map| {
                map.with_atom_map_value(&atom(key), MAX_MAP_PAIRS, T::read)
            })
            .map_err(|_| ViewError::ProjectionRefused)?
            .map_err(|_| ViewError::ProjectionRefused)?
            .ok_or(ViewError::InvalidField)?
    }
    fn changed(self, key: &'static str) -> Result<bool, ViewError> {
        self.args
            .with_term_ref(self.index, |map| {
                map.with_atom_map_value(&atom("__changed__"), MAX_MAP_PAIRS, |changes| {
                    if changes
                        .as_atom()
                        .map_err(|_| ViewError::ProjectionRefused)?
                        .is_some_and(|value| value.as_str() == "nil")
                    {
                        return Ok(true);
                    }
                    if !changes.is_map().map_err(|_| ViewError::ProjectionRefused)? {
                        return Err(ViewError::InvalidField);
                    }
                    changes
                        .with_atom_map_value(&atom(key), MAX_MAP_PAIRS, |_| true)
                        .map_err(|_| ViewError::ProjectionRefused)
                        .map(|changed| changed.unwrap_or(false))
                })
                .map_err(|_| ViewError::ProjectionRefused)?
                .unwrap_or(Ok(true))
            })
            .map_err(|_| ViewError::ProjectionRefused)?
    }
}

/// Typed assigns stored as atom-keyed values in the Phoenix socket.
/// Derive this trait for a named-field struct with `i64`, `String`, or `bool`
/// fields. Extra socket assigns are ignored during decoding.
pub trait Assigns: Sized + 'static {
    /// Decode only the fields declared by this struct.
    ///
    /// # Errors
    /// Returns the first field conversion error.
    fn decode(payload: Payload<'_>) -> Result<Self, ViewError>;
    /// Return named scalar fields for Phoenix assign updates.
    fn fields(&self) -> Vec<(&'static str, Value)>;
}
/// Decode a client event by name. Derive for unit or named-field enums.
/// Unit variants also serve as atom-shaped server info messages.
pub trait LiveEvent: Sized {
    /// Decode the selected event and only its declared payload fields.
    ///
    /// # Errors
    /// Returns `UnknownEvent` or the first declared field conversion error.
    fn decode(name: &str, payload: Payload<'_>) -> Result<Self, ViewError>;
}

/// Reply policy for one client event.
pub enum EventOutcome {
    /// Do not send a client event reply.
    NoReply,
    /// Reply with string-keyed scalar pairs, converted into a map by the adapter.
    Reply(Vec<(String, Value)>),
}
/// Callback context tied to the actual Phoenix caller.
/// Connected callbacks use the channel process; a disconnected mount uses
/// Phoenix's static-render process.
pub struct ViewCtx<'a> {
    pid: &'a Pid,
    connected: bool,
    pushes: Vec<(String, Vec<(String, Value)>)>,
}
impl<'a> ViewCtx<'a> {
    /// Original caller identity. When connected, this is the channel address
    /// to which ordinary server info messages can be sent.
    pub fn pid(&self) -> &Pid {
        self.pid
    }
    /// Whether this is a connected channel mount rather than static rendering.
    pub fn connected(&self) -> bool {
        self.connected
    }
    /// Queue an ordered Phoenix push event after a successful callback.
    pub fn push_event(
        &mut self,
        name: impl Into<String>,
        payload: impl IntoIterator<Item = (impl Into<String>, Value)>,
    ) {
        self.pushes.push((
            name.into(),
            payload
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        ));
    }
}

/// Implement a synchronous view using typed assigns and event enums.
/// The callback runs on the original Phoenix caller's scheduler slot; do not
/// block it or retain borrowed payloads. No Rust process or state registry is
/// created. Unknown info messages leave the original assigns unchanged.
pub trait LiveView: Send + Sync + 'static {
    /// Route session's `dreamvm_view` key.
    const NAME: &'static str;
    /// Socket-owned typed scalar assigns.
    type Assigns: Assigns;
    /// Client event protocol.
    type Event: LiveEvent;
    /// Atom-shaped server info protocol, decoded through unit event variants.
    type Info: LiveEvent;
    /// Checked flat template for these assigns.
    fn template() -> &'static Template<Self::Assigns>;
    /// Create initial assigns. Inspect `ctx.connected()` before external effects.
    ///
    /// # Errors
    /// Returns a callback error to terminate the ordinary Phoenix callback.
    fn mount(
        params: Payload<'_>,
        session: Payload<'_>,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<Self::Assigns, ViewError>;
    /// Apply one declared client event.
    ///
    /// # Errors
    /// Returns a callback error to terminate the ordinary Phoenix callback.
    fn handle_event(
        event: Self::Event,
        assigns: &mut Self::Assigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<EventOutcome, ViewError>;
    /// Apply one declared server message. The default leaves assigns unchanged.
    ///
    /// # Errors
    /// Returns a callback error to terminate the ordinary Phoenix callback.
    fn handle_info(
        info: Self::Info,
        assigns: &mut Self::Assigns,
        ctx: &mut ViewCtx<'_>,
    ) -> Result<(), ViewError> {
        let _ = (info, assigns, ctx);
        Ok(())
    }
}

/// Common authoring imports.
pub mod prelude {
    pub use crate::{
        Assigns, EventOutcome, LiveEvent, LiveView, Payload, Template, Value, ViewCtx, ViewError,
        heex, register_live_view,
    };
}

/// Publish immutable callback metadata for a view. Socket terms remain state.
#[macro_export]
macro_rules! register_live_view {
    ($view:ty) => {
        $crate::inventory::submit! { $crate::__private::Registration::of::<$view>() }
    };
}
#[doc(hidden)]
pub mod __private {
    pub use crate::dispatch::Registration;
}

/// The committed generic adapter source.
pub const ADAPTER_EX: &str = include_str!("../sources/dreamvm_liveview_adapter.ex");
/// The committed generic adapter bytecode, compiled with the pinned toolchain.
pub const ADAPTER_BEAM: &[u8] = include_bytes!("../fixtures/Elixir.DreamVM.LiveView.Adapter.beam");
/// BEAM module name for the generic adapter.
pub const ADAPTER_MODULE: &str = "Elixir.DreamVM.LiveView.Adapter";

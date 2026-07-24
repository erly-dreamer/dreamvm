//! Client event decoding: event name + string-keyed payload map -> enum.
//!
//! Phoenix event params are string-keyed maps (`%{"value" => ...}`), so this
//! deliberately does not reuse the atom-keyed derived-struct codec.

use std::collections::HashMap;

use dreamvm_native::codec::OwnedTerm;
use dreamvm_native::prelude::Decode;

use crate::view::ViewError;

/// The decoded client payload map.
pub type Payload = HashMap<String, OwnedTerm>;

/// An enum of the events a view accepts. Derive it:
///
/// ```ignore
/// #[derive(LiveEvent)]
/// enum CounterEvent {
///     Inc,
///     Set { value: i64 },
/// }
/// ```
///
/// `phx-click="inc"` dispatches `Inc`; `set` decodes `value` from the
/// payload. An unknown event name is a loud error (events come from this
/// view's own template).
pub trait LiveEvent: Sized {
    /// Decode one event: return the variant matching `name`, with its fields
    /// decoded from `payload`.
    ///
    /// # Errors
    ///
    /// Returns [`ViewError::UnknownEvent`] when `name` is not a variant of
    /// this enum, and a decode error when a named field is missing from
    /// `payload` or fails to decode.
    fn decode_event(name: &str, payload: &Payload) -> Result<Self, ViewError>;
}

/// Decode one payload field by key. Used by `#[derive(LiveEvent)]`.
///
/// # Errors
///
/// Returns a custom `ViewError` when `key` is absent from the payload, and a
/// decode error when the value fails to decode as `T`.
pub fn decode_payload_field<T: Decode>(payload: &Payload, key: &str) -> Result<T, ViewError> {
    let value = payload
        .get(key)
        .ok_or_else(|| ViewError::custom(format!("event payload is missing {key:?}")))?;
    value.decode().map_err(ViewError::Decode)
}

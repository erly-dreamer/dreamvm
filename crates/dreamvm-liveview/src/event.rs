//! Client event decoding: event name + string-keyed payload map -> enum.
//!
//! Phoenix event params are string-keyed maps (`%{"value" => ...}`), so this
//! deliberately does not reuse the atom-keyed derived-struct codec.

use dreamvm_native::bif::ReprView;
use dreamvm_native::codec::{ConvError, DecodeRef, TermRef};
use dreamvm_native::prelude::Decode;

use crate::view::ViewError;

/// A borrowed view over one client event payload map.
///
/// The view aliases the original BEAM term for the duration of synchronous
/// LiveView dispatch. Derived events decode only their declared fields, without
/// materializing an intermediate Rust map or detached terms.
#[derive(Clone, Copy)]
pub struct Payload<'a> {
    term: TermRef<'a>,
}

impl<'a> DecodeRef<'a> for Payload<'a> {
    fn decode_ref(term: TermRef<'a>) -> Result<Self, ConvError> {
        match term.raw().view() {
            ReprView::Map(_) | ReprView::HamtMap(_) => Ok(Self { term }),
            _ => Err(ConvError::wrong_type("map", term)),
        }
    }
}

impl<'a> Payload<'a> {
    fn get(&self, name: &str) -> Option<TermRef<'a>> {
        let matches = |key: &'a dreamvm_native::bif::Term| {
            key.as_binary()
                .is_some_and(|bytes| bytes == name.as_bytes())
        };
        match self.term.raw().view() {
            ReprView::Map(map) => map
                .iter()
                .find_map(|(key, value)| matches(key).then(|| TermRef::new(value))),
            ReprView::HamtMap(map) => map
                .iter()
                .find_map(|(key, value)| matches(key).then(|| TermRef::new(value))),
            _ => unreachable!("Payload construction validates the map shape"),
        }
    }
}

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
    fn decode_event(name: &str, payload: &Payload<'_>) -> Result<Self, ViewError>;
}

/// Decode one payload field by key. Used by `#[derive(LiveEvent)]`.
///
/// # Errors
///
/// Returns a custom `ViewError` when `key` is absent from the payload, and a
/// decode error when the value fails to decode as `T`.
pub fn decode_payload_field<T: Decode>(payload: &Payload<'_>, key: &str) -> Result<T, ViewError> {
    let value = payload
        .get(key)
        .ok_or_else(|| ViewError::custom(format!("event payload is missing {key:?}")))?;
    value.decode().map_err(ViewError::Decode)
}

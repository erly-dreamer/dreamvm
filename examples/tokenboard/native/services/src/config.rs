//! Typed protocol for the Elixir configuration server.
//!
//! [`DocWatcher`](crate::DocWatcher) sends this request through the public
//! [`Fiber::call`](dreamvm_native::process::Fiber::call) API. The Elixir
//! `DreamAcceptance.ConfigServer` receives an ordinary `GenServer.call/3`
//! envelope and does not depend on DREAM.

use dreamvm_native::codec::{Bytes, Decode, Encode};
use dreamvm_native::messaging::Request;

/// The config server's request protocol.
///
/// The Elixir server matches `{:get, key}`, where `key` is a binary.
#[derive(Encode, Decode, Request, Clone, Debug, PartialEq, Eq)]
#[reply(i64)]
pub enum ConfigCall {
    /// Read a configuration value by key.
    Get(Bytes),
}

/// Deadline carried from `ExTokenize.config_fetch/2` to the native fiber.
#[derive(Encode, Decode, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigDeadline {
    /// Wait for a finite number of milliseconds.
    Finite(u64),
    /// Wait without a deadline.
    Infinity,
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_native::codec::OwnedTerm;

    #[test]
    fn the_config_get_request_round_trips_through_the_public_codec() {
        let request = ConfigCall::Get(Bytes::from(b"max_doc_bytes".to_vec()));
        let encoded = OwnedTerm::encode(&request);
        let decoded = encoded
            .decode::<ConfigCall>()
            .expect("decode config request");
        assert_eq!(decoded, request);
    }

    #[test]
    fn the_declared_reply_decodes_the_servers_integer() {
        let reply = OwnedTerm::encode(&8_388_608_i64);
        let value = reply
            .decode::<<ConfigCall as Request>::Reply>()
            .expect("the config reply must decode");
        assert_eq!(value, 8_388_608);
    }
}

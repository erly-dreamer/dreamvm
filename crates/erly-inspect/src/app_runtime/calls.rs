//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP `application` queries.

use erly_etf::Term;
use erly_symbols::Atom;

use super::{
    AppKeys, AppRuntimeError, ApplicationEntry, ApplicationKey, ApplicationKeyValue, PidOrModule,
    encode_get_all_env_call, encode_get_all_key_call, encode_get_application_call,
    encode_get_key_call, encode_loaded_applications_call, encode_which_applications_call,
    parse_get_all_env_reply, parse_get_all_key_reply, parse_get_application_reply,
    parse_get_key_reply, parse_loaded_applications_reply, parse_which_applications_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};

/// Typed `application:which_applications()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WhichApplications;

impl RpcCall for WhichApplications {
    type Output = Vec<ApplicationEntry>;
    type Error = AppRuntimeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_which_applications_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_which_applications_reply(reply, "application:which_applications")
    }
}

/// Typed `application:loaded_applications()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoadedApplications;

impl RpcCall for LoadedApplications {
    type Output = Vec<ApplicationEntry>;
    type Error = AppRuntimeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_loaded_applications_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_loaded_applications_reply(reply)
    }
}

/// Typed `application:get_all_env(Application)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetAllEnv {
    /// Target application atom.
    pub application: Atom,
}

impl RpcCall for GetAllEnv {
    type Output = Vec<(Atom, Term)>;
    type Error = AppRuntimeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_all_env_call(self.application.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_all_env_reply(reply, "application:get_all_env")
    }
}

/// Typed `application:get_all_key(Application)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetAllKey {
    /// Target application atom.
    pub application: Atom,
}

impl RpcCall for GetAllKey {
    type Output = Option<AppKeys>;
    type Error = AppRuntimeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_all_key_call(self.application.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_all_key_reply(reply, "application:get_all_key")
    }
}

/// Typed `application:get_key(Application, Key)` call.
///
/// Two decode forms share this descriptor. The generic [`RpcCall`]
/// surface decodes the envelope only: `Ok(None)` for `undefined`,
/// `Ok(Some(term))` for the `{ok, Value}` payload verbatim. The
/// key-aware projection, [`GetKey::decode_with_key`], additionally
/// decodes the payload per [`ApplicationKey`] into
/// [`ApplicationKeyValue`] (atoms, strings, env pairs, callback
/// modules, start phases). The blocking and tokio clients expose the
/// key-aware form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetKey {
    /// Target application atom.
    pub application: Atom,
    /// Application resource key.
    pub key: ApplicationKey,
}

impl GetKey {
    /// Decode a reply using this call's [`ApplicationKey`].
    pub fn decode_with_key(
        &self,
        reply: Term,
    ) -> Result<Option<ApplicationKeyValue>, AppRuntimeError> {
        parse_get_key_reply(reply, self.key, "application:get_key")
    }
}

impl RpcCall for GetKey {
    type Output = Option<Term>;
    type Error = AppRuntimeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_key_call(self.application.clone(), self.key))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        super::decoding::parse_ok_undefined_envelope(reply, "application:get_key")
    }
}

/// Typed `application:get_application(PidOrModule)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetApplication {
    /// Target process pid or module atom.
    pub target: PidOrModule,
}

impl RpcCall for GetApplication {
    type Output = Option<Atom>;
    type Error = AppRuntimeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_application_call(self.target.clone()))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_application_reply(reply, "application:get_application")
    }
}

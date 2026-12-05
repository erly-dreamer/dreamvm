//! Typed [`crate::rpc_call::RpcCall`] descriptors for OTP `code` queries.

use erly_etf::Term;
use erly_symbols::Atom;

use super::{
    CodeError, CodeMode, DebugInfo, DocOutcome, ModuleEntry, ModuleSource, ModuleStatus,
    ObjectCode, encode_all_loaded_call, encode_clash_call, encode_get_debug_info_call,
    encode_get_doc_call, encode_get_mode_call, encode_get_object_code_call, encode_get_path_call,
    encode_is_loaded_call, encode_modified_modules_call, encode_module_status_all_call,
    encode_module_status_call, encode_where_is_file_call, encode_which_call,
    parse_all_loaded_reply, parse_clash_reply, parse_get_debug_info_reply, parse_get_doc_reply,
    parse_get_mode_reply, parse_get_object_code_reply, parse_get_path_reply, parse_is_loaded_reply,
    parse_modified_modules_reply, parse_module_status_all_reply, parse_module_status_reply,
    parse_where_is_file_reply, parse_which_reply,
};
use crate::rpc_call::{RpcCall, RpcEnvelope, from_wire_envelope};

/// Typed `code:all_loaded()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AllLoaded;

impl RpcCall for AllLoaded {
    type Output = Vec<ModuleEntry>;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_all_loaded_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_all_loaded_reply(reply)
    }
}

/// Typed `code:get_path()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GetPath;

impl RpcCall for GetPath {
    type Output = Vec<String>;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_path_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_path_reply(reply)
    }
}

/// Typed `code:get_mode()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GetMode;

impl RpcCall for GetMode {
    type Output = CodeMode;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_mode_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_mode_reply(reply)
    }
}

/// Typed `code:which(Module)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Which {
    /// Target module atom.
    pub module: Atom,
}

impl RpcCall for Which {
    type Output = Option<ModuleSource>;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_which_call(&self.module))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_which_reply(reply)
    }
}

/// Typed `code:is_loaded(Module)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsLoaded {
    /// Target module atom.
    pub module: Atom,
}

impl RpcCall for IsLoaded {
    type Output = Option<ModuleSource>;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_is_loaded_call(&self.module))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_is_loaded_reply(reply)
    }
}

/// Typed `code:where_is_file(Filename)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhereIsFile {
    /// Filename to locate on the code path.
    pub filename: String,
}

impl RpcCall for WhereIsFile {
    type Output = Option<String>;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_where_is_file_call(&self.filename))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_where_is_file_reply(reply)
    }
}

/// Typed `code:get_object_code(Module)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetObjectCode {
    /// Target module atom.
    pub module: Atom,
}

impl RpcCall for GetObjectCode {
    type Output = Option<ObjectCode>;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_object_code_call(&self.module))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_object_code_reply(reply)
    }
}

/// Typed `code:module_status(Module)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetModuleStatus {
    /// Target module atom.
    pub module: Atom,
}

impl RpcCall for GetModuleStatus {
    type Output = ModuleStatus;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_module_status_call(&self.module))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_module_status_reply(reply)
    }
}

/// Typed `code:module_status()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GetModuleStatusAll;

impl RpcCall for GetModuleStatusAll {
    type Output = Vec<(Atom, ModuleStatus)>;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_module_status_all_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_module_status_all_reply(reply)
    }
}

/// Typed `code:modified_modules()` call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModifiedModules;

impl RpcCall for ModifiedModules {
    type Output = Vec<Atom>;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_modified_modules_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_modified_modules_reply(reply)
    }
}

/// Typed `code:clash()` call.
///
/// `code:clash/0` writes its clash report to the remote RPC caller's
/// group leader and returns only the `ok` completion; the report is
/// delivered separately from this call's return value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Clash;

impl RpcCall for Clash {
    type Output = ();
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_clash_call())
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_clash_reply(reply)
    }
}

/// Typed `code:get_debug_info(Module)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetDebugInfo {
    /// Target module atom.
    pub module: Atom,
}

impl RpcCall for GetDebugInfo {
    type Output = DebugInfo;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_debug_info_call(&self.module))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_debug_info_reply(reply)
    }
}

/// Typed `code:get_doc(Module)` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetDoc {
    /// Target module atom.
    pub module: Atom,
}

impl RpcCall for GetDoc {
    type Output = DocOutcome;
    type Error = CodeError;

    fn encode(&self) -> RpcEnvelope {
        from_wire_envelope(encode_get_doc_call(&self.module))
    }

    fn decode(reply: Term) -> Result<Self::Output, Self::Error> {
        parse_get_doc_reply(reply, "code:get_doc/1")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::CodeError;

    /// `GetDoc::decode` names the call with its arity in error contexts,
    /// matching the envelope label `code:get_doc/1` and the blocking and
    /// tokio wrappers.
    #[test]
    fn get_doc_decode_errors_carry_the_arity() {
        // A well-formed non-badrpc reply of the wrong shape (arity 3).
        let reply = Term::Tuple(vec![
            Term::Atom(Atom::known("ok")),
            Term::Atom(Atom::known("docs_v1")),
            Term::Nil,
        ]);
        let err = GetDoc::decode(reply).expect_err("wrong reply shape must fail");
        match err {
            CodeError::UnexpectedReply { call, .. } => {
                assert_eq!(call, "code:get_doc/1");
            }
            other => panic!("expected UnexpectedReply, got {other:?}"),
        }
    }
}

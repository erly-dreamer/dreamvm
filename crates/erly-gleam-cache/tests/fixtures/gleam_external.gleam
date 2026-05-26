/// A module exercising @external bindings for Erlang and JavaScript.
/// Used by rizer-gleam-cache fixture generation.

/// Read environment variable (Erlang external).
@external(erlang, "os", "getenv")
pub fn getenv(name: String) -> String

/// Encode a string to base64 (needs erlang fallback).
@external(javascript, "btoa", "btoa")
pub fn btoa(data: String) -> String {
  data
}

/// A function with both targets.
@external(erlang, "erlang", "halt")
@external(javascript, "process", "exit")
pub fn exit(code: Int) -> Nil

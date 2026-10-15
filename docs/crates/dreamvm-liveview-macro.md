# dreamvm-liveview-macro

Layer: exempt (compile-time proc-macro crate).

This crate supplies the checked authoring syntax for `dreamvm-liveview`.
Generated code refers only to that crate, without runtime or VM dependencies.

## Scope

- `heex!(AssignsType, "...")` splits flat HTML into static segments and
  escaped `{@field}` text slots. Ordinary Rust field checking rejects unknown
  assigns. A deterministic length-framed static fingerprint identifies the
  rendered tree, and each slot records the assign field it reads.
- `#[derive(Assigns)]` converts a named-field struct through the LiveView SDK's
  scoped atom-keyed field protocol. The socket owns persistent assigns;
  decoded Rust structs exist only during a callback.
- `#[derive(LiveEvent)]` dispatches event names onto enum variants. Unit and
  named-field variants are supported, with optional
  `#[live_event(rename = "...")]`. Only selected fields are decoded from the
  borrowed string-keyed payload.

## Boundaries

The template subset supports flat escaped text dynamics. Arbitrary template
expressions, slots inside tags or attributes, comment/raw-text dynamics,
conditionals, comprehensions, components, and uploads are not
implemented. Unsupported brace expressions are compile errors. Generic
assigns structs and tuple event variants are rejected explicitly.

## Testing

Focused SDK tests compile the generated code, verify static/dynamic splitting,
HTML escaping, fingerprint stability, and enum payload dispatch. Unknown
assigns use Rust's ordinary compile-time field checking. Actual Phoenix and
WebSocket behavior belongs to the runnable application consumer.

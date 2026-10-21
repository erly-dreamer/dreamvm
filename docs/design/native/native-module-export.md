# Native callbacks and companion modules

Status: Current.

A linked Rust function can serve an ordinary BEAM module/function/arity call
through the public scoped `#[bif]` API. An OTP behaviour may retain its own
state as BEAM terms and invoke those functions in the original process. The
[native event handler example](../../../examples/native-event-handler/)
uses the real OTP `gen_event` loop, including normal removal and caught
callback failure, with Rust supplying the callbacks.

## Linked callback dispatch

`#[bif]` registers a module, function and arity through the existing linked
function table. `bif_module!` supplies a common module name. A lexical
callback receives `NativeCall` and `BifArgs`; it projects arguments under the
original term loan and builds a destination-owned result or selects an
exception. Process-aware declarations receive `ProcessBifContext` and may
select an owned same-process BEAM call with a one-shot Rust continuation.
Borrowed terms never cross that suspension.

The executing BEAM caller owns callback state, mailbox, dictionary, roots
and lifecycle. A Rust callback may return a new BEAM state term or keep a
native resource in that term. Rust-owned asynchronous service state instead
belongs in the public process/service APIs. The existing Rustler wrapper
interception path remains distinct: it validates the declared native set
when an unchanged NIF wrapper module commits, rather than advertising a
new module.

`erlang:function_exported/3` observes linked public callbacks. That does not
make a complete loaded BEAM module. `code:ensure_loaded/1`, loaded-code
queries, module attributes and `module_info/0,1` are not synthesized for
arbitrary linked functions. The hidden runtime entry catalog is not a
public module registry or a source of such metadata. A consumer requiring
those operations needs an explicit loaded-module design; dispatch alone
must not be advertised as module publication.

## Companion BEAM code

A companion is an ordinary compiled module that adapts a framework contract
to linked Rust callbacks. It owns code that must remain BEAM code, such as a
real closure, while application computation stays Rust. Its module identity,
exports and loaded-code lifetime come from the ordinary loader.

The [LiveView companion](../rust-liveview.md) supplies the real
`Rendered.dynamic` fun and keeps Phoenix socket/change tracking operations
inside Phoenix. It delegates callback computation to scoped linked functions
under `dreamvm_liveview`. The companion is source plus pinned-toolchain
bytecode, not a second dispatcher or service process.

Use the smallest current consumer to choose between direct callbacks and a
companion. `gen_event` needs no generated BEAM wrapper for its callback
functions. Phoenix needs a loaded view module and a BEAM dynamic closure.
Neither case justifies a generic module-synthesis or publication framework.

See [native functions](../../guides/native-functions.md) for public callback
authoring and [imports](../../reference/rust-sdk/imports.md) for the inverse
Rust-to-BEAM operation.

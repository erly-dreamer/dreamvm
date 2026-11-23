# Rust LiveView

Status: Current library contract; production composition retains independent
qualification under the [structural design](rust-liveview-structural-components.md).

Rust callbacks join the real Phoenix LiveView process. Phoenix keeps Socket,
assign bookkeeping, nested/comprehension diffing, navigation and transport. A
small genuine BEAM companion translates typed bounded Rust outputs to those
framework contracts. No Rust state process or retained view registry exists.

## Framework authority

Historical acceptance pins LiveView 1.1.30 and Phoenix 1.8.9. The exact package
engine/diff source owns Rendered/Comprehension closures, tracking flags, fingerprint
replacement, row variable comparison/movement/removal and nil reuse. The library
adapts these structures rather than implementing an independent diff protocol.
Newer patched consumer dependency locks require separate source/browser proof;
they do not silently replace workspace fixtures or historical acceptance locks.

Rendered has static, dynamic, fingerprint, root, caller. `dynamic` is a real BEAM fun
receiving Phoenix's tracking boolean. Static count is dynamic count plus one.
`root` stays false for stateless fragment semantics. A full render evaluates every
slot. Tracked nil reuses prior content; empty binary clears removed optional
content. Child Rendered/Comprehension values remain structures, not raw HTML.

A native root render eagerly prepares every selected subtree under one shared
budget. Nested BEAM closures never reenter Rust. Comprehension uses shared row
statics/fingerprint, `has_key?` true, `stream` nil and entries
`{key, %{row: bounded_snapshot}, render_fun}`. The row fun returns all prepared values
when tracking is disabled or `:row` changed; otherwise it returns nil slots.
Phoenix itself supplies `vars_changed` and handles fresh keys without tracking.

## Companion callback wire

Session `dreamvm_view` selects immutable Rust metadata. The shipped companion is a
real loaded module, delegating `__live__` metadata to Phoenix. Application Rust
callbacks remain ordinary linked functions, not synthetic loaded native modules.

| Linked function | Inputs after the view key |
| --- | --- |
| `template` | None |
| `mount` | params, session, connect_params, connected |
| `handle_event` | event name, string-keyed payload, original assigns |
| `handle_info` | `%{__dreamvm_value__: message}`, original assigns |
| `handle_params` | params, checked local route, original assigns, connected |
| `resume_host` | wrapped continuation, wrapped result/error, original assigns or nil, connected, allow_event_reply |
| `render_dynamics` | original assigns, Phoenix tracking flag |

`template` returns `{statics, fingerprint, root}`. Callback results are either
`{:ready, reply_or_nil, explicit_assign_fields, pushes, navigation_or_nil}` or
`{:host, static_service_atom, finite_timeout_ms, request, continuation}`. Resume can only
return Ready. The companion creates `{self(), request}`, calls `GenServer.call` on the
same original process and invokes resume once on success/host failure. Process
exit/VM stop suppress completion. No Rust loan or captured closure crosses the wait.

Host failure wrappers carry `:timeout` or `:server_down`; bounded Rust reply decoding
can supply `InvalidReply`. A timeout does not establish whether app work was accepted.
Services answer bounded admission/published projections and retain independent
work/priority/replay owners. App factories capture capabilities per VM; no ambient
map or VM-config hook supplies app authority. Native `HostEnvelope` implements the
ordinary SDK request and tuple codecs.

Mount receives standard framework connect params separately from params/session;
dead render normalizes nil to an empty map. The native callback observes the actual
caller Pid and framework connected flag. Client replay identifiers are public input
and require app validation. Navigation calls `handle_params` through Phoenix's own
lifecycle; it is not manually replayed from mount.

## Publication and safety

`Phoenix.Component.assign` merges final application fields and detects actual value
changes. Optional fields are explicitly nil on output to clear prior presence;
input decoders also accept native omitted Option keys. The adapter protects its
view/connection assigns. Ordered events use `Phoenix.LiveView.push_event`; one optional
navigation uses `push_patch`/`push_navigate`. Only event callbacks may acknowledge an
event; Ready holds the acknowledgement until its host continuation has completed.

Field, callback and render limits bound bytes before copying, actual map candidate
cohorts, logical nested containers, iterative list cells and complete prepared
output. Contextual escaping/typed routes and finite geometry exclude raw HTML,
executable contexts and unrestricted style/URL strings. The macro's supported
HTML/SVG grammar is explicit in its scope and public guide.

Compile public companion source with the pinned toolchain or load the normalized
fixture. Real acceptance uses independently authored ordinary Elixir HEEx on stock
OTP and typed Rust templates on DREAM, plus actual LiveSocket DOM assertions.
Shared handcrafted descriptors are supplementary closure tests, not an independent
semantic oracle. Endpoint, router, layout, authentication, transport budgets and
production offline packaging belong to the consumer application.

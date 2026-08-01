# dreamvm-liveview-macro

Layer: exempt (compile-time macro crate; see ADR 0001 and `layer_excluded_crates`)

Proc-macros for `dreamvm-liveview` (see that crate's scope doc and
`docs/design/rust-liveview.md`).

## Scope

- `heex!(AssignsType, "template")`: compiles an inline HEEx-subset template
  into a `&'static Template<AssignsType>` at Rust build time — the
  `Phoenix.LiveView.Engine` split (N+1 statics, N dynamic slots), a
  FNV-1a-64 fingerprint over the length-framed statics, the single-root
  bit, and per-slot assign dependency sets. `{@field}` rewrites to
  `assigns.field`, so an unknown assign fails rustc's ordinary type check;
  general Rust expressions in `{...}` are supported and dependencies are
  the `@` references they contain.
- `#[derive(LiveEvent)]`: maps event names onto enum variants (snake_case
  or `#[live_event(rename = "...")]`) and decodes named-variant fields from
  the borrowed string-keyed client `Payload<'call>` map. Generated code looks
  up and decodes only fields declared by the selected variant.

## Boundaries

- The v0.8 template subset is flat: dynamic slots are escaped text.
  Conditionals, comprehensions, and components are compile errors by
  construction, not approximations.
- Emitted code references `::dreamvm_liveview` paths only; the macro crate
  has no knowledge of the VM crates.

## Layer

Proc-macro crate; layer-exempt (`layer_excluded_crates`), like
`dreamvm-bif-macro` and `dreamvm-nif-derive`.

## Testing

Behavior is exercised through `dreamvm-liveview/tests/template.rs` (the
macro output is what those tests compile and run). Allocation behavior for
flat and HAMT payload maps is pinned by
`dreamvm-liveview/tests/event_payload_allocations.rs`.

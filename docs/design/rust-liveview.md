# Rust LiveView

Status: Current.

Rust application callbacks join the real Phoenix LiveView channel. Phoenix
keeps the socket, lifecycle, assign bookkeeping, diff engine and transport.
A small companion BEAM module adapts typed Rust results to those contracts.

## Framework authority

The acceptance application locks `phoenix_live_view` to 1.1.30 and Phoenix to
1.8.9. The contract below is checked against that exact Hex package source,
not an assumed callback shape.

`Phoenix.LiveView.Rendered` in `engine.ex` contains `static`, `dynamic`,
`fingerprint`, `root` and `caller`. `dynamic` is a BEAM fun taking one boolean
tracking flag. `diff.ex` invokes it with false on a changed fingerprint, and
with the tracked flag for the same fingerprint. Each dynamic is escaped
HTML data, or nil only for an unchanged slot during a tracked render. Static
segment count is dynamic slot count plus one. Components and comprehension
containers are outside this initial flat template contract.

`Phoenix.Component.assign/2` owns change tracking. The companion never
writes `__changed__` directly. `Phoenix.LiveView.push_event/3` owns outgoing
client events. Channel and utility code validate ordinary mount, event and
info callback returns; callback exceptions follow their original lifecycle.

## Companion and callbacks

Routes select `DreamVM.LiveView.Adapter`, with session
`%{"dreamvm_view" => "counter"}` selecting an application view. The companion
is a real BEAM module, compiled from
`crates/dreamvm-liveview/sources/dreamvm_liveview_adapter.ex`. It delegates
`__live__/0` to `Phoenix.LiveView.__live__/1`, keeping configuration metadata
Phoenix-owned rather than synthesizing a native module registry.

The linked `dreamvm_liveview` functions have these wire shapes:

| Function | Result |
| --- | --- |
| `template(key)` | `{statics, fingerprint, root}` |
| `mount(key, params, session, connected)` | `{assign_updates, pushes}` |
| `handle_event(key, event, payload, assigns)` | `{reply_or_nil, assign_updates, pushes}` |
| `handle_info(key, message, assigns)` | `{assign_updates, pushes}` |
| `render_dynamics(key, assigns, track)` | List of dynamics |

Assign updates are atom-keyed maps. A push is `{binary_event_name, payload_pairs}` and
push lists preserve application order. Payload and reply pairs contain binary
keys; the companion converts them to maps with `Map.new/1`. Nil means no
event reply. The connection flag distinguishes disconnected HTML mount from
connected channel mount, so application work need not be scheduled twice.
Process-aware Rust callbacks observe the actual caller PID. No separately
spawned Rust service owns the view.

Mount adds the reserved `__dreamvm_view__` assign after applying application
updates. Event and info updates cannot overwrite that route identity. Render
fetches the template and constructs the Rendered struct with a real BEAM fun
capturing the current assigns and key. That fun passes Phoenix's tracking
flag unchanged into `render_dynamics`.

Rust typed assigns are decoded from socket terms for each callback. A
callback returns only changed application fields; unchanged fields do not
force an unnecessary Phoenix diff. Dynamic text is HTML-escaped; raw HTML insertion is not exposed. Unknown view keys, invalid callback inputs and failed
Rust callbacks raise through the existing linked-function exception path.

## Packaging and limits

Hosts may compile the companion source with their Phoenix application or
load its shipped normalized BEAM fixture. The companion uses ordinary remote
calls and needs no Phoenix package at its own compilation step. End-to-end
qualification still uses the locked real Phoenix application and its actual
channel/WebSocket exchange.

The library's registration selects Rust callback implementations, not BEAM
module publication. Loaded module queries and callback discovery refer to
the companion. There is no alternate socket, diff algorithm, message queue
or state owner. Live navigation, components, uploads, code migration and
additional lifecycle callbacks need their own complete consumers before
entering this public contract.

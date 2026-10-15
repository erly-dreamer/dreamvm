# Rust counter LiveView

Tokenboard is a small Rust LiveView application using Phoenix's ordinary HTTP
and WebSocket lifecycle. The counter, event enum, and escaped template are Rust
application code. A shipped generic BEAM companion owns the Phoenix socket and
its term-valued assigns.

The example's `beam/` directory supplies only the endpoint, router, and OTP
application supervision. Its test-only `StockCounterLive` is an independent
Phoenix oracle, not a fallback for Rust callbacks.

The executable and wire consumer are being connected to the typed SDK and
companion. The existing [Phoenix application](../../acceptance/phoenix_app/)
retains its independent acceptance routes.

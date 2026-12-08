# DREAM Cookbook

- [Call a DREAM service from Axum](axum-tokio-embedding.md) when your HTTP
  server already owns the Tokio runtime and needs a typed reply or a timely 503.
- [Bound the work a caller can leave behind](backpressure-and-bounded-work.md)
  when a hot mailbox or a CPU-heavy job is holding up other requests.
- [Write a custom grain store](custom-grain-storage.md) to keep a keyed
  actor's state across activations and refuse a write from its previous owner.
- [Compare with OTP and replay a failing CI run](ci-differential-testing.md)
  to check a function against stock Erlang and bring a failing message
  schedule back to your machine.

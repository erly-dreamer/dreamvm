# DREAM cookbook

Put a Rust actor behind an HTTP endpoint, bound its queue, or store grain
state in your own database. For an Erlang or Elixir application, you can
[write the grain in your language](../grains/05-elixir-and-erlang-grains.md)
or [run a fault simulation in CI](ci-differential-testing.md#sweep-fault-schedules-and-upload-the-first-failure).

- [I want to call an actor from HTTP](#i-want-to-call-an-actor-from-http)
- [I want to keep a busy process responsive](#i-want-to-keep-a-busy-process-responsive)
- [I want to store grains in my own backend](#i-want-to-store-grains-in-my-own-backend)
- [I want to check OTP parity or replay a CI failure](#i-want-to-check-otp-parity-or-replay-a-ci-failure)

## I want to call an actor from HTTP

- [Share one node and actor handle across Axum handlers](axum-tokio-embedding.md#share-a-node-and-actor-in-axum-state)
- [Return 503 for an unavailable actor and 504 for a missed deadline](axum-tokio-embedding.md#map-actor-call-failures-to-http-responses)
- [Refuse HTTP requests when all call permits are taken](axum-tokio-embedding.md#cap-concurrent-calls-with-a-semaphore)
- [Finish admitted actor calls before stopping the VM](axum-tokio-embedding.md#drain-actor-calls-on-http-shutdown)

## I want to keep a busy process responsive

- [Reject excess requests for a hot grain key](backpressure-and-bounded-work.md#reject-excess-grain-calls)
- [Bound the wait for a reply and distinguish a timeout from a refusal](backpressure-and-bounded-work.md#give-a-grain-call-a-deadline)
- [Move blocking work onto a dedicated process thread](backpressure-and-bounded-work.md#run-blocking-work-on-a-dedicated-thread)
- [Read mailbox depth before sending an optional update](backpressure-and-bounded-work.md#shed-optional-messages-by-mailbox-depth)

## I want to store grains in my own backend

- [Map the adapter contract to backend transactions](custom-grain-storage.md#map-the-adapter-methods-to-storage-operations)
- [Reject writes from a previous owner](custom-grain-storage.md#fence-out-an-old-writer)
- [Protect newer schemas and replace snapshots and journals together](custom-grain-storage.md#refuse-a-newer-schema-and-replace-history-atomically)
- [Scan one grain type and safely purge a key](custom-grain-storage.md#page-through-keys-and-purge-their-state)
- [Register a custom store and test recovery after passivation](custom-grain-storage.md#register-the-store-and-verify-passivation)

## I want to check OTP parity or replay a CI failure

- [Pin the toolchain for each GitHub Actions job](ci-differential-testing.md#pin-the-ci-toolchain)
- [Compare an Erlang or Elixir module with stock OTP](ci-differential-testing.md#compare-erlang-and-elixir-functions-with-otp)
- [Run a multi-seed fault sweep and upload the failing schedule](ci-differential-testing.md#sweep-fault-schedules-and-upload-the-first-failure)
- [Verify a saved counterexample locally before and after a fix](ci-differential-testing.md#replay-a-counterexample-before-and-after-a-fix)

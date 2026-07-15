# Jiffy native JSON path

## Status

Completed. Jiffy encode and decode now work directly between JSON bytes and
DREAM terms. Neither direction builds a `serde_json::Value` tree.

The encoder uses an explicit task stack and writes into its output buffer. The
decoder is a hand-written, resumable parser that preserves token and container
state across scheduler turns. The crate scope document describes the current
implementation and the remaining indivisible operations.

## Result

The current split measurement is
[Jiffy encode and decode, measured separately](../runs/jiffy-split-2026-07-15.md).
At roughly 23 KiB, encode is 1.30x OTP instructions and 1.88x cycles, within the
2x Jiffy guidance. Decode is 4.07x instructions and 5.13x cycles.

Profiles no longer point to an intermediate JSON tree. Large decode is led by
the parser continuation plus boxed term construction and ownership work. Small
calls are dominated by fixed VM module-resolution and dispatch cost. Those are
separate runtime concerns; a new JSON backend is not the next supported step.

An optional SIMD parser remains possible later, but it has no current evidence
or release need. Reconsider it only with a representative JSON workload and a
profile that identifies parsing itself as the limiting cost.

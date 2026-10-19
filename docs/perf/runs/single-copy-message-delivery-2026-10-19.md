# Single-copy message delivery, 2026-10-19

A message that holds a pid or a reference now copies straight into the
receiver's heap tail, once, at the flat size OTP counts. It used to fall back
to a detached Fragment that was imported into the receiver, which copied the
message twice. A gen_server request and reply both hold a pid and a reference,
so every call took the double copy.

## Change

- The direct message copier admits `Pid` and `Ref` nodes. Each occurrence
  becomes its own cold descriptor in the receiver, as the Fragment import made
  it, and placement still follows OTP's strict-fit rule on the flat size. The
  zero-word global tuple keeps its semantic shell policy and the detached path.
- The traversal indexes and the flat-size memo hash heap coordinates with a
  multiplicative mix instead of SipHash. Their keys are the traversed graph's
  own positions.
- A receiver takes a typed record directly only when its allocation backs the
  record region, which every heap has after its first growth. A fresh process
  still takes the detached path for its first such message.

## Method

Frame-pointer release builds, `perf stat -e instructions:u`, median of three
interleaved runs; attribution with `perf record -c 1000003 --call-graph fp`.
Probe `ping_pong_bench:run/1` with 300000 calls (gs) and the other rows of the
storage record.

## Result

| Row | Before Minstr | After Minstr | Instructions |
| --- | ---: | ---: | ---: |
| gs | 246427 | 194369 | -21.1% |
| ring | 45226 | 45254 | 0.1% |
| counters, parse, ETF, boot | | | unchanged |

On gs the term build, copy and Fragment bucket falls from 57584 to 17913
Minstr; the Fragment detach and import frames are gone from the profile. What
remains of the copy (20.9e9 inclusive) is the per-send traversal index, the
flattened plan arrays and their allocations. A ring hop opens storage 21 times
(was 45), which the law now pins.

## Evidence against OTP

`dream_send_identity_message_diff` sends seven shapes of pids and references
to receivers in both queue modes. Flat size and copy equality match C BEAM.
DREAM's `process_info` heap columns do not follow OTP's fragment accounting
(a register row records the gap), so they are pinned to the placement the
detached path gave; the direct path reproduces it exactly. The existing
max-heap, flat-size and priority-message differentials pass.

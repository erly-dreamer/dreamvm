# Optimized compiler and locker diagnosis (2026-10-08)

## Question and inputs

Determine whether the remaining Unicode compiler timeout and incomplete
Mnesia transactions also occur on the optimized production executable.
Use the original `UNICODE_BATTERY` in
`crates/dreamvm-cli/tests/dream_binary_unicode_diff.rs` and
`CONTENDED_DRIVER` in
`crates/dreamvm-cli/tests/dream_mnesia_concurrency_diff.rs` without changes.
The Unicode child retains its 60-second bound. Mnesia retains its workers
and original 10-second completion window, with two DREAM schedulers.

The input SHA-256 digests are:

- Unicode: `1e5157a18196243e215756e04a6551808fbfecd5ab4f93e3332221e479bc958a`
- Mnesia: `43dc7c2ebe16540e665bf6cacfb04a6880ba5e9f74b7316636fe74bd01754e8a`

This follows the fitting PutList switch and its VM qualification correction.
The source is frozen during diagnosis. Raw output and the CPU capture stay
outside Git.

## Environment and replay

The host is an AMD Ryzen AI Max+ 395 with CPUs 0 through 31 available,
Linux 7.1.6-arch1-1, Rust 1.95.0, and pinned OTP 29.0.5. Cargo uses
`/home/devuser/dream-main-disk`; scratch uses its `tmp` child. Build with
`cargo build --release -p dreamvm-cli --bin dreamvm`, without additional
features or Rust flags. Run each extracted original escript with
`release/dreamvm escript SCRIPT` and the pinned `bin/escript SCRIPT`.
Set `DREAM_OTP_ROOT` to the pinned install, `RUST_LOG=off`, and
`RUST_MIN_STACK=16777216`. Set `DREAM_SCHEDULERS=2` for DREAM Mnesia only.

Compare Unicode's original lines containing `=` and Mnesia's original
lowercase `tag|value` lines. Capture stdout and stderr in files and reap the
child process group on completion or timeout.

## Result and limits

| Original workload | Optimized DREAM | Pinned OTP | Exact output |
| --- | --- | --- | --- |
| Unicode escript | 14.537 seconds | 0.264 seconds | All 63 rows agree |
| Contended Mnesia | 12.698 seconds | 10.220 seconds | Workers and counter both reach 40 |

These are single diagnostic runs including startup, compilation, and the
script's own waits. They establish successful completion on this source;
they do not establish a general throughput result. The unoptimized original
checks still time out before Unicode's first probe and report Mnesia's
workers and counter at 2. Those failures remain acceptance failures.

An earlier bounded mailbox observation in the original Mnesia window finds
release messages pending behind read requests. The optimized completion
shows that this observation alone does not establish a lock protocol
deadlock. Request service cost can delay those releases.

## CPU direction

A complete optimized Unicode capture uses `perf record -e cycles:u -F 199
--call-graph dwarf,16384`. It records 6,309 samples with no reported loss.
The leading self samples include lexical semantic source preparation
(4.62%), an ArcSwap load (3.67%), current VM wire identity projection
(2.79%), and route resolution (2.37%). Caller unwinding does not produce
usable inclusive attribution, so these leaves do not identify one dominant
phase or attribute all ArcSwap work to identity projection.

Source review finds duplicate source opening and wire identity reads when
map-update pair preflight constructs two rooted views of the same immutable
owner and parent role. The next cut shares the existing qualified lexical
loan within that invocation, preserving root, publication, provenance, and
identity checks. It carries no claim to close the full compiler performance
gap. The earlier per-row ETS evaluator hypothesis remains unattributed.

## Invariant-bearing test profile qualification

After sharing the immutable map-pair source loan, the workspace test profile
uses optimization level one with debug assertions and overflow checks enabled.
The original nextest checks pass without changed inputs, comparisons, or
deadlines: Unicode completes in 18.769 seconds and contended Mnesia completes
in 23.586 seconds overall, including both oracle and DREAM legs. Mnesia's
workers and counter reach 40 within the original DREAM completion window.

These results qualify the build-class choice for those checks. Workspace
nextest, gate, and final preflight remain outstanding. The source-loan change
has no isolated performance claim.

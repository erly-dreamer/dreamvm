# Linux clock drift storage

Linux never constructs a drift window. The State field and its producer,
correction update and dirty-window checks are now compiled only for non-Linux
hosts. Standalone drift-estimator tests remain enabled on Linux. Non-Linux
construction and publication retain the same estimator and values.

The matched default-feature release compiler census on x86_64 Linux measures
the actual owning types; they contain no test-only fields:

| Type | Before bytes | After bytes | Removed bytes |
| --- | ---: | ---: | ---: |
| State | 1744 | 72 | 1672 |
| VmClock | 1808 | 128 | 1680 |
| ClockUpdate | 1792 | 120 | 1672 |
| ClockCommitGuard | 1760 | 88 | 1672 |

The separate drift window and its Option both remain1664 bytes in the test
census. That storage is absent from the Linux production owner. The owner
saving is per VM, while proposals/guards are per live update; it is not a
per-process saving. Type layouts exclude Arc headers and other backing. No CPU
copy, RSS, allocator-bin, actual stack-frame or whole-VM memory gain is claimed.

This removes unused storage and adds no runtime path. Timing comparisons are
not needed for this layout-only claim. Existing Linux correction/finalization,
proposal identity, stale/canceled admission, all warp modes and concurrent
readers remain covered by30 passing owning tests and one doctest. Formatter,
owning all-target clippy and fresh-eyes source review pass. Non-Linux field
consumers are all retained under their matching cfg. Native Windows validation
remains official-release qualification under the maintainer's instruction;
Linux cannot establish native Windows behavior.

The [raw census](timer-linux-drift-layout-2026-10-14.json) includes both frozen
source revisions, compiler identity, exact command, complete output and hashes.
Documentation effect: maintainer storage contract only; public clock values
and BEAM publication semantics remain unchanged.


After the layout change, the real clock-monitor fixture again agrees with the
pinned OTP and preserves both tagged notifications through single finalization.
No Windows compile or replay is claimed. F6 is resolved; the timer report has
no remaining findings.

# Inline module-loading leaf profile (2026-10-07)

Machine-readable measurement artifacts stay outside Git. The observations
and replay instructions are recorded here.

## Diagnostic scope

The original `erlang_load_module_returns_the_module_tuple` test retains its
input and shared two-second scan, parse and evaluation deadline. The frozen
executable fails in 6.89 seconds overall, including its separate compiler
work. This is diagnostic attribution, not accepted latency evidence.

The capture uses `perf record -e cpu-clock:u -F 499` without a call graph.
The execution metadata (local artifact)
binds the exact executable digest and compilation interval. The compact
[raw capture](../evidence/c1-inline-leaf-profile-2026-10-07/perf.data.gz),
[leaf addresses](../evidence/c1-inline-leaf-profile-2026-10-07/leaf-script.txt.gz),
[test output](../evidence/c1-inline-leaf-profile-2026-10-07/test.log.gz) and
[diagnostic runner](../evidence/c1-inline-leaf-profile-2026-10-07/run.py.gz)
retain the evidence. The campaign records 3,466 samples with no reported loss.

## Attribution

The persistent scheduler has 1,193 samples. Its approximate final two-second
window has 957 samples; no marker identifies the final evaluation phase.
Compiler entry runs on a distinct thread.

Only one sample hits the dispatcher stack-probe loop, despite its 39-page
frame. This capture does not support changing the dispatcher for probe cost.

The scheduler slot closure has 66 samples at offset `0x22`, exactly inside
its probe loop `0x13, 0x27)`. It reserves 591 pages plus a remainder for a
`0x24fad0`-byte frame, about 2.42 MiB. All these samples occur in the approximate
tail window. The next source review targets this existing lexical slot
boundary and its cold settlement arms, preserving original roots, reduction
accounting, effect ordering and postlease retirement.

Most unresolved libc addresses map to shared vector-copy code. Leaf samples
cannot identify the copied source or caller, so they do not prove error
carrier copying on ordinary instructions.

The local perf report rejects `tid` as a sort key despite returning zero.
Rendering is corrected to `comm,pid,dso,symbol` without rerunning the workload;
the original metadata preserves that limitation.

## Shared settlement follow-up

A fresh capture follows reuse of the existing NIF and simple materialization
installers. The affected interpreter, tuple, record and module-info oracles
pass, as does scheduler clippy. The original module-loading test still fails.
The [frozen metadata (local artifact),
[raw capture](../evidence/c1-inline-leaf-profile-2026-10-07/simple-perf.data.gz),
[leaf addresses](../evidence/c1-inline-leaf-profile-2026-10-07/simple-leaf-script.txt.gz),
[test output](../evidence/c1-inline-leaf-profile-2026-10-07/simple-test.log.gz) and
[runner](../evidence/c1-inline-leaf-profile-2026-10-07/simple-run.py.gz)
retain the unchanged input and deadline.

This capture has 3,583 samples with no reported loss. Its approximate final
two-second scheduler window contains 951 samples. The slot probe receives
58 samples in that window, about 6%; unresolved libc leaves receive 68.
The emitted slot frame probes 560 pages, with total size `0x230fb0`.
Intermediate frame comparisons use different feature compositions and do not
isolate a timing benefit. Probing remains measurable but does not dominate
this capture. Further changes require attribution of the copy source or a
specific semantic boundary, rather than another speculative cold-arm cut.

## One copy caller

A separate one-hit debugger stop at the sampled `Result<(), InterpError>`
error branch qualifies the executable's PIE mapping and persistent scheduler
thread. The [script](../evidence/c1-inline-leaf-profile-2026-10-07/copy-capture.gdb.gz),
[caller stack](../evidence/c1-inline-leaf-profile-2026-10-07/copy-gdb.log.gz),
metadata (local artifact) and
[bounded runner](../evidence/c1-inline-leaf-profile-2026-10-07/copy-run.py.gz)
record an 888-byte copy from `op_make_fun3` preparation. This path normally
returns the stateless-build request after installing its original holder.
The captured generic Try branch makes three copies on its error path.
The stop proves a reachable request-transport caller, not its dominance or
association with the final evaluation phase. Debugger timing is excluded.

Direct result matches now forward this preparation request and canonical
dispatch error without the intermediate generic Try mapping. The interpreter
oracle and clippy pass; the original module-loading timeout remains red.
The emitted comparison (local artifact)
verifies direct tag handling after preparation and after canonical state
reload. The bounded [make-fun assembly](../evidence/c1-inline-leaf-profile-2026-10-07/direct-make-fun.asm.gz)
and [canonical assembly](../evidence/c1-inline-leaf-profile-2026-10-07/direct-canonical.asm.gz)
retain those exact seams. Ordinary error transport still makes two explicit
888-byte copies in make-fun preparation. No isolated timing benefit follows.

## Natural completion deadline

A later [bounded debugger run](../evidence/c1-inline-leaf-profile-2026-10-07/completion-run.py.gz)
stops at the original final evaluation completion timeout. Its
metadata (local artifact)
qualifies the unchanged executable used for the emitted comparison. The
[script](../evidence/c1-inline-leaf-profile-2026-10-07/completion-timeout.gdb.gz)
reads the original dispatch owner, function metadata and lexical IP without
inferior calls. The [observation](../evidence/c1-inline-leaf-profile-2026-10-07/completion-gdb.log.gz)
identifies `erl_anno:set_anno/3` at IP 556, inside its original function range,
through local tail-call dispatch and public BIF lookup. The request is
`erl_eval:exprs/2`, with about 560 ms remaining after scan and parse.

This identifies one live evaluation site, not its dominant cost or proof that
module loading has begun. Debugger timing remains excluded. The unrelated
runtime-debugger local interception now rejects module and arity before pure
function metadata probes; matching interception retains the same checks.
The original timeout and its remaining cause are still open.

Pinned OTP's `erl_eval:exprs/2` runs `check_command/2` before evaluation.
That check calls `erl_lint:exprs_opt/3`, whose `set_file(Exprs, "nofile")`
rewrites the complete expression annotations through `erl_parse:map_anno/2`
and `erl_anno:set_file/2`. The decimal binary input names one integer AST node
per compiled byte. This source chain supplies a concrete pre-evaluation reason
to reach the observed annotation function; the single stopped MFA does not
prove its caller chain or establish a dominant cost. The required OTP lint
traversal cannot be skipped to make the deadline pass.

The reachable public process resolver and selected call-route snapshot no
longer construct temporary module and function strings on ordinary untraced
local-call misses. Their affected resolver and trace checks pass. The original
module-load deadline still fails, so these allocation removals do not establish
a latency improvement or close the remaining evaluation cost.

## Qualified annotation caller chain

A subsequent natural-deadline capture uses the frozen executable built after
both temporary lookup-key allocation removals. Its
metadata (local artifact)
records the compiled revision, executable digest, unchanged input and original
deadline. Later future-process tracing changes are not part of this binary.
The [bounded runner](../evidence/c1-inline-leaf-profile-2026-10-07/call-chain-run.py.gz)
and [script](../evidence/c1-inline-leaf-profile-2026-10-07/call-chain-timeout.gdb.gz)
make no inferior calls or graph projections.

The [capture](../evidence/c1-inline-leaf-profile-2026-10-07/call-chain-gdb.log.gz)
qualifies the retained current MFA as `erl_anno:set/3`, with its newest original
return frames in `erl_parse:-map_anno/2-fun-0-/3` and recursive
`erl_parse:modify_anno1/3`. This directly establishes the annotation traversal
caller chain at the final evaluation timeout, with about 586 ms of the shared
scan, parse and evaluation budget assigned to that request.

The persistent scheduler is between interpreter slices, reading the heap
observation used to arm allocation pressure. Its retained IP describes the
slice tail, not a simultaneously executing opcode. Neither this snapshot nor
debugger elapsed time establishes a dominant cost. The original deadline
remains red; the next source review examines whether that allocation-pressure
consumer needs the complete heap observation.

## Narrow slot-entry projection follow-up

Slot admission now reads only the original heap's young limit and checked
occupied direct-word extent. Collection decisions retain the complete heap
observation, including occupied cold-record debt and binary policy. The
existing combined-pressure test, selected heap authority tests and affected
clippy pass. The original inline deadline still fails.

A fresh small leaf capture retains its
compiled provenance (local artifact),
[runner](../evidence/c1-inline-leaf-profile-2026-10-07/young-pressure-run.py.gz),
[raw samples](../evidence/c1-inline-leaf-profile-2026-10-07/young-pressure-perf.data.gz),
[leaf addresses](../evidence/c1-inline-leaf-profile-2026-10-07/young-pressure-leaf-script.txt.gz),
[report](../evidence/c1-inline-leaf-profile-2026-10-07/young-pressure-leaf-report.txt.gz),
[test output](../evidence/c1-inline-leaf-profile-2026-10-07/young-pressure-test.log.gz)
and summary (local artifact).
There are 3,568 samples with no reported loss. The persistent scheduler has
1,199 samples; its approximate final two-second window has 954. The slot
closure at offset `0x22` receives 50 tail samples, and unresolved libc leaves
receive 51. These remain a small portion of that shared scan, parse and
evaluation window. There is no final-expression phase marker or caller stack
in this capture, so it proves neither a dominant cost nor an isolated timing
benefit. Further repair needs a specifically attributed semantic consumer;
another speculative slot-arm cut does not follow from this capture.

## Current success-case budget qualification

The module-load case certifies the prepared-code reference, exact
`{module, adder}` result and subsequent `adder:add/2` call. Its local
two-second timeout is a test execution budget, not a public latency contract.
The public live-source contract still applies one caller deadline across
scanning, parsing, evaluation and reply; cancellation behavior is unchanged.

A current ordinary default debug executable runs the unchanged decimal binary
input to completion with a ten-second success-case budget. Temporary monotonic
phase markers are removed after diagnosis. Serialized cold-VM observations are:

| Run | Scan seconds | Parse seconds | Evaluation seconds | Shared pipeline seconds |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 0.492 | 0.870 | 2.018 | 3.380 |
| 2 | 0.498 | 0.888 | 2.065 | 3.451 |
| 3 | 0.498 | 0.879 | 2.030 | 3.407 |

Every run reaches the original load and callability assertions. The subsequent
small call retains its original two-second budget. The uninstrumented exact
nextest case also passes in 8.193 seconds, including the separate compilation
and both live evaluations. Replay it with `cargo nextest run -p dreamvm-test
--test inline_source -E 'test(=erlang_load_module_returns_the_module_tuple)'`.
These observations justify the bounded success-case budget; they establish
neither a latency improvement nor quiet-host performance acceptance. Cold OTP
source execution remains a performance gap. Raw diagnostic output and binary
digests stay outside Git.

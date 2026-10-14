# Scalar comparison preparation in persistent-term operations

Documentation effect: maintainer evidence. Projecting scalar roots before
reserving traversal scratch reduces user instructions and perf task-clock
in a complete
persistent-term/HAMT consumer. Select the existing scalar comparison directly
and retain the compound traversal. The parser control shows no supported
regression. This is a local improvement, not historical performance recovery.

## Comparison

Both frozen ordinary release CLI executables use identical source, with the
normalized binary-copy change selected in both. The candidate alone enables
`dreamvm-term/perf-scalar-root-preparation`. Source revisions, executable hashes,
commands, probe source and BEAM digest, raw samples, and host snapshots are in
[the comparison data](scalar-root-preparation-2026-10-14.json).

The candidate projects left then right once. Scalar pairs use the canonical
exact/equivalent equality or total-order comparison with the same single
comparison receipt. They need no task or memo traversal allocation. Mixed and
compound pairs reuse the projected roots in the existing fallible traversal.
Source qualification remains required; projection refusals precede traversal
capacity refusals. This does not remove other source preparation or the
separate lexical reader's workspace admission.

The probe repeats the committed real BEAM fixture
`selected_persistent_term_hybrid_detach:run/0` in one process. Each iteration
starts from an activated numeric-key HAMT, adds a compound overlay key, forces
major GC, and exercises persistent-term put, put_new, get, enumeration and erase.
The compound roots and shared values remain part of the workload. The wrapper
checks each result and reports `{100,hybrid,34,true,missing}`. Pinned OTP 29.0.5
and both frozen DREAM executables agree. The wrapper is compiled with pinned
OTP; its exact source is retained in the data.

The same-source control runs `subsys_binparse:run(1048576,20)`. Every invocation
returns `{1048576,33816576,4096,4097,1044480}`. The original historical 200-pass
input remains a separate obligation.

All agents pause builds and tests for each comparison. The existing fixed-work
runner pins CPU 2 on the AMD Ryzen AI Max+ 395, using the powersave governor,
symmetric warmups and seven interleaved pairs for both A/A and A/B. Perf
task-clock:u and user-event instructions:u/cycles:u include VM startup and
the Python RSS observer. Peak RSS is the workload child wait4 ru_maxrss.
Independent wait4 child user-plus-system CPU was not collected.

## Results and limits

| Persistent-term metric | A/A delta | Control median | Candidate median | A/B delta |
| --- | ---: | ---: | ---: | ---: |
| User instructions | +0.012% | 16,885,600,166 | 16,130,803,761 | -4.470% |
| User cycles | +0.029% | 7,193,515,007 | 6,878,171,373 | -4.384% |
| Perf task-clock, ms | +0.053% | 1,453.21 | 1,393.21 | -4.129% |
| Workload peak RSS, KiB | -1.434% | 201,668 | 203,020 | +0.670% |

Instructions, cycles and task-clock ranges separate. RSS ranges overlap, so
there is no measured memory reduction or regression. Direct-crate controls
prove zero traversal scratch for scalar pairs, while compound refusal and
canonical numeric laws remain covered; they do not measure whole-VM allocator
calls.

| Parser control metric | A/A delta | A/B delta |
| --- | ---: | ---: |
| User instructions | -0.034% | +0.012% |
| User cycles | +0.242% | -0.991% |
| Perf task-clock | +0.176% | -1.018% |
| Workload peak RSS | -0.700% | -0.099% |

Parser sample ranges overlap. This control supports neither a parser gain nor
a regression. The affected result covers the combined equality and total-order
preparation change in this complete consumer; it does not attribute their
individual contributions or establish a dictionary BIF improvement. Selection
removes the experiment flag and retains the checked mixed/object path.

# Borrow the authoritative mailbox-await watch

This inactive direct-crate `mailbox-await-borrowed-watch` feature qualifies
F273 and its shared immutable-observation root in F127. The process crate owns
the provider; the scheduler feature selects its only runtime consumer. No
facade forwards this feature. Documentation effect is maintainer-only; the
public process model and SDK remain unchanged.

The original feature-off provider, matcher and scheduler branch remain the
comparator. Candidate selection still checks the exact Scanning generation
before touching its independent cursor. Only after that selection does the
provider borrow the two original watch references. It classifies the actual
inbox words under the same lexical term loan, drops those loans, and invokes
the unchanged cursor advance or message claim. Matching ordinal, ordinary and
alias reference projection, receive-token custody and placeholder removal stay
unchanged. Only a preparation result and the same holder's timeout scalar
escape. No watch identity, cleanup authority or process word escapes.

The related timer observation uses one immutable Scanning-holder predicate to
return its original generation if the exact deadline matches and has not
already fired. Original routed expiry, service nomination, refusal, and final
generation-qualified timeout write remain separate and unchanged. Missing,
later-generation, already timed-out and non-Scanning holders keep their old
no-op disposition. This removes owning scan and cleanup snapshots without
creating a timer cache or readiness flag.

The candidate-only borrowed iterator changes a provider boundary, so source
inspection alone does not select it. Both helper bodies are retained only for
matched qualification; delete the losing body and selector after the verdict.

## Qualification before measurement

Run process and scheduler formatters and focused tests under both feature
sets. Existing actual Process/heap fixtures check reply and DOWN ordinal,
trace-token and placeholder custody; the candidate also checks empty scanning,
stale generation, timed-out scanning and non-Scanning refusal. Existing real
mailbox-await and native-get-state bytecode tests must cover the consuming
scheduler, including destination refusal, interruption and terminal retry.
Check ordinary direct-crate libraries and observer compositions without a
workspace sweep. All execution remains serialized by the integrator.

Proposed owning component rows exercise the actual process scan provider with
an empty inbox; immediate ordinary/alias reply and DOWN; one and many actual
nonmatching messages before a match; already timed-out populated scans; and
deadline observation for live, mismatched and retired generations. Use actual
Process/heap owners and staged inbox entries, not a substitute matcher. A
structural component row must be labeled as such; it does not establish
application throughput or bytecode execution. Root must review the bounded
schema and exact event/result digests before a benchmark harness is added.

Build matched ordinary release libraries with identical allocator, fixtures,
profiles and features apart from this private choice. Freeze committed source,
binary and helper bindings, smoke every row, then run quiet pinned A/A and at
least seven interleaved A/B pairs. Record child CPU, user instructions/cycles,
PMU scheduling, RSS, source setup/retirement work and code size. Include populated
and immediate-match controls and shared-VM/threaded controls if the selected
owning boundary shares mutable state. Keep the candidate only when the measured
cost and readability justify the borrow/result boundary; otherwise delete it
and retain the rejection evidence. No numeric gain is claimed yet.

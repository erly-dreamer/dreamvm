# <Question or operation>

Use this template when a comparison needs a durable explanation. A simple
local fix can use a dated result and its commit rationale. Record enough to
reproduce the decision, without a transcript of every iteration. Keep useful raw
output in a working directory outside the repository. Do not commit session
JSON/JSONL, compressed dumps, logs, profiles, or host and environment inventories.
Review this summary for host paths, identifiers, and incidental environment
details before committing.

## Question

Name the real consumer, current cost, smallest candidate, and why it could help.
State the relevant correctness, ownership, or resource constraint. Name a
specific unsafe scope and its required evidence only if one is involved.

## Comparison

Record frozen source/executable, inputs, features, toolchain, host/scheduler
settings, comparator, and replay command. Separate diagnostic instrumentation
from ordinary-build timing. Choose CPU, instructions, latency, throughput, or
memory according to the question. Use focused checks while prototyping.

## Result and decision

Give before/after observations, uncertainty, output/semantic controls, and
cross-workload tradeoffs. Keep useful small gains; added complexity needs value
that pays for it. Readability can justify a neutral change, not an unexplained
regression. There is no fixed percentage threshold.

Name the retained change or why the candidate was rejected, what remains
unproven, and when to reopen. Remove losing runtime source and keep a concise
sanitized Markdown finding, replay commands, relevant settings, and small useful
tables. Permanent raw
receipts are not required. Do not require a permanent branch, selector, observer,
or new full-suite run merely to record a negative result.

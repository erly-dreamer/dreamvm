# erly-crashdump test fixtures

## minimal.dump

Captured from a real OTP node; the retired `cargo xtask gen-crashdump-fixtures`
xtask selector (today's xtask dispatch has no such selector) automated this.
Produced by running:

    erl -noshell -eval 'erlang:halt("test crash").'

on a fresh OTP 28 node. The committed capture predates the current
`mise.toml` pin (OTP 29.1.2); the capture stays useful as an
OTP-produced byte stream, while the pinned OTP governs new fixture and
oracle work. Exercises every required header field and the basic
section set.

## with-many-processes.dump

Captured from a real OTP node by the same retired
`cargo xtask gen-crashdump-fixtures` selector as `minimal.dump`. Produced by running:

    erl -noshell -eval '[spawn(fun() -> receive after infinity -> ok end end)
      || _ <- lists:seq(1, 1500)], erlang:halt("many processes").'

Exercises the process-table parser at non-trivial scale (>1000 processes).

## with-distribution.dump

**Hand-crafted.** Regeneration of this fixture requires two cooperating OTP
nodes to form a cluster before halting, which is brittle to automate in a
synchronous xtask (EPMD port conflicts, race conditions at connect-time).

The fixture is a minimal valid crash dump with the distribution sections
(`=node`, `=visible_node`, `=hidden_node`, `=not_connected`) hand-constructed
to exercise the distribution parser without requiring a real cluster.

If a genuine cluster-dump fixture is needed, the approach is:
1. Start an EPMD daemon manually: `epmd -daemon`
2. Start two nodes and connect them:
   `erl -name peer1@localhost -setcookie test`
   `erl -name peer2@localhost -setcookie test`
   In peer2 shell: `net_adm:ping('peer1@localhost').`
3. In peer1 shell: `erlang:halt("distribution test").`
4. Copy the resulting `erl_crash.dump` to this file.
5. Refresh the oracle from the new capture (see below).

## crashdump_oracle.toml

Committed differential oracle. It was produced by a retired pair: the
`gen-crashdump-oracle` xtask selector, a Rust generator
(`crates/xtask/src/oracle/crashdump.rs` at retirement) that drove the
Erlang probe `crates/xtask/oracles/crashdump/probe.erl` over each
fixture and wrote this TOML from the probe's aggregate TSV rows. Both
halves were retired when the erly crates were consolidated; neither is
in the tree, and running the probe alone only prints those TSV rows.
To refresh, restore the generator and the probe from repository
history and re-run them against the mise-pinned OTP. The retired pair
predates the field-level first-row slice keys, so refreshed entries
carry only the aggregate fields; any first-row slices are hand-authored
additions on top.
Do NOT hand-edit the aggregate fields for `minimal.dump` and
`with-many-processes.dump` entries --
those values are extracted by `crashdump_viewer` running against the pinned OTP
toolchain and are the authoritative differential reference per ADR 0008.

**`with-distribution.dump` is not in the oracle.** Because that fixture is
hand-crafted, `crashdump_viewer` cannot extract meaningful field values from
it (the synthetic shape does not correspond to a real crash), so it cannot
participate in OTP differential testing. It has no oracle entry; its
distribution-section assertions live in `realfixture.rs`. The fixture exists
to exercise the distribution-section parser.

If a genuine cluster-dump fixture is substituted in the future (see above),
add its OTP-extracted entry to the oracle.

## Heap-section coverage matrix

Higher-layer consumers that exercise heap-related sections (`=proc_heap`,
`=literals`, `=binary`) -- a crashdump resolver and a crashdump diff layer --
get useful fixture coverage from
`minimal.dump` and `with-many-processes.dump` only. `with-distribution.dump`
has zero `=proc_heap` / `=literals` / `=binary` sections by construction
(it is a synthetic distribution-only fixture, see above), so heap-related
self-tests against it are vacuous (`diff(x, x)` is empty trivially because
both sides have no heap data; resolver counts are 0/0/0/0).

Future agents adding heap-shape tests must use `minimal.dump` or
`with-many-processes.dump`. Adding heap data to `with-distribution.dump`
requires either regenerating against a real cluster (steps above) or
hand-extending the synthetic sections, neither of which is queued.

## frame-refs.dump

Cut from Rizer `simulator-data/scenarios/slow_ledger/erl_crash.dump`: header,
process, stack and heap sections for `<0.186.0>`, and the local node name.
The end marker closes the cut fixture; the section bodies are unchanged.

# OTP version bump procedure

DREAM pins its BEAM reference toolchain in `mise.toml` (currently
OTP 29.0.5 / Elixir 1.20.3-otp-29 / Gleam 1.18.1).  "Bumping
OTP" means moving that pin to a new release and regenerating every
artefact that was produced against the old version.  This document
describes the full procedure, the risk surface, and how to revert
cleanly.

The discipline is mandated by `docs/stewardship/ecosystem-citizenship.md`
("No silent OTP-version drift") and `docs/decisions/0008-differential-testing.md`
("Bumping the pinned OTP version means regenerating every oracle and
reviewing every diff.  This is expensive; it is the right expensive."),
and structured by `docs/decisions/0039-version-stamp-and-peer-matrix.md`
(the version-stamp and two-tier validation architecture).

## Automated workflow (ADR 0039)

Most of the manual steps below are now orchestrated by two xtask
commands, introduced with ADR 0039:

1. `cargo xtask regen-canonical` regenerates every fixture and oracle
   against the pinned toolchain in dependency order, then runs
   `check-version-stamps`. One command replaces the per-artifact manual
   regeneration described in sections 2-5 below.
2. `cargo xtask check-version-stamps` (also in the default preflight)
   asserts that `mise.toml`, the `PINNED_OTP/ERTS_VERSION` constants,
   and every oracle `otp_version` stamp agree with the pin, so anything
   the regenerator missed fails the gate rather than shipping as silent
   drift.

The manual steps below remain the reference for what regen-canonical
automates, for diagnosing a regen-canonical failure, and for the edge
cases (messaging transcript, r4 RELEASES, trybuild snapshots) that need
individual attention.


## Scope

This procedure applies to:

- **OTP minor bumps** (29.0.1 -> 29.1, 29.x -> 29.y).  Low risk;
  compiler output and BIF semantics rarely change.
- **OTP major bumps** (29.x -> 30.x).  Higher risk; opcode table,
  chunk format, and distribution wire flags may change.  Follow the
  same procedure; expect more diff review.

The Elixir and Gleam pins travel with OTP.  When bumping OTP, also
bump Elixir to the release whose `-otp-NN` suffix matches the new
major OTP version.  Gleam is bumped only when a fixture needs a newer
compiler.


## What changes when OTP bumps

### 1. Fixture .beam files (high risk of diff)

Every `.beam` in the three fixture locations is compiled by `erlc`
against the pinned OTP:

- `crates/dreamvm-test-fixtures/fixtures/` (~80+ modules)
- `crates/dreamvm-sched/fixtures/` (boot protocol modules)
- `crates/dreamvm-logging/fixtures/` (log handler)

These must be regenerated against the new OTP via `cargo xtask
gen-fixtures`.  The tool records the OTP version in each location's
`.provenance.toml`; `cargo xtask check-fixture-provenance` (wired
into `just gate`) detects staleness.

Typical diff: most `.beam` files change because the `CInf` chunk
embeds the compiler version even with `+deterministic`.  Inspect
unexpected functional diffs: a difference in the `Code` chunk means
the new `erlc` compiled a function differently.  That is worth a
read.

### 2. OTP-module copies in fixtures/otp/ (exact-byte drift)

`crates/dreamvm-test-fixtures/fixtures/otp/` holds verbatim copies
of 19 OTP behaviour modules (gen_server, supervisor, lists, logger,
...).  These are copied byte-for-byte from the pinned OTP install.
`cargo xtask verify-otp-fixtures` detects drift by byte-comparing
each committed file against the live OTP install.

These files must be re-copied from the new OTP installation after the
pin is updated.  Use `code:which/1` via `mise exec -- erl` to locate
the current path, then copy each module:

```
mise exec -- erl -noshell -eval 'io:put_chars(code:which(gen_server)), halt().'
```

### 3. Oracle artifacts (intentional diff = OTP behaviour change)

The following crates have committed oracle artifacts:

- `dreamvm-bif-erlang`: `bif_oracle.toml`, `zlib_oracle.toml`
- `dreamvm-interp`: `interp_oracle.toml`
- `dreamvm-process`: `process_oracle.toml` (including mailbox/receive-order
  behavior owned by the process runtime)
- `dreamvm-messaging`: `tests/fixtures/messaging_oracle.etf`
- `dreamvm-sched`: `gc_stress_oracle.toml`
- `dreamvm-bif-lists`: `lists_oracle.toml`
- `dreamvm-bif-maps`: `maps_oracle.toml`
- `dreamvm-ets`: `ets_oracle.toml`
- `dreamvm-persistent-term`: `persistent_term_oracle.toml`
- `dreamvm-code-server`: `code_server_oracle.toml`
- `dreamvm-bif-crypto`: `crypto_oracle.toml`
- `dreamvm-bif-asn1`: `asn1_ber_oracle.toml` (full regen, not spot-check)
- `dreamvm-bif-pg`: `pg_oracle.toml`
- `dreamvm-logging`: `logger_oracle.toml`
- `dreamvm-error`: `exception_oracle.toml`
- `dreamvm-bif-jiffy`: `jiffy_oracle.toml` (conditionally live)
- `dreamvm-atom-table`: `atom_table_oracle.toml`
- `dreamvm-port`: `port_oracle.toml`

Run `cargo xtask gen-all-oracles` after updating the pin.  Each
generator drives the real OTP toolchain and compares against the
committed oracle; divergences are printed.

Regenerate the messaging ETF transcript with `cargo xtask
gen-messaging-oracle`, then update its `tests/fixtures/.provenance.toml` OTP
version. Review the stable protocol projection with `cargo xtask
gen-messaging-oracle --verify`; raw pids, refs, node names, and connection ids
are expected to change.

For spot-check oracles (most of the above): the generators report
pass/fail but do not rewrite the oracle file.  If an oracle diverges
after a bump, the entry must be updated by hand against the new OTP
and the provenance block updated (`otp_version`, `generated_at`).
This is intentional: the oracle is a curated commitment, not a
generated artifact.  Hand-editing an oracle is the normal response
to a confirmed OTP-behaviour change; see ADR 0008 Section "When the
oracle is wrong."

For `gen-asn1-oracle`: this generator does do a full rewrite.  Run it
and commit the new file.

### 4. BIF compat matrix (new BIFs / deprecations)

OTP minor and major releases may add new BIFs or deprecate existing
ones.  After regenerating fixtures and oracles, run:

```
cargo xtask bif-gap-sweep
cargo xtask check-compat-matrix
```

`bif-gap-sweep` enumerates OTP modules DREAM does not yet implement
and lists any new MFAs.  `check-compat-matrix` cross-checks
`docs/reference/beam-compat-matrix.md` against the BIF registry; new OTP
modules that have no matrix row will surface as MISSING findings.

Update `docs/reference/beam-compat-matrix.md` to reflect the new OTP surface.
New BIFs that DREAM does not yet implement should be added as
`unimplemented` rows.

### 5. Opcode table in erly-beam-disasm (major bumps only)

The opcode table lives at
`~/projects/erly/crates/erly-beam-disasm/src/opcodes.rs`.  The table
is hand-derived from `lib/compiler/src/genop.tab` in the OTP source
tree.  On a major OTP bump (e.g. 29.x -> 30.x), diff the new
`genop.tab` against the old one:

```
diff ~/github/erlang/otp/lib/compiler/src/genop.tab \
     <(git show <old-otp-tag>:lib/compiler/src/genop.tab)
```

New opcodes appended to the table must be added to `opcodes.rs`.
Changed arities are breaking and need DREAM IR / interpreter updates.
Removed opcodes: mark `deprecated: true` in the table (they still
appear in pre-bump `.beam` files).

This change lives in the erly workspace, not DREAM.  Coordinate with
the erly bump before landing the DREAM bump.

### 6. Distribution wire flags (major bumps only)

OTP major releases may introduce new distribution capability flags
(defined in `lib/kernel/include/dist.hrl` in OTP source).  Check the
diff in `dist.hrl` for new `DFLAG_*` constants.  New flags accepted
by the remote OTP node will appear in the handshake; DREAM's
`dreamvm-distribution` crate must be updated to at least pass them
through, or negotiate them off, as appropriate.

Run `cargo test -p dreamvm-distribution --test live_node` (requires
`TEST_ERL_SNAME` set to a running OTP node name) to validate the
handshake after any dist-flag changes.

### 7. Per-surface key parity re-checks (any bump)

Some BIF surfaces are verified key-by-key against the pinned OTP,
and their key sets move between releases. `bif-gap-sweep` catches
new MFAs, not new *keys* on existing BIFs; these need a per-surface
look against the new OTP source:

- `erlang:process_info/2` key coverage (~41 keys at OTP 29; a
  missing key surfaces as a silent badarg).
- `erlang:statistics/1` keys, including `exact_reductions`.
- `erlang:port_info/{1,2}` extended keys.
- `erlang:system_info/1` newly-added keys.
- The pinned-version constants in
  `crates/dreamvm-interp/src/dispatch/runtime_system_info.rs`:
  `PINNED_OTP_MAJOR` (`otp_release`), `PINNED_OTP_VERSION`
  (`system_version` banner), and `PINNED_ERTS_VERSION`
  (`system_info(version)`: the ERTS version the new OTP ships;
  read it from the mise install's `releases/*/start_erl.data`, the
  same authority `xtask/src/install.rs::erts_vsn_for_otp` uses).
  The otp_release constant sat a full release behind once; tests in
  `dreamvm-sched/tests/erlang_runtime_bifs.rs` pin all three now,
  so a missed bump fails the suite.


## Full procedure

Work in a dedicated worktree branch.  Do not land directly to main.

### Step 1: Update the pin

Edit `mise.toml`:

```toml
[tools]
erlang = "<new-version>"          # e.g. "29.1"
elixir = "<matching-release>"     # e.g. "1.20.1-otp-29"
```

Run `mise install` to fetch the new toolchain.  Verify:

```
mise current
erl -noshell -eval 'io:put_chars(erlang:system_info(otp_release)), halt().'
```

### Step 2: Regenerate fixtures

```
cargo xtask gen-fixtures
```

This recompiles every `.erl` source under the three fixture locations
against the new `erlc` and updates `.provenance.toml` with the new
`otp_version` and source hashes.

After regeneration, run:

```
cargo xtask verify-fixtures
cargo xtask check-fixture-provenance
```

Both must pass before continuing.

### Step 3: Re-copy OTP module fixtures

For each module in `crates/dreamvm-test-fixtures/fixtures/otp/`:

```
# Find the path in the new OTP install:
mise exec -- erl -noshell -eval \
  'io:put_chars(code:which(gen_server)), halt().'

# Copy:
cp "$(mise exec -- erl -noshell -eval \
  'io:put_chars(code:which(gen_server)), halt().')" \
  crates/dreamvm-test-fixtures/fixtures/otp/gen_server.beam
```

Repeat for all 19 modules.  Then verify:

```
cargo xtask verify-otp-fixtures
```

### Step 4: Regenerate and audit oracles

```
cargo xtask gen-all-oracles
```

For each FAIL in the output:

1. Read the divergence carefully.  Is it DREAM that changed, or OTP?
2. If OTP changed: verify against OTP source or release notes.  Update
   the oracle entry by hand.  Update the `[provenance]` block
   (`otp_version`, `generated_at`).
3. If DREAM changed: that is a regression.  Fix DREAM first; do not
   update the oracle.
4. Re-run the individual generator (`cargo xtask gen-<crate>-oracle`)
   to confirm the fix.

For `gen-asn1-oracle` (full regen):

```
cargo xtask gen-asn1-oracle
git diff crates/dreamvm-bif-asn1/tests/oracles/asn1_ber_oracle.toml
```

Review the diff; all entries must be traceable to OTP's ASN.1 BER
encoding, not to DREAM-internal changes.

### Step 5: Update the compat matrix

```
cargo xtask bif-gap-sweep
cargo xtask check-compat-matrix
```

For each MISSING finding: add a row to `docs/reference/beam-compat-matrix.md`
with the correct module name and initial status (`unimplemented` if
not yet implemented, or the correct status if it is).

For each STATUS-MISMATCH or STALE finding: correct the row.

Then run the per-surface key parity re-checks (section 7 under
"What changes when OTP bumps") on any bump, not just major ones;
`bif-gap-sweep` does not cover new keys on existing BIFs.

### Step 6: Check the opcode table (major bumps only)

Diff `genop.tab` between old and new OTP.  If opcodes were added,
update `~/projects/erly/crates/erly-beam-disasm/src/opcodes.rs`.  Land
the erly change before this DREAM PR.

### Step 7: Run preflight

```
just preflight
```

This runs:
- `cargo fmt --check --all`
- `cargo build --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo nextest run --workspace`
- `cargo test -p dreamvm-process --lib`
- `cargo test --workspace --doc`
- `cargo xtask check-layers`

Plus the JIT-unsafe-feature path.  All must pass.  The test stage uses the
`mise.toml`-pinned `cargo-nextest` (parallel, slow-timeout-bounded), installed
by `mise install` with the language toolchain.

### Step 8: Run acceptance (if infrastructure available)

```
just acceptance
```

The acceptance harness boots a real DREAM node cluster and exercises
Phoenix LiveView + PubSub + Presence.  A clean run here is strong
evidence that the bump did not break the application layer.

### Step 9: Commit

Land as a single commit:

```
docs/infra: bump OTP pin to <new-version>

Regenerated .beam fixtures, otp/ module copies, and all
committed oracles against OTP <new-version> / Elixir <version>.

Oracle diffs audited:
- <module>/<bif>: <brief description of any semantic change>
- ... (list significant diffs; "no semantic changes" if clean)

BIF compat matrix: <summary of additions>
Opcode table: <"unchanged" or description of additions> (major only)

Ecosystem-citizenship.md discipline; ADR 0008.
```

The commit message body summarises every oracle diff that required a
manual entry update.  This is the audit trail for reviewers.


## Risk surface

The areas most likely to produce breakage on a version bump, in
rough probability order:

| Area | Risk | Indicator |
| ---- | ---- | --------- |
| Oracle spot-checks | Medium (minor), High (major) | `gen-all-oracles` FAILs |
| OTP module copies | Medium (any version) | `verify-otp-fixtures` DRIFT |
| .beam CInf chunk | Low (compile metadata) | all fixtures diff but Code chunk unchanged |
| New BIF MFAs | Low (minor), Medium (major) | `bif-gap-sweep` new rows |
| Opcode table | Low (minor), High (major) | `genop.tab` diff |
| Dist wire flags | Low (minor), High (major) | `live_node` test failure |
| Elixir compiler behaviour | Low (minor), Medium (major) | acceptance suite divergence |

**Highest actual risk on a major bump**: the opcode table and
distribution wire flags.  These are structural changes to the `.beam`
format and the cluster handshake; both require code changes in erly
and DREAM respectively, not just oracle updates.

**Most common noise on a minor bump**: `.beam` CInf chunk changes.
Every fixture will have a different hash because `erlc` embeds its
own version.  This is expected and harmless; the `Code` chunk (actual
instructions) is what matters.


## Recovery: how to revert cleanly

If the bump breaks preflight or acceptance and the fix is not
straightforward:

1. Revert the `mise.toml` change.
2. Run `mise install` to re-activate the old toolchain.
3. Run `cargo xtask gen-fixtures` to restore the old `.beam` files.
4. Check out the old oracle files from git.
5. Check out the old OTP module copies from git.
6. Run `just preflight` to confirm the revert is clean.

The bump is isolated to its own branch, so reverting is a
`git checkout main` away.  Nothing should have landed to main.

If the issue is in erly's opcode table (major bump): the erly change
also lives on its own branch.  Revert both independently.


## Coordination with erly

DREAM consumes erly via path dependency (`../erly/`).  The mise.toml
pin in DREAM and erly must agree: both must pin the same OTP major
version (the `-otp-NN` suffix on the Elixir pin).

On a major OTP bump that requires opcode table changes:

1. Land the opcode table update in erly first (its own PR).
2. Pull the erly bump into DREAM's working branch.
3. Proceed with this procedure.

On a minor OTP bump: erly's opcode table is unchanged; no
coordination beyond keeping the pins in sync.


## Quick-reference command sequence

```bash
# 1. Update mise.toml, then:
mise install
mise current

# 2. Fixtures
cargo xtask gen-fixtures
cargo xtask verify-fixtures
cargo xtask check-fixture-provenance

# 3. OTP module copies (for each module in fixtures/otp/)
cargo xtask verify-otp-fixtures   # shows DRIFT for all modules
# re-copy each .beam from the new OTP install (see Step 3 above)
cargo xtask verify-otp-fixtures   # must be clean

# 4. Oracles
cargo xtask gen-all-oracles       # review every FAIL
cargo xtask gen-asn1-oracle       # full regen; git diff and review

# 5. Compat matrix + per-surface key parity re-checks (any bump;
#    see "What changes" section 7)
cargo xtask bif-gap-sweep
cargo xtask check-compat-matrix

# 6. Opcode table (major bumps only; in erly, not DREAM)

# 7. Full gate
just preflight

# 8. Acceptance (if infrastructure available)
just acceptance

# 9. Single commit with audit trail in the message body
```

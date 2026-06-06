# Migration docs smoke-test findings

Evaluator pass over the eight user-facing docs listed in `docs/README.md`
(evaluators / operators section). Findings grouped by priority. Small
inline fixes landed in the same commit; larger items are recorded here
for follow-on work.

Reviewed: `docs/README.md`, `docs/install.md`, `docs/known-limitations.md`,
`docs/dream-toml-schema.md`, `docs/vm-tuning-guide.md`,
`docs/mix-release-guide.md`, `docs/operator-observability.md`,
`docs/profilers-guide.md`.

---

## Priority 1 -- Correctness / will mislead an evaluator

### P1-A: Cookie `~/.erlang.cookie` contradiction

`docs/install.md` (Common gotchas, cookie section) says:

> The `~/.erlang.cookie` file that OTP reads by default is **NOT**
> consulted by DREAM.

`docs/dream-toml-schema.md` (`cookie` key, default field) says:

> Default: absent (falls back to `~/.erlang.cookie` at dist start)

`docs/vm-tuning-guide.md` (section 12) says:

> An absent cookie falls back to `~/.erlang.cookie` (auto-minted if
> missing)

Two docs say the file IS used; one says it is NOT. An operator who follows
install.md will set the cookie explicitly and never hit the issue. An
operator who reads the schema first will expect the file to work.
Whichever statement is correct, the other two must be updated to match.

**Action:** Determine the actual implementation behaviour in
`crates/dreamvm-config/src/resolve()` and `dist.rs` (cookie resolution
path). Update all three docs to say the same thing. If the file IS
consulted, install.md's "NOT consulted" claim is wrong. If it is NOT
consulted, the schema and tuning guide defaults are wrong.

---

### P1-B: Profiler status contradicts between `known-limitations.md` and `profilers-guide.md`

`docs/known-limitations.md` (Observability section):

> **MISSING: `:fprof`, `:eprof`, `:tprof`, `:cprof`.**
> Profiling tools are not yet wired (ERLY-OWNED path).

`docs/profilers-guide.md` quick-reference table:

| Profiler | Status |
|----------|--------|
| `cprof`  | Works  |
| `tprof`  | Partial |
| `fprof`  | Blocked |
| `eprof`  | Blocked |

`known-limitations.md` lumps all four as MISSING; `profilers-guide.md`
gives a more accurate per-tool breakdown. An evaluator reading only the
limitations page will skip `cprof` and `tprof` entirely.

**Action:** Update `known-limitations.md` Observability section to match
the profilers-guide granularity: change the single MISSING bullet into
two bullets (fprof + eprof = MISSING; cprof = implemented; tprof =
PARTIAL). Remove `:tprof` and `:cprof` from the MISSING bullet; add a
PARTIAL bullet for tprof.

---

### P1-C: `[health]` table and `[security]` table referenced but not in schema

`docs/vm-tuning-guide.md` (section 12, Kubernetes patterns):

```toml
[security]
cookie_mode = "fail_if_missing"
```

and (section 14, production patterns):

```toml
[health]
enabled = true
bind = "0.0.0.0:9090"
```

`docs/mix-release-guide.md` (rolling-restart procedure):

> `dreamvm-cli daemon --healthz-addr 0.0.0.0:8088` (or the `[health]`
> section in `dream.toml`)

Neither `[health]` nor `[security]` appear in `docs/dream-toml-schema.md`.
`--healthz-addr` does not appear in `docs/dreamvm-cli-help.md`.

An operator following the schema doc cannot configure health probes or
strict cookie mode because the keys are not documented.

**Action:** Either (a) add `[health]` and `[security]` tables to
`dream-toml-schema.md` and `--healthz-addr` to `dreamvm-cli-help.md`, or
(b) remove the examples from vm-tuning-guide.md and mix-release-guide.md
until the features ship, replacing them with a "not yet implemented" note.

---

### P1-D: Stale `RESOLVED` entry in `known-limitations.md`

```
**MISSING: `erlang:disconnect_node/1` honest return (RESOLVED in current main).**
```

A resolved limitation is not a limitation. Its presence in the MISSING
list under Distribution confuses evaluators who may think they need a
workaround. The entry should be removed outright; the commit that fixed it
is the durable record.

**Action (inline fix landed):** Entry removed in this commit.

---

## Priority 2 -- Gaps that block a smooth first-run

### P2-A: Dead cross-reference in `docs/dreamvm-cli-help.md`

Line 11:

```
- `docs/process/v0.5-readiness-walk.md` -- Persona-2 context for this doc
```

The file `docs/process/v0.5-readiness-walk.md` does not exist. The
internal cross-reference is stale from a pre-v0.6 doc pass.

**Action (inline fix landed):** Dead line removed in this commit.

---

### P2-B: `ADR 0011` referenced but file absent

`docs/dream-toml-schema.md` (`[boot]` table note):

> the `controller` knob from ADR 0011's initial draft is removed (ADR 0012)

ADR 0011 does not exist in `docs/decisions/`. CLAUDE.md confirms it was
superseded by ADR 0012 and deleted. The forward reference in the schema
is not loadable.

**Action:** Replace "ADR 0011's initial draft" with a self-contained
one-sentence explanation so no external link is needed. For example:
"the `controller` knob (a Rust-level application controller from the
pre-ADR-0012 design) is removed; the OTP application controller is the
only boot path."

---

### P2-C: `[security] cookie_mode` in `vm-tuning-guide.md` references nonexistent schema key

Section 12 advises:

> Set `[security] cookie_mode = "fail_if_missing"` to make a missing
> cookie a hard boot error rather than a silent auto-mint.

This key does not exist in `docs/dream-toml-schema.md`. If the feature
is not implemented, the advice is unusable. If it is implemented, it is
missing from the schema.

**Action:** Same as P1-C. Add the key to the schema, or remove the
recommendation until the feature ships.

---

## Priority 3 -- Typos, stale version tags, minor inaccuracies

### P3-A: Wrong flag prefix in `vm-tuning-guide.md` embedded-mode example

Section 14, "Embedded mode for releases":

```
# vm.args (generated by mix release)
-mode embedded
-Bi          ← should be +Bi
-shutdown_time 30000
```

`-Bi` is not a valid OTP flag. The flag is `+Bi` (uses the `+` prefix
like all OTP break-mode flags). Section 5 of the same document documents
it correctly as `+Bi`.

**Action (inline fix landed):** Changed `-Bi` to `+Bi` in this commit.

---

### P3-B: Stale version tag in `docs/operator-observability.md`

The "What does NOT exist yet" section header reads:

> The following observability surfaces are **not** implemented at v0.5.

The document is a v0.6-era guide; the version tag should say "v0.6" or
be removed entirely (the "What does NOT exist yet" header is
self-explanatory without a version tag).

**Action (inline fix landed):** Changed "at v0.5" to "in v0.6" in this
commit.

---

### P3-C: TOC anchor typo in `docs/vm-tuning-guide.md`

Table of contents entry 11:

```
11. [sys.config stack](#11-sysconfg-stack)
```

The anchor `#11-sysconfg-stack` is missing the `i` in `sysconfig`; it
should be `#11-sysconfig-stack`. The heading text is correct
("sys.config stack"); only the TOC link is misspelled.

**Action (inline fix landed):** Corrected anchor in this commit.

---

### P3-D: `dreamvm daemon` typo in `docs/install.md`

Line 101:

> OTP flags that `dreamvm daemon` accepts via the forward-compat `--` passthrough.

The binary name is `dreamvm-cli`; `dreamvm daemon` (without the `-cli`
suffix) is the wrong invocation. Every other occurrence in the same file
uses `dreamvm-cli daemon` correctly.

**Action (inline fix landed):** Corrected to `dreamvm-cli daemon` in
this commit.

---

### P3-E: Stale "v0.5" Windows note in `docs/mix-release-guide.md`

"What does NOT work yet" section:

> **Windows releases** -- DREAM is Linux/macOS only at v0.5.

This is a v0.6 document. The platform constraint has not changed, but
the version reference is stale.

**Action (inline fix landed):** Changed "at v0.5" to "at v0.6" in this
commit.

---

### P3-F: `recon` crashdump example uses nonexistent API

`docs/operator-observability.md`, "Reading with `:recon`":

```erlang
:recon.get_state(:crashdump_reader)   # after pointing recon at the file
```

`recon` has no `crashdump_reader` process and no API for reading
crashdump files. This call will crash with `badarg`. The standard OTP
crash dump tooling is `crashdump_viewer` (already shown above), not
`recon`.

**Action:** Remove or replace the `:recon` crashdump example. The
comparison table already lists `:recon` alongside `crashdump_viewer`
for the text format; that entry is fine. The code block showing the
nonexistent API call should be dropped. If recon has relevant crashdump
tooling in a specific version, add a link to the actual API.

---

### P3-G: `erl -s crashdump_viewer` vs `-run`

`docs/operator-observability.md`:

```
erl -noshell -s crashdump_viewer start erl_crash.dump
```

The `-s` flag passes arguments as atoms. A filesystem path like
`/var/log/dream/n1.dump` works for simple paths but the OTP convention
for invoking functions with string arguments is `-run`:

```
erl -noshell -run crashdump_viewer start erl_crash.dump
```

Both work for bare filenames; `-run` is the more robust form for paths
and is what the OTP documentation uses for `crashdump_viewer`.

**Action (inline fix landed):** Changed `-s` to `-run` in this commit.

---

### P3-H: `install.md` cookie precedence implies ordering between equal-precedence vars

Install.md cookie gotcha:

```
--cookie flag  >  DREAM_COOKIE env  >  ERL_COOKIE env  >  dream.toml cookie
```

`dreamvm-cli-help.md` explicitly says `DREAM_COOKIE` and `ERL_COOKIE`
are at the "same rung." The install.md chain implies `DREAM_COOKIE`
beats `ERL_COOKIE`, which may not be accurate (they resolve identically
in the config code).

**Action:** Change the install.md precedence line to show the two env
vars at the same level:

```
--cookie flag  >  DREAM_COOKIE / ERL_COOKIE env  >  dream.toml cookie
```

---

## Summary of inline fixes in this commit

| File | Fix |
|------|-----|
| `docs/vm-tuning-guide.md` | `-Bi` -> `+Bi` in embedded-mode example (P3-A) |
| `docs/vm-tuning-guide.md` | TOC anchor `#11-sysconfg-stack` -> `#11-sysconfig-stack` (P3-C) |
| `docs/operator-observability.md` | "at v0.5" -> "in v0.6" (P3-B) |
| `docs/operator-observability.md` | `-s` -> `-run` for `crashdump_viewer` invocation (P3-G) |
| `docs/install.md` | `dreamvm daemon` -> `dreamvm-cli daemon` (P3-D) |
| `docs/mix-release-guide.md` | "at v0.5" -> "at v0.6" (P3-E) |
| `docs/dreamvm-cli-help.md` | Dead `v0.5-readiness-walk.md` cross-reference removed (P2-A) |
| `docs/known-limitations.md` | Removed the RESOLVED `disconnect_node` entry (P1-D) |

## Items deferred (need implementation context or larger edits)

| ID | Item | Blocker |
|----|------|---------|
| ~~P1-A~~ | ~~Cookie `~/.erlang.cookie` contradiction~~ | **CLOSED**: install.md "NOT consulted" claim was wrong; updated to match implementation (IS read via `erly_cookie::read_default`). |
| ~~P1-B~~ | ~~Profiler status in known-limitations.md~~ | **CLOSED**: single MISSING bullet split into IMPLEMENTED (cprof), PARTIAL (tprof), and MISSING (fprof + eprof) bullets. |
| ~~P1-C~~ | ~~`[health]` / `[security]` / `--healthz-addr` schema gaps~~ | **CLOSED**: `[health]` and `[security]` tables added to dream-toml-schema.md; `--healthz-addr`, `DREAM_HEALTH_BIND`, and `DREAM_COOKIE_MODE` added to dreamvm-cli-help.md. |
| P2-B | ADR 0011 dead reference in dream-toml-schema.md | Content rewrite |
| P2-C | `[security] cookie_mode` unimplemented key | Same as P1-C |
| P3-F | Nonexistent `:recon.get_state(:crashdump_reader)` API | Content removal |
| P3-H | Cookie env-var precedence ordering misleads | Minor content fix |

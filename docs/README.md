# DREAM documentation index

All workspace docs are self-contained. This file is the entry-point
index for the `docs/` tree.

---

## For evaluators and BEAM users migrating to DREAM

| Doc | What it covers |
| --- | -------------- |
| `docs/why-dream.md` | The decision-maker's doc: the two-runtime problem, the measured decision rules (language boundary sub-1-OOM; process fabric 2.5-3.3 OOM intrinsic; the ~tens-of-microseconds crossover), workload-shaped guidance, and the honest when-NOT cases. Start here if you are deciding, not installing. |
| `docs/install.md` | How to install DREAM: `cargo install dreamvm-cli`, `mise install dream@0.6` (pending plugin), and the compat-binary tree install. Verification steps, common gotchas (cookie, OTP code path, headless-only mode). |
| `docs/known-limitations.md` | Single-page summary of what is not yet supported. Read this before evaluating DREAM for a production use case. Organized by category: language features, OTP modules, distribution, observability, packaging, scheduler. |
| `docs/beam-compat-matrix.md` | Granular per-module / per-function coverage table for the OTP stdlib and the Phoenix / Elixir stack. Status key: faithful / partial / stubbed / auto-loaded / unimplemented. |
| `docs/alt-beam-comparison.md` | Factual comparison against other alternative BEAM runtimes (C BEAM, Lumen, Erjang). |

---

## For operators running DREAM

| Doc | What it covers |
| --- | -------------- |
| `docs/deploy-guide.md` | systemd unit file, Kubernetes manifest, signal semantics, exit codes, pidfile / log-destination conventions. |
| `docs/dream-toml-schema.md` | Full `dream.toml` config-file schema: all keys, types, defaults, precedence over CLI flags and env vars. |
| `docs/dreamvm-cli-help.md` | Full CLI flag inventory: `run`, `inspect`, `daemon`, `cluster`, `crashdump` subcommands with all flags, exit codes, and examples. |
| `docs/diagnostic-runbook.md` | Symptom-to-fix runbook: won't start, won't join cluster, messages lost, process stuck, memory growing. Covers `DREAMVM_TRACE_*` env vars. |
| `docs/operator-observability.md` | Observability surface: logging pipeline, structured trace vars, crashdump workflow, cluster health probes. |
| `docs/mix-release-guide.md` | Running a `mix release` bundle on DREAM: what works, what needs workarounds, rolling-restart procedure (hot upgrade is not yet implemented). |
| `docs/perf-posture.md` | Performance posture: what DREAM measures, known gaps vs C BEAM, the v0.6 perf bar. |
| `docs/profilers-guide.md` | Per-profiler migration guide: status (Works / Partial / Blocked), substrate dependencies, and workarounds. Covers `mix profile.cprof`, `tprof`, `fprof`, `eprof`, `:fprof.apply/3`, `:eprof.start_profiling/1`, `recon_trace:calls/2`. |

---

## For contributors and agents

| Doc | What it covers |
| --- | -------------- |
| `CLAUDE.md` (root) | Agent entry point: posture, disciplines, pitfalls, build + test, per-worktree build isolation. Start here. |
| `docs/process/bootstrap.md` | Current implementation state, environment setup, pointers into the doc tree. |
| `docs/process/plan.md` | The rolling *Now* / *Up next* plan. Where active work is. |
| `docs/process/backlog.md` | The durable v0.6 queue: v0.6-IN, v0.6-CONTINGENT, ERLY-OWNED, v0.6-OUT. Groomed at chunk boundaries. |
| `docs/process/loop.md` | The working loop: question-driven reflection, routing to durable destinations. |
| `docs/design/00-overview.md` | What DREAM is and why. |
| `docs/design/01-architecture.md` | Crate map, layer tiers, layered architecture enforcement. |
| `docs/design/02-roadmap.md` | Milestone arc (v0.1-v0.5 shipped; v0.6 current; 1.0 per ADR 0007). |
| `docs/decisions/` | Architecture Decision Records (ADR 0001-0012). `decisions/README.md` is the index. Key ADR for external evaluators: **ADR 0007** -- versioning and 1.0 stability (what the soak gate means, when backcompat begins). |
| `docs/stewardship/` | Direction, trust model, goals, explicit non-goals. `stewardship/README.md` is the index. |
| `docs/crates/` | Per-crate scope docs (`Status`, `Deferred`, `Out of scope`). Required per ADR 0005 before any crate ships dependents. |

---

## Versioning and stability (ADR 0007 summary)

DREAM is pre-1.0. No backcompat shims; no deprecation cycles; dead
variants get deleted. The 1.0 commitment lands when:

1. v0.6 ships (full OTP parity, comparable-or-better perf vs C BEAM,
   empty BEAM-shaped backlog).
2. At least one external consumer is using DREAM in production (or a
   representative production-shape workload).
3. The API has been through at least one soak period of ~3 months
   with no major restructurings.

Post-1.0, semver is strict: breaking changes are 2.0.

BEAM compatibility is non-negotiable pre-1.0 and post-1.0. It is not
a stability-gate decision; it is a project-identity decision.

Full text: `docs/decisions/0007-versioning-and-stability.md`.

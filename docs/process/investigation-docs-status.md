# Investigation docs -- grooming status index

Produced: 2026-06-13. Evidence basis: git log, code grep, and named
successor design docs. Each entry carries the verdict, the evidence for
RESOLVED/SUPERSEDED calls, and a pointer to the live authority.

Do NOT use RESOLVED/SUPERSEDED docs as work queues. Use the backlog
(`docs/process/backlog.md`) or the relevant design doc as the live
authority for open work.

---

## Per-doc verdicts

| Doc | Verdict | Evidence / live authority |
|-----|---------|---------------------------|
| `ct-run-empirical-investigation.md` | SUPERSEDED | Successor: `docs/design/ct-run-compat.md` (CB-10). Blockers B1-B7 confirmed closed in code. |
| `dets-readiness-investigation.md` | RESOLVED | All B1-B10 closed. Probe `dets_open_insert_lookup_close` on regular gate. Disc-backed dets gated on Chain-A remainder (backlog). |
| `dialyzer-empirical-investigation.md` | SUPERSEDED | Successor: `docs/design/dialyzer-typer-compat.md` (CB-9). Blockers 1 (`os:type/0`) and 3 (`unique_integer/1`) confirmed closed in code. Doc retains value as the BIF dependency map. |
| `escript-verify-investigation.md` | RESOLVED | CB-2 closed escript end-to-end. `dream escript` runs all three script kinds (source/beam/archive incl. `-escript main`) matching OTP-29 stdout + exit code (`tests/dream_escript_run.rs`). One residual documented: run-past-halt (drain design, exit code is faithful via first-writer-wins). |
| `file-server-2-host-investigation.md` | RESOLVED | NodeSubstrate seam built (ADR 0015 C1-C6). Chain-A P0 proven. Remaining work (file_io_server `{open}` decode path) in backlog Chain-A remainder. |
| `file-server-2-investigation.md` | RESOLVED | B1-B5 all closed. Chain-A fully landed (prim_file/prim_buffer on_load, file_server_2 supervised host, file_io_server Pid IoDevice). `file_io_server_probe` on regular gate. |
| `gc-pause-investigation.md` | RESOLVED | Fix 1 (HashSet root-set) applied by "perf(gc): replace O(N*R) is_live scan with HashSet root-set". Fix 2/3 remain deferred pending realistic workload evidence per ADR 0009. |
| `gen-event-verify-investigation.md` | RESOLVED | All 9 gen_event scenarios pass. Probe on regular gate. No open blockers. |
| `inets-probe-investigation.md` | RESOLVED | Full inets round-trip (start + httpd + httpc 403) green. `inets_boot_httpd_httpc_roundtrip` on regular gate. Deferred: pubkey_os_cacerts (HTTPS only). |
| `inspect-reference-investigation.md` | RESOLVED | Production trigger closed by prim_tty intercept. ref_to_list format divergence fixed by "bif: fix ref_to_list / pid_to_list / port_to_list to emit numeric channel_no". Non-ASCII codepoint residual is a low-priority backlog item. |
| `mnesia-smoke-investigation.md` | RESOLVED | Ram schema path: B1/B1r/B1r2 all fixed; probe green. Chain-A has since landed so disc paths may now be runnable -- but no disc-schema probe has been executed post-Chain-A. |
| `observer-cli-investigation.md` | RESOLVED | B1-B4 all closed. Five-test acceptance suite in `dreamvm-sched/tests/observer_cli_bif_surface.rs` on regular gate. Scheduler wall_time gap remains (non-crash, backlogged). |
| `phoenix-feature-investigation.md` | PARTIAL | Telemetry per-span, session cookie, Tracker race: closed. Open: Phoenix Channels raw WS probe, Ecto/DBConnection, `code_change/3` callback. Priority ranking remains valid for the open items. |
| `ranch-verify-investigation.md` | RESOLVED | B1/B2/B3 closed. Ranch 2.2.0 echo round-trip re-run post Chain-A: PASS end-to-end on DREAM (real ranch lib + committed `ranch_acceptor_model_echo` fixture on the regular gate). No additional BIF gaps. Cowboy follow-on (`decode_packet/3`) remains valid forward-looking context. |
| `rebar3-cliff-4-investigation.md` | RESOLVED | All cliff-#4 items green. `rebar3_cliff4_post_compile` probe on regular gate. |
| `rebar3-empirical-investigation.md` | PARTIAL | `dream escript rebar3 version` runs to completion (`rebar 3.25.1 on Erlang/OTP 29`); `run_aux/2` cliff closed via `erl_prim_loader:read_file/1` primary-archive serving. Open: a PERF cliff (app-load `erl_scan` loop, ~90s), `use_stdio`, `inets/httpc`, `rebar3 shell` interactive REPL, `zip` compressed. Use as the current rebar3 cliff map. |
| `tracker-noproc-investigation.md` | RESOLVED | Fix A (front-of-queue spawn ordering) applied by "sched: close tracker-noproc race via front-of-queue spawn ordering". `g1b_liveview_mounts_over_https` passes in 3-daemon cluster. |
| `user-drv-remsh-investigation.md` | RESOLVED | All 4 phases landed (Phase A: dreamvm_user_io; Phase B: sync io_request; Phase C: io:get_line/get_chars; Phase D: -remsh passthrough). `erl -remsh dream@host` target-node role fully functional. |

---

## Summary counts

- RESOLVED: 12 (ct-run B1-B7 counted as superseded below; these are the
  fully-closed-in-code docs where a probe passes on the gate; now incl.
  escript-verify via CB-2)
- SUPERSEDED: 2 (ct-run-empirical, dialyzer-empirical -- live design doc
  owns the forward work)
- PARTIAL: 2 (phoenix-feature, rebar3-empirical -- open items documented in
  each)
- RESOLVED (no probe, residuals tracked): 2 (gc-pause Fix 2/3 deferred;
  mnesia disc schema not yet probed post Chain-A)

Total: 18 docs.

---

## Docs that are genuinely still current (open work items)

The two PARTIAL docs carry live open work:

1. `phoenix-feature-investigation.md` -- Phoenix Channels raw WS probe,
   Ecto/DBConnection, `code_change/3` callback.
2. `rebar3-empirical-investigation.md` -- `use_stdio`, inets/httpc,
   interactive shell, zip compressed mode remain as open cliffs.
   `dream escript rebar3 version` now runs to completion (`rebar 3.25.1 on
   Erlang/OTP 29`): `erlang:phash/2` cleared `init_config/0`, and
   `erl_prim_loader:read_file/1` serving the primary archive cleared the
   `{badmatch,undefined}` in `rebar3:run_aux/2` (`application:load(rebar)`
   now populates the `rebar` env). The next cliff is a PERFORMANCE one --
   app loading drives an `erl_scan`/`erl_anno` tight loop (~90s for
   `version`).

The cowboy follow-on (`erlang:decode_packet/3`) noted in the now-RESOLVED
`ranch-verify-investigation.md` remains valid forward-looking context for a
future cowboy probe; it is not blocked on ranch.

//! `gen-trace-oracle` subcommand: the systematized ADR-0008 trace differential
//! (observability O7).
//!
//! # What this does
//!
//! Runs a curated set of trace scenarios under the `mise.toml`-pinned OTP
//! (29.0.5) via an embedded escript, captures the EXACT sequence of trace
//! messages a tracer process receives, normalizes it into the canonical form
//! (pids/refs -> `$pid`/`$ref`; the `{trace_ts,...}` timestamp element ->
//! `$ts_now` / `$ts_mono` / `$ts_strict` shape placeholders), and compares the
//! captured sequence against the committed oracle
//! (`crates/dreamvm-sched/tests/oracles/trace_oracle.toml`).
//!
//! By default this VERIFIES the committed oracle against the live OTP (the same
//! spot-check-vs-OTP policy the other `gen-*-oracle` commands follow). Pass
//! `--write` to REGENERATE the events block of the committed TOML from the live
//! OTP capture (an audited regeneration: review the diff, bump the provenance
//! `generated_at`). See ADR 0008.
//!
//! The differential half -- replaying the same scenarios through DREAM and
//! asserting against this same committed oracle -- lives in
//! `crates/dreamvm-sched/tests/trace_oracle.rs` (run under `cargo test
//! -p dreamvm-sched`). The two halves share the committed TOML: OTP populates
//! it here, DREAM is checked against it there. That is the ADR-0008 trace
//! differential.
//!
//! # Scenarios (each a committed `.beam` fixture, deterministic single-order)
//!
//! | scenario                    | fixture            | flags / pattern                              |
//! | --------------------------- | ------------------ | -------------------------------------------- |
//! | call_guard_gate             | trace_matchspec    | `[call]` + guard `N>0`                       |
//! | call_return_trace           | trace_matchspec    | `[call]` + `{return_trace}`                  |
//! | call_message                | trace_matchspec    | `[call]` + `{message,matched}`               |
//! | procs                       | trace_o2_events    | `[procs]`                                    |
//! | procs_timestamp             | trace_o2_events    | `[procs, timestamp]`                         |
//! | procs_monotonic_ts          | trace_o2_events    | `[procs, monotonic_timestamp]`               |
//! | procs_strict_monotonic_ts   | trace_o2_events    | `[procs, strict_monotonic_timestamp]`        |
//! | dbg_smoke                   | dbg_trace_smoke    | self-driving :dbg flow (return_trace+message) |
//! | self_gc_delivery            | trace_self_gc      | built-in process tracer self suppression     |
//!
//! The scenario list is intentionally EXTENSIBLE: the capture escript is
//! generated from a data-driven `scenarios()` clause set, and adding a new
//! scenario (e.g. the O6 `seq_trace` cross-node token, when its fixture lands)
//! is a new clause + a new `[[scenarios]]` block -- no structural change. This
//! avoids a hard conflict with the concurrent O6 lane.
//!
//! # ADR 0008
//!
//! See `docs/decisions/0008-differential-testing.md`. Trace message SHAPES are
//! BEAM-compat surface (a `.beam` tracer pattern-matches on them); this oracle
//! pins them against the pinned OTP per the design's section-7 strategy
//! (`docs/design/observability/beam-observability-surface.md`).

use super::{
    mise_available, mise_in_workspace, read_pinned_otp_version, verify_resolved_otp_version,
    workspace_root,
};
use std::collections::BTreeMap;
use std::path::Path;

/// Path to the committed trace oracle, relative to the workspace root.
const ORACLE_REL: &str = "crates/dreamvm-sched/tests/oracles/trace_oracle.toml";

/// The fixtures directory holding the committed `.beam` files the escript loads.
const FIXTURES_REL: &str = "crates/dreamvm-test-fixtures/fixtures";

/// Capture the trace-scenario sequences from the pinned OTP and compare them
/// against the committed trace oracle TOML.
///
/// Verifies by default. Pass `--write` in `args` to regenerate the oracle's
/// events block from the live capture; that is an audited regeneration, so
/// review the diff and bump the provenance stamp.
pub fn gen_trace_oracle(args: &[String]) -> Result<(), String> {
    let write = args.iter().any(|a| a == "--write");

    let workspace_root = workspace_root()?;
    if !mise_available(&workspace_root) {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let otp_version = verify_resolved_otp_version(&workspace_root)?;
    let fixtures_dir = workspace_root.join(FIXTURES_REL);
    if !fixtures_dir.is_dir() {
        return Err(format!(
            "fixtures dir not found: {} (run `cargo xtask gen-fixtures` first)",
            fixtures_dir.display()
        ));
    }

    // Capture the live OTP sequences.
    let captured = capture_from_otp(&workspace_root, &fixtures_dir)?;
    if captured.is_empty() {
        return Err("OTP capture produced no scenarios; check the escript".to_string());
    }

    let oracle_path = workspace_root.join(ORACLE_REL);

    if write {
        write_oracle(&oracle_path, &otp_version, &captured)?;
        eprintln!(
            "gen-trace-oracle: REGENERATED {} from OTP {otp_version} ({} scenarios)",
            ORACLE_REL,
            captured.len()
        );
        eprintln!(
            "gen-trace-oracle: review the diff and bump [provenance].generated_at \
             before committing (ADR 0008: regeneration is audited)."
        );
        return Ok(());
    }

    // Verify mode: load the committed oracle and diff against the live capture.
    let committed = load_committed(&oracle_path)?;
    let mut failures: Vec<String> = Vec::new();

    // Every committed scenario must match the live OTP capture exactly.
    for (name, want) in &committed {
        match captured.get(name) {
            None => failures.push(format!(
                "{name}: committed but the OTP capture produced no such scenario \
                 (escript scenario list drifted from the oracle?)"
            )),
            Some(got) if got != want => failures.push(format!(
                "{name}: committed oracle diverges from live OTP {otp_version}\n  \
                 committed: {want:?}\n  otp:       {got:?}"
            )),
            Some(_) => eprintln!("gen-trace-oracle: PASS -- {name}"),
        }
    }
    // Every captured scenario must be represented in the committed oracle (so a
    // new escript scenario cannot land without its committed proof).
    for name in captured.keys() {
        if !committed.contains_key(name) {
            failures.push(format!(
                "{name}: OTP capture produced a scenario absent from the committed \
                 oracle; add a [[scenarios]] block (or run --write) and commit it"
            ));
        }
    }

    if !failures.is_empty() {
        return Err(format!(
            "{}/{} trace-oracle scenarios diverge from OTP {otp_version}:\n{}",
            failures.len(),
            committed.len().max(captured.len()),
            failures
                .iter()
                .map(|s| format!("  {s}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }

    eprintln!(
        "gen-trace-oracle: all {} scenarios match OTP {otp_version}",
        committed.len()
    );
    eprintln!("gen-trace-oracle: oracle file: {ORACLE_REL}");
    eprintln!(
        "gen-trace-oracle: the DREAM half of the differential is \
         `cargo test -p dreamvm-sched --test trace_oracle`."
    );
    Ok(())
}

/// `check-trace-oracle` subcommand: provenance + fixture-existence check for
/// the committed trace oracle. The OTP-free complement to `gen-trace-oracle`
/// (which needs the live toolchain): it asserts the committed oracle's
/// `[provenance].otp_version` matches the `mise.toml` pin, every
/// `[[scenarios]]` block names a fixture, and every named fixture `.beam`
/// exists on disk. Wired into `just gate` (no OTP toolchain required), mirroring
/// `check-fixture-provenance`.
pub fn check_trace_oracle() -> Result<(), String> {
    let workspace_root = workspace_root()?;
    let pinned = read_pinned_otp_version(&workspace_root)?;
    let oracle_path = workspace_root.join(ORACLE_REL);
    let fixtures_dir = workspace_root.join(FIXTURES_REL);

    let text = std::fs::read_to_string(&oracle_path)
        .map_err(|e| format!("reading {}: {e}", oracle_path.display()))?;
    let value: toml::Value =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", oracle_path.display()))?;

    let mut errors: Vec<String> = Vec::new();

    // Provenance OTP version must match the pin (no silent OTP drift -- the
    // oracle was captured against the pinned toolchain; a pin bump without a
    // re-capture is the drift this guards).
    let prov_otp = value
        .get("provenance")
        .and_then(|p| p.get("otp_version"))
        .and_then(|v| v.as_str());
    match prov_otp {
        Some(v) if v == pinned => {}
        Some(v) => errors.push(format!(
            "[provenance].otp_version = {v:?} but mise.toml pins {pinned:?}; \
             re-capture with `cargo xtask gen-trace-oracle --write` after an OTP bump"
        )),
        None => errors.push("[provenance].otp_version missing".to_string()),
    }

    // Every scenario must name an existing fixture `.beam`.
    let scenarios = value
        .get("scenarios")
        .and_then(|s| s.as_array())
        .ok_or_else(|| format!("{}: missing [[scenarios]] array", oracle_path.display()))?;
    if scenarios.is_empty() {
        errors.push("no [[scenarios]] blocks in the oracle".to_string());
    }
    for s in scenarios {
        let name = s
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("<unnamed>");
        let Some(fixture) = s.get("fixture").and_then(|f| f.as_str()) else {
            errors.push(format!("scenario `{name}`: missing `fixture` key"));
            continue;
        };
        let beam = fixtures_dir.join(format!("{fixture}.beam"));
        if !beam.is_file() {
            errors.push(format!(
                "scenario `{name}`: fixture `{fixture}` has no .beam at {}",
                beam.display()
            ));
        }
        if s.get("events")
            .and_then(|e| e.as_array())
            .is_none_or(|e| e.is_empty())
        {
            errors.push(format!("scenario `{name}`: empty or missing `events`"));
        }
    }

    if !errors.is_empty() {
        return Err(format!(
            "{} trace-oracle provenance issue(s):\n{}",
            errors.len(),
            errors
                .iter()
                .map(|s| format!("  {s}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }

    eprintln!(
        "check-trace-oracle: ok ({} scenarios, OTP {pinned}, all fixtures present)",
        scenarios.len()
    );
    Ok(())
}

/// Run the embedded capture escript under the pinned OTP and parse its output
/// into a `scenario name -> ordered canonical event lines` map.
fn capture_from_otp(
    workspace_root: &Path,
    fixtures_dir: &Path,
) -> Result<BTreeMap<String, Vec<String>>, String> {
    // Write the escript to a temp file (escript needs a path; an `-eval`
    // one-liner cannot host the multi-clause workload set).
    let script = escript_source(fixtures_dir);
    let tmp =
        std::env::temp_dir().join(format!("dream-trace-oracle-{}.escript", std::process::id()));
    std::fs::write(&tmp, script).map_err(|e| format!("writing capture escript: {e}"))?;

    let out = mise_in_workspace(workspace_root)
        .args(["exec", "--", "escript"])
        .arg(&tmp)
        .output()
        .map_err(|e| format!("spawning escript: {e}"));

    // Best-effort cleanup regardless of outcome.
    let _ = std::fs::remove_file(&tmp);
    let out = out?;

    if !out.status.success() {
        return Err(format!(
            "capture escript exited {}:\nstdout: {}\nstderr: {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).trim(),
            String::from_utf8_lossy(&out.stderr).trim(),
        ));
    }

    parse_capture(&String::from_utf8_lossy(&out.stdout))
}

/// Parse the `@scenario <name>` / events / `@end` blocks the escript prints.
fn parse_capture(text: &str) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current: Option<(String, Vec<String>)> = None;
    for line in text.lines() {
        let line = line.trim_end();
        if let Some(name) = line.strip_prefix("@scenario ") {
            if current.is_some() {
                return Err("malformed capture: nested @scenario".to_string());
            }
            current = Some((name.trim().to_string(), Vec::new()));
        } else if line == "@end" {
            let (name, events) = current
                .take()
                .ok_or("malformed capture: @end without @scenario")?;
            map.insert(name, events);
        } else if let Some((_, events)) = current.as_mut()
            && !line.is_empty()
        {
            events.push(line.to_string());
        }
        // Lines outside a scenario block (e.g. stray VM noise) are ignored.
    }
    if current.is_some() {
        return Err("malformed capture: @scenario without @end".to_string());
    }
    Ok(map)
}

/// Load the committed oracle's `name -> events` map (ignoring comments +
/// provenance).
fn load_committed(path: &Path) -> Result<BTreeMap<String, Vec<String>>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let value: toml::Value =
        toml::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    let scenarios = value
        .get("scenarios")
        .and_then(|s| s.as_array())
        .ok_or_else(|| format!("{}: missing [[scenarios]] array", path.display()))?;

    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for s in scenarios {
        let name = s
            .get("name")
            .and_then(|n| n.as_str())
            .ok_or("scenario missing `name`")?
            .to_string();
        let events = s
            .get("events")
            .and_then(|e| e.as_array())
            .ok_or_else(|| format!("scenario `{name}` missing `events`"))?
            .iter()
            .map(|e| {
                e.as_str()
                    .map(|s| s.to_string())
                    .ok_or_else(|| format!("scenario `{name}`: non-string event"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        map.insert(name, events);
    }
    Ok(map)
}

/// Regenerate the committed TOML's scenarios from a fresh capture, preserving
/// the explanatory header verbatim (only the `[provenance]` + `[[scenarios]]`
/// blocks are rewritten).
///
/// NOTE: this rewrite drops the curated per-scenario comment blocks (the
/// top-of-file header is kept). That matches the established oracle policy (the
/// committed oracle is curated; `--write` is a bulk-capture convenience after an
/// OTP bump). Re-add per-scenario commentary by hand and set `generated_at`
/// before committing -- the verify path (the default, no `--write`) only checks
/// the events, so curation is free to differ from the regenerator's output.
fn write_oracle(
    path: &Path,
    otp_version: &str,
    captured: &BTreeMap<String, Vec<String>>,
) -> Result<(), String> {
    // Preserve the existing header (everything before the first `[provenance]`).
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    let header = existing
        .split_once("[provenance]")
        .map(|(h, _)| h.to_string())
        .unwrap_or_default();

    let mut body = String::new();
    body.push_str(&header);
    body.push_str("[provenance]\n");
    body.push_str(&format!("otp_version = \"{otp_version}\"\n"));
    body.push_str("generated_at = \"REGENERATED -- set the ISO-8601 date by hand\"\n");
    body.push_str("xtask_command = \"cargo xtask gen-trace-oracle --write\"\n");

    for (name, events) in captured {
        body.push('\n');
        body.push_str("[[scenarios]]\n");
        body.push_str(&format!("name = \"{name}\"\n"));
        body.push_str(&format!("fixture = \"{}\"\n", trace_fixture_for(name)));
        body.push_str("events = [\n");
        for ev in events {
            body.push_str(&format!("    \"{ev}\",\n"));
        }
        body.push_str("]\n");
    }

    std::fs::write(path, body).map_err(|e| format!("writing {}: {e}", path.display()))?;
    Ok(())
}

/// The fixture each trace scenario rides on, kept in sync with the capture
/// escript. Both sequential-trace scenarios are exports of the same fixture.
fn trace_fixture_for(name: &str) -> &str {
    match name {
        n if n.starts_with("call_") => "trace_matchspec",
        n if n.starts_with("procs") => "trace_o2_events",
        "dbg_smoke" => "dbg_trace_smoke",
        "self_gc_delivery" => "trace_self_gc",
        "seq_trace_send_recv"
        | "seq_trace_term_label"
        | "seq_trace_serial_state"
        | "seq_trace_spawn" => "seq_trace_events",
        _ => "unknown",
    }
}

/// The capture escript source. Loads the committed `.beam` fixtures from
/// `fixtures_dir`, runs each scenario under a real OTP tracer, normalizes, and
/// emits `@scenario`/events/`@end` blocks in the canonical form.
///
/// The normalization + canonical renderer here MUST stay byte-identical to the
/// DREAM-side renderer in `crates/dreamvm-sched/tests/trace_oracle.rs`.
fn escript_source(fixtures_dir: &Path) -> String {
    let pa = fixtures_dir.display();
    format!(
        r#"#!/usr/bin/env escript
%%! -pz {pa}
%% O7 trace-oracle capture probe (generated by `cargo xtask gen-trace-oracle`).
main(_) ->
    lists:foreach(fun({{Name, Fun}}) ->
        io:format("@scenario ~s~n", [Name]),
        [io:format("~s~n", [render(E)]) || E <- Fun()],
        io:format("@end~n", [])
    end, scenarios()).

scenarios() ->
    [
     {{"call_guard_gate", fun() -> ms_scenario([{{['$1'],[{{'>','$1',0}}],[]}}]) end}},
     {{"call_return_trace", fun() -> ms_scenario([{{'_',[],[{{return_trace}}]}}]) end}},
     {{"call_message", fun() -> ms_scenario([{{'_',[],[{{message,matched}}]}}]) end}},
     {{"procs", fun() -> procs_scenario([]) end}},
     {{"procs_timestamp", fun() -> procs_scenario([timestamp]) end}},
     {{"procs_monotonic_ts", fun() -> procs_scenario([monotonic_timestamp]) end}},
     {{"procs_strict_monotonic_ts", fun() -> procs_scenario([strict_monotonic_timestamp]) end}},
     {{"dbg_smoke", fun() -> dbg_scenario() end}},
     {{"self_gc_delivery", fun() -> self_gc_delivery_scenario() end}},
     {{"seq_trace_send_recv", fun() -> seq_trace_scenario(run) end}},
     {{"seq_trace_term_label", fun() -> seq_trace_scenario(run_term_label) end}},
     {{"seq_trace_serial_state", fun() -> seq_trace_serial_state_scenario() end}},
     {{"seq_trace_spawn", fun() -> seq_trace_scenario(run_spawn_events) end}}
    ].

seq_trace_serial_state_scenario() ->
    code:ensure_loaded(seq_trace_events),
    seq_trace:reset_trace(),
    [seq_trace_events:run_serial_state()].

seq_trace_scenario(Fun) ->
    code:ensure_loaded(seq_trace_events),
    %% Reset the GENERATOR process's own token before spawning the tracee. A
    %% prior seq_trace scenario leaves this process with a non-zero
    %% seq_trace_clock, and `spawn` propagates the parent's token to the child
    %% via the spawn-request -- which would seed the tracee's serial with a
    %% polluted, run-order-dependent value. Resetting keeps each scenario's
    %% serials deterministic and run-order independent.
    seq_trace:reset_trace(),
    Collector = self(),
    Tracer = spawn(fun() -> collect([], Collector) end),
    seq_trace:set_system_tracer(Tracer),
    Done = make_ref(), Parent = self(),
    spawn(fun() -> seq_trace_events:Fun(), Parent ! {{done, Done}} end),
    receive {{done, Done}} -> ok after 2000 -> ok end,
    Events = drain(Tracer),
    seq_trace:set_system_tracer(false),
    Events.

ms_scenario(MatchSpec) ->
    code:ensure_loaded(trace_matchspec),
    Collector = self(),
    Tracer = spawn(fun() -> collect([], Collector) end),
    Done = make_ref(), Parent = self(),
    W = spawn(fun() -> receive go -> ok end, trace_matchspec:run_classify(), Parent ! {{done, Done}} end),
    erlang:trace_pattern({{trace_matchspec, classify, 1}}, MatchSpec, [local]),
    erlang:trace(W, true, [call, {{tracer, Tracer}}]),
    W ! go,
    receive {{done, Done}} -> ok after 2000 -> ok end,
    drain(Tracer).

procs_scenario(TsFlags) ->
    code:ensure_loaded(trace_o2_events),
    Collector = self(),
    Tracer = spawn(fun() -> collect([], Collector) end),
    Other = spawn(fun() -> receive stop -> ok end end),
    Done = make_ref(), Parent = self(),
    W = spawn(fun() -> receive go -> ok end, trace_o2_events:run(Other), Parent ! {{done, Done}} end),
    erlang:trace(W, true, [procs | TsFlags] ++ [{{tracer, Tracer}}]),
    W ! go,
    receive {{done, Done}} -> ok after 2000 -> ok end,
    only_procs(drain(Tracer)).

dbg_scenario() ->
    code:ensure_loaded(dbg_trace_smoke),
    [normalize(M) || M <- dbg_trace_smoke:run()].

self_gc_delivery_scenario() ->
    code:ensure_loaded(trace_self_gc),
    [trace_self_gc:run()].

only_procs(Events) ->
    [E || E <- Events,
          lists:member(element(3, E),
                       [register, unregister, link, unlink, exit])].

collect(Acc, Owner) -> receive {{dump, From}} -> From ! {{log, Acc}}; M -> collect([M|Acc], Owner) end.
drain(Tracer) ->
    timer:sleep(50), Tracer ! {{dump, self()}},
    receive {{log, L}} -> [normalize(M) || M <- lists:reverse(L)] after 2000 -> [] end.

normalize({{trace_ts, P, Tag, Data, TS}}) -> {{trace_ts, normalize(P), Tag, normalize(Data), ts_shape(TS)}};
normalize(T) when is_tuple(T) -> list_to_tuple([normalize(E) || E <- tuple_to_list(T)]);
normalize(L) when is_list(L) -> [normalize(E) || E <- L];
normalize(P) when is_pid(P) -> '$pid';
normalize(R) when is_reference(R) -> '$ref';
normalize(X) -> X.
ts_shape({{_,_,_}}) -> '$ts_now';
ts_shape({{_,_}}) -> '$ts_strict';
ts_shape(I) when is_integer(I) -> '$ts_mono'.

render(A) when is_atom(A) -> atom_to_list(A);
render(I) when is_integer(I) -> integer_to_list(I);
render(T) when is_tuple(T) -> ["{{", join([render(E) || E <- tuple_to_list(T)]), "}}"];
render([]) -> "[]";
render(L) when is_list(L) -> ["[", join([render(E) || E <- L]), "]"].
join([]) -> [];
join([H]) -> [H];
join([H|T]) -> [H, "," | join(T)].
"#
    )
}

#[cfg(test)]
mod tests {
    use super::trace_fixture_for;

    #[test]
    fn trace_scenarios_map_to_their_real_fixtures() {
        assert_eq!(trace_fixture_for("self_gc_delivery"), "trace_self_gc");
        assert_eq!(trace_fixture_for("seq_trace_send_recv"), "seq_trace_events");
        assert_eq!(
            trace_fixture_for("seq_trace_term_label"),
            "seq_trace_events"
        );
        assert_eq!(
            trace_fixture_for("seq_trace_serial_state"),
            "seq_trace_events"
        );
    }
}

//! Phoenix / Elixir runtime-feature acceptance test.
//!
//! Drives an ordinary (non-LiveView) Plug/Phoenix JSON API on a single
//! dist-less DREAM daemon and differentially confirms a cluster of common
//! Phoenix/Elixir runtime features against C BEAM (OTP 29.0.1). Every feature
//! below produces the identical JSON shape on C BEAM (captured in this test's
//! assertions):
//!
//!   * **Plug pipeline + Phoenix.Router** -- a plain `GET /api/feature` and
//!     `POST /api/echo` routed through the `:api` pipeline (no LiveView state
//!     machine). Proves `Plug.Parsers`, content negotiation, and the
//!     `Phoenix.Controller` dispatch path.
//!   * **JSON encoding (Jason / `:json_library`)** -- the responses are
//!     `Jason`-encoded; `POST /api/echo` round-trips a posted JSON body,
//!     proving `Jason.decode` (in `Plug.Parsers`) + `Jason.encode` both work.
//!   * **Telemetry** -- the controller emits `[:dream_acceptance, :feature,
//!     :hit]`; a handler attached at app boot increments a counter that is
//!     returned in the body. A non-zero `telemetry_hits` proves
//!     `:telemetry.attach/4` + `:telemetry.execute/3` + handler dispatch.
//!   * **Task** -- `Task.async/1` + `Task.await/1` computes `task_sum`
//!     (1..100 = 5050) off the request process.
//!   * **DateTime / Calendar** -- `DateTime.utc_now/0`, `.year`, and
//!     `DateTime.to_iso8601/1` (length 27) prove the time BIFs + calendar
//!     pure path.
//!
//! These all run over the HTTP/1.1-over-TLS path, which is the proven Phoenix
//! request path on DREAM (the HTTP/2 path is tracked separately in
//! `http2.rs`).
//!
//! ## Gating
//!
//! `#![cfg(acceptance)]` (same as `channels.rs`). Run via
//! `RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance
//! --test phoenix_features`. Direct cargo runs may skip when an external
//! prerequisite is absent; `just acceptance` treats that as a failure.
#![cfg(acceptance)]

use std::process::Command;

mod harness;

use dreamvm_acceptance::prerequisite::unavailable;
use harness::start_single_daemon_no_dist_with_acceptance_app;

/// `curl` invocation over the cluster CA against the daemon's HTTPS endpoint,
/// returning the response body (stdout). Uses HTTP/1.1 (`--http1.1`) -- the
/// proven Phoenix request path on DREAM.
fn curl_get(port: u16, ca_pem: &std::path::Path, path: &str) -> std::process::Output {
    Command::new("curl")
        .arg("--http1.1")
        .arg("--silent")
        .arg("--show-error")
        .arg("--cacert")
        .arg(ca_pem)
        .arg("--resolve")
        .arg(format!("localhost:{port}:127.0.0.1"))
        .arg(format!("https://localhost:{port}{path}"))
        .output()
        .expect("spawn curl")
}

fn curl_post_json(
    port: u16,
    ca_pem: &std::path::Path,
    path: &str,
    body: &str,
) -> std::process::Output {
    Command::new("curl")
        .arg("--http1.1")
        .arg("--silent")
        .arg("--show-error")
        .arg("--cacert")
        .arg(ca_pem)
        .arg("-H")
        .arg("Content-Type: application/json")
        .arg("-d")
        .arg(body)
        .arg("--resolve")
        .arg(format!("localhost:{port}:127.0.0.1"))
        .arg(format!("https://localhost:{port}{path}"))
        .output()
        .expect("spawn curl")
}

/// Plug pipeline + Jason + Telemetry + Task + DateTime, all in two real HTTP
/// requests, asserted against the C BEAM reference shape.
#[test]
fn phoenix_runtime_features_match_c_beam() {
    let Some(single) = start_single_daemon_no_dist_with_acceptance_app() else {
        return;
    };
    if Command::new("curl").arg("--version").output().is_err() {
        unavailable("`curl` is not available on PATH");
        return;
    }

    let ca_pem = single.pki.ca_pem.clone();
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    // Settle: let the Phoenix supervision tree finish starting.
    std::thread::sleep(std::time::Duration::from_secs(8));

    // ------------------------------------------------------------------
    // GET /api/feature -- Plug + Jason + Telemetry + Task + DateTime.
    // C BEAM reference body:
    //   {"iso8601_len":27,"nested":{...},"ok":true,"task_sum":5050,
    //    "telemetry_hits":1,"year":2026}
    // ------------------------------------------------------------------
    let out = curl_get(port, &ca_pem, "/api/feature");
    let body = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "GET /api/feature failed (exit {:?}).\nbody:{body}\nerr:{err}",
        out.status.code()
    );

    assert!(
        body.contains("\"ok\":true"),
        "GET /api/feature: missing ok=true (Plug/controller dispatch).\nbody:{body}"
    );
    // Task.async/await: 1..100 sum == 5050.
    assert!(
        body.contains("\"task_sum\":5050"),
        "GET /api/feature: Task.async/await sum must be 5050.\nbody:{body}"
    );
    // Telemetry handler fired at least once (count starts at 0, this is hit 1+).
    assert!(
        body.contains("\"telemetry_hits\":") && !body.contains("\"telemetry_hits\":0"),
        "GET /api/feature: telemetry handler must have fired (telemetry_hits > 0). \
         If this is 0 the :telemetry.attach/execute/handler path did not work.\nbody:{body}"
    );
    // DateTime/Calendar: ISO-8601 of utc_now is 27 chars (\"2026-...T...Z\").
    assert!(
        body.contains("\"iso8601_len\":27"),
        "GET /api/feature: DateTime.to_iso8601 length must be 27 (matches C BEAM).\nbody:{body}"
    );
    assert!(
        body.contains("\"year\":20"),
        "GET /api/feature: DateTime.utc_now year must be present.\nbody:{body}"
    );
    // Jason nested encode: the nested map/list survives encoding.
    assert!(
        body.contains("\"nested\":{") && body.contains("\"list\":[1,2,3]"),
        "GET /api/feature: Jason must encode the nested map/list.\nbody:{body}"
    );
    eprintln!("phoenix_features: GET /api/feature OK -- {}", body.trim());

    // ------------------------------------------------------------------
    // POST /api/echo -- Jason DECODE (Plug.Parsers) + re-encode round-trip.
    // C BEAM reference body:
    //   {"echo":{"hello":"world","n":42},"ok":true,"telemetry_hits":2}
    // ------------------------------------------------------------------
    let out = curl_post_json(port, &ca_pem, "/api/echo", r#"{"hello":"world","n":42}"#);
    let body = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "POST /api/echo failed (exit {:?}).\nbody:{body}\nerr:{err}",
        out.status.code()
    );
    assert!(
        body.contains("\"ok\":true"),
        "POST /api/echo: missing ok=true.\nbody:{body}"
    );
    // The posted JSON was decoded by Plug.Parsers (Jason) and re-encoded:
    // both the string and the integer must survive the round-trip.
    assert!(
        body.contains("\"hello\":\"world\"") && body.contains("\"n\":42"),
        "POST /api/echo: posted JSON body must round-trip (Jason decode+encode). \
         If the echo is empty, Plug.Parsers' Jason decode did not run.\nbody:{body}"
    );
    eprintln!("phoenix_features: POST /api/echo OK -- {}", body.trim());

    // ------------------------------------------------------------------
    // GET /api/boom -- deliberate crash. Phoenix/Bandit must turn the
    // controller-process crash into an HTTP 500 (C BEAM returns 500 with an
    // empty body in :prod, no debug error page). This proves DREAM's
    // crash path -- process exit -> Plug error rendering -> 500 -- behaves
    // like C BEAM rather than hanging the connection or killing the listener.
    // ------------------------------------------------------------------
    let out = Command::new("curl")
        .arg("--http1.1")
        .arg("--silent")
        .arg("--write-out")
        .arg("\nDREAM_CODE=%{response_code}\n")
        .arg("--cacert")
        .arg(&ca_pem)
        .arg("--resolve")
        .arg(format!("localhost:{port}:127.0.0.1"))
        .arg(format!("https://localhost:{port}/api/boom"))
        .output()
        .expect("spawn curl");
    let body = String::from_utf8_lossy(&out.stdout);
    assert!(
        body.contains("DREAM_CODE=500"),
        "GET /api/boom: a crashing controller action must yield HTTP 500 \
         (C BEAM returns 500). If this is 502/000 the crash took down the \
         connection/listener instead of rendering a 500.\nbody:{body}"
    );
    eprintln!("phoenix_features: GET /api/boom -> HTTP 500 (crash path matches C BEAM)");

    // After a crash, the endpoint must still serve subsequent requests --
    // the listener survived the per-request process crash (supervisor
    // semantics). Re-issue the feature request and confirm it still works.
    let out = curl_get(port, &ca_pem, "/api/feature");
    let body = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && body.contains("\"task_sum\":5050"),
        "GET /api/feature after crash: endpoint must keep serving after a \
         per-request crash (the listener survived).\nbody:{body}"
    );
    eprintln!("phoenix_features: endpoint still serving after crash (listener survived)");
}

/// Phase-0.5 mixed-workload endpoint (`GET /api/work?n=..&size=..`):
/// compute + GC + large-JSON serialize + ETS on one request path (ADR 0019
/// aggregate-application gate). PHASE 1 is correctness-before-perf: this test
/// proves the endpoint's response body is BYTE-IDENTICAL to the C BEAM
/// reference for the same request. The load driver + attribution shim +
/// aggregate script are later Phase-0.5 phases, not here.
///
/// ## C BEAM oracle (the differential reference)
///
/// The expected bodies below were captured by running the *identical*
/// `FeatureController.work/2` logic (compute kernel + GC churn + `Jason.encode!`
/// frame reduced to `byte_size`/`phash2` + ETS reset-and-`update_counter`)
/// under the `mise.toml`-pinned C BEAM (OTP 29 / Elixir 1.20) with
/// `mix run --no-start`. The whole body is a pure function of `n`/`size`
/// (see `work/2`'s determinism docstring), so the same request yields the
/// same bytes on both VMs regardless of call order. Phoenix's `json/2`
/// encodes via Jason with sorted keys, so the byte order is stable. A
/// mismatch is a real DREAM-vs-C-BEAM divergence in one of the four work
/// classes (ADR 0008), not test flake. To regenerate after a logic change,
/// re-run `work/2` under mise OTP and update these constants in lockstep.
#[test]
fn phoenix_work_endpoint_matches_c_beam() {
    let Some(single) = start_single_daemon_no_dist_with_acceptance_app() else {
        return;
    };
    if Command::new("curl").arg("--version").output().is_err() {
        unavailable("`curl` is not available on PATH");
        return;
    }

    let ca_pem = single.pki.ca_pem.clone();
    let port = single
        .daemon
        .endpoint_port
        .expect("no-dist daemon allocates an endpoint port");

    // Settle: let the Phoenix supervision tree (incl. the WorkTable ETS owner)
    // finish starting.
    std::thread::sleep(std::time::Duration::from_secs(8));

    // (query, exact C BEAM reference body). Two (n, size) points: a small one
    // and a larger one that pushes more rows through the JSON frame + GC.
    let cases: &[(&str, &str)] = &[
        (
            "/api/work?n=100&size=8",
            r#"{"compute":4670,"ets_value":108,"frame_bytes":450,"frame_digest":15734223,"gc_count":100,"n":100,"ok":true,"size":8}"#,
        ),
        (
            "/api/work?n=500&size=32",
            r#"{"compute":23744,"ets_value":532,"frame_bytes":1709,"frame_digest":36204784,"gc_count":500,"n":500,"ok":true,"size":32}"#,
        ),
    ];

    for (path, expected) in cases {
        let out = curl_get(port, &ca_pem, path);
        let body = String::from_utf8_lossy(&out.stdout);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "GET {path} failed (exit {:?}).\nbody:{body}\nerr:{err}",
            out.status.code()
        );
        // Byte-identical to the C BEAM oracle. A diff here means one of
        // compute / GC-count / JSON-serialize / ETS diverged from C BEAM.
        assert_eq!(
            body.trim_end(),
            *expected,
            "GET {path}: response body must be byte-identical to the C BEAM \
             reference (compute+GC+JSON+ETS differential).\n  dream:{}\n  cbeam:{expected}",
            body.trim_end()
        );
        eprintln!("phoenix_features: GET {path} byte-matches C BEAM");
    }

    // Re-issue the first case to prove the ETS counter is per-request
    // deterministic (reset-and-bump), not free-running: an identical request
    // must yield the identical body again regardless of prior call count.
    let (path, expected) = cases[0];
    let out = curl_get(port, &ca_pem, path);
    let body = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        body.trim_end(),
        expected,
        "GET {path} (repeat): body must be identical on a repeat request -- \
         the ETS counter is reset-and-bumped per request, not monotonic.\nbody:{body}"
    );
    eprintln!("phoenix_features: GET {path} repeat is deterministic (ETS reset-and-bump)");
}

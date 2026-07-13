//! Phoenix LiveDashboard OS-data page web-boot acceptance smoke.
//!
//! Boots the acceptance Phoenix app (now carrying `phoenix_live_dashboard` +
//! `telemetry_metrics`) on a single dist-less DREAM daemon and drives a real
//! HTTPS `GET /dashboard/os_mon` against it, asserting the OS-data page boots
//! and renders the os_mon-backed metrics that `dreamvm-bif-os-mon` serves
//! natively from `/proc`.
//!
//! ## Why this is deterministic, not flaky
//!
//! LiveDashboard's `Phoenix.LiveDashboard.OSMonPage.mount/2` calls
//! `handle_refresh/1`, which fetches the os_mon proplist
//! (`Phoenix.LiveDashboard.SystemInfo.os_mon_callback/0`:
//! `cpu_sup:util/avg1..15/nprocs`, `disksup:get_disk_data/0`,
//! `memsup:get_system_memory_data/0`) and assigns it BEFORE rendering. That
//! `mount/2` runs on the *dead* (disconnected) static HTTP render too, so a
//! plain `GET` produces fully-rendered metric values -- no live WebSocket and
//! no live-updating metric polling is involved. We assert the page chrome plus
//! the OS-data section structure (the memory / CPU / disk cards LiveDashboard
//! emits when os_mon returns a real proplist), which is stable across requests,
//! rather than the exact metric numbers (which are live and would be flaky).
//!
//! This is the web-boot proof complementing `os_mon_callback_probe.rs` (which
//! drives the same MFA sequence through the bare VM dispatch surface): here the
//! data flows through the full Phoenix/LiveView request path on DREAM.
//!
//! ## Gating
//!
//! `#![cfg(acceptance)]` (same as `phoenix_features.rs`). Run via
//! `RUSTFLAGS="--cfg acceptance" cargo test -p dreamvm-acceptance
//! --test live_dashboard_os_data`. Direct cargo runs may skip when an external
//! prerequisite is absent; `just acceptance` treats that as a failure.
#![cfg(acceptance)]

use std::process::Command;

mod harness;

use dreamvm_acceptance::prerequisite::unavailable;
use harness::start_single_daemon_no_dist_with_acceptance_app;

/// `curl` GET over the cluster CA against the daemon's HTTPS endpoint, on
/// HTTP/1.1 (the proven Phoenix request path on DREAM). Returns the full
/// output (stdout body + exit status).
fn curl_get(port: u16, ca_pem: &std::path::Path, path: &str) -> std::process::Output {
    Command::new("curl")
        .arg("--http1.1")
        .arg("--silent")
        .arg("--show-error")
        .arg("--max-time")
        .arg("120")
        .arg("--cacert")
        .arg(ca_pem)
        .arg("--resolve")
        .arg(format!("localhost:{port}:127.0.0.1"))
        .arg(format!("https://localhost:{port}{path}"))
        .output()
        .expect("spawn curl")
}

/// Full LiveDashboard OS-data page web boot: GET `/dashboard/os_mon` and assert
/// the page rendered with the os_mon-backed metric sections.
#[test]
fn live_dashboard_os_data_page_renders() {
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

    // Settle: let the Phoenix supervision tree (incl. :os_mon) finish starting.
    std::thread::sleep(std::time::Duration::from_secs(8));

    // ------------------------------------------------------------------
    // GET /dashboard/os_mon -- the LiveDashboard OS-data page. The dead
    // render runs OSMonPage.mount/2 -> handle_refresh -> os_mon_callback,
    // so the rendered HTML carries the os_mon-backed sections.
    // ------------------------------------------------------------------
    let out = curl_get(port, &ca_pem, "/dashboard/os_mon");
    let body = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    let head = &body[..body.len().min(4000)];
    assert!(
        out.status.success(),
        "GET /dashboard/os_mon failed (exit {:?}).\nerr:{err}\nbody(head):{head}",
        out.status.code(),
    );

    // LiveDashboard chrome: the page is a LiveView, so the dead render carries
    // the LiveView session container. Proves the dashboard booted and
    // static-rendered through the full Phoenix/LiveView path on DREAM.
    assert!(
        body.contains("data-phx-main") || body.contains("data-phx-session"),
        "GET /dashboard/os_mon: missing the LiveView container (data-phx-*). \
         The dashboard did not static-render through the LiveView path.\nbody(head):{head}",
    );
    // The OS-data page module loaded into the dashboard (menu text "OS Data").
    // If `:os_mon` were not a started application, OSMonPage.menu_link returns
    // `:disabled` and the page would not be reachable.
    assert!(
        body.contains("OS Data"),
        "GET /dashboard/os_mon: missing the \"OS Data\" page -- :os_mon is not a \
         started application or the OSMonPage did not load.\nbody(head):{head}",
    );

    // The memsup-backed memory card. OSMonPage renders one row per
    // `@memory_usage_sections` entry ("Used"/"Buffered"/"Cached"/"Swap") ONLY
    // when `memsup:get_system_memory_data/0` returns a real proplist with the
    // `system_total_memory` / `*_memory` keys -- an empty/`undefined` reply
    // renders no rows. Their presence proves the native memsup backend fed the
    // OS-data render. (Exact percentages are live and intentionally NOT
    // asserted -- they would be flaky.)
    for label in ["Used", "Buffered", "Cached", "Swap"] {
        assert!(
            body.contains(label),
            "GET /dashboard/os_mon: missing memory row \"{label}\" -- \
             memsup:get_system_memory_data/0 did not feed the OS-data render.\nbody(head):{head}",
        );
    }
    // The disksup-backed disk section + the cpu_sup-backed load section.
    assert!(
        body.contains("Disk"),
        "GET /dashboard/os_mon: missing the Disk section -- \
         disksup:get_disk_data/0 did not feed the OS-data render.\nbody(head):{head}",
    );
    assert!(
        body.contains("Load"),
        "GET /dashboard/os_mon: missing the Load section -- cpu_sup (avg1/5/15) \
         did not feed the OS-data render.\nbody(head):{head}",
    );
    // At least one metric value rendered into a progress bar -- proves a real
    // numeric os_mon value (not just a static label) flowed through the render.
    // The value itself is live, so we assert the bar exists, not its number.
    assert!(
        body.contains("aria-valuenow=\""),
        "GET /dashboard/os_mon: no rendered metric bar (aria-valuenow) -- the \
         os_mon proplist produced no numeric value to render.\nbody(head):{head}",
    );

    eprintln!(
        "live_dashboard_os_data: GET /dashboard/os_mon rendered the OS-data page \
         ({} bytes; OS Data + memsup memory rows + disksup Disk + cpu_sup Load + \
         live metric bars, all fed by the native /proc os_mon backend)",
        body.len()
    );
}

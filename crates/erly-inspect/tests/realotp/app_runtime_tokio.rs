use std::time::{Duration, Instant};

use dreamvm_test_support::otp_harness::OtpFixture;
use erly_dist::tokio::DistConnection;
use erly_inspect::app_runtime::tokio::{
    AppRuntimeClient, AppRuntimeClientError, AppTimeout, ApplicationKey, ApplicationKeyValue,
    ConnectOptions, IntegerOrInfinity, PidOrModule,
};
use erly_symbols::{Atom, Pid};

/// Build tokio-side ConnectOptions pointed at the fixture's private EPMD.
fn connect_options(fixture: &OtpFixture) -> ConnectOptions {
    ConnectOptions {
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], fixture.epmd_port())),
        connect_timeout: Duration::from_secs(1),
        ..ConnectOptions::default()
    }
}

/// Connect to the fixture with an async retry loop that mirrors
/// `OtpFixture::connect_live_with_retry`: retry through transient
/// NodeDown / RpcTimeout / connect failures until `which_applications`
/// confirms `kernel` is running or the budget elapses.
///
/// The blocking `connect_live_with_retry` helper is not usable here
/// because `AppRuntimeClient::connect` is async; the retry logic is
/// inlined directly. One whole-attempt deadline governs the loop: the
/// connect and the sentinel run inside the remaining allowance, so a
/// single slow attempt cannot overshoot the budget.
async fn connect_to_fixture(fixture: &OtpFixture) -> AppRuntimeClient<DistConnection> {
    let budget = Duration::from_secs(10);
    let deadline = Instant::now() + budget;
    let opts = connect_options(fixture);
    let client_name = crate::unique_client_name("app_runtime_tokio");
    let local = fixture.local_identity(&client_name);
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_string();

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "connect_to_fixture: warmed AppRuntimeClient not obtained within 10s"
        );

        // The whole attempt (connect + sentinel round trip) is bounded by
        // the remaining allowance, so the 10s budget is a real cap rather
        // than a between-attempts check.
        let attempt = tokio::time::timeout(remaining, async {
            let client = match AppRuntimeClient::connect(&local, &peer, &cookie, &opts).await {
                Ok(c) => c,
                Err(_) => return None,
            };

            // Sentinel: verify kernel is in the running set before handing back.
            match client.which_applications().await {
                Ok(apps) if apps.iter().any(|a| a.name.as_str() == "kernel") => Some(client),
                Ok(_)
                | Err(AppRuntimeClientError::NodeDown { .. })
                | Err(AppRuntimeClientError::RpcTimeout { .. }) => {
                    client.close().await;
                    None
                }
                Err(e) => panic!("connect_to_fixture sentinel fatal: {e:?}"),
            }
        })
        .await;

        match attempt {
            Ok(Some(client)) => return client,
            // Attempt exhausted its slice or hit a transient failure.
            Ok(None) => {}
            Err(_elapsed) => {
                panic!("connect_to_fixture: attempt outlived the whole-attempt budget")
            }
        }
        // The backoff sits inside the overall budget too: sleep at most
        // what remains, so the 10s deadline stays a real cap.
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "connect_to_fixture: warmed AppRuntimeClient not obtained within 10s"
        );
        tokio::time::sleep(remaining.min(Duration::from_millis(100))).await;
    }
}

/// Connect to a live OTP peer and exercise the ready-peer read paths:
/// running/loaded application listings, both `which_applications` timeout
/// forms, environment and key reads, a negative pid lookup, then close
/// and observe the driver's clean shutdown. Mutation verbs
/// (load/unload/start/stop and env writes) are covered by the immutable
/// reply oracle in `tests/suite/app_runtime/oracle.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_runtime_tokio_live_against_real_otp() {
    let Some(fixture) = crate::shared_default_fixture() else {
        return; // toolchain not available; skip gracefully.
    };

    // `connect_to_fixture` retries through the fresh-connection NodeDown race
    // and round-trips one `which_applications()` sentinel before returning.
    let live = connect_to_fixture(fixture).await;

    // -- which_applications() -> contains kernel and stdlib --
    let apps = live.which_applications().await.expect("which_applications");
    eprintln!(
        "running applications: {:?}",
        apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>()
    );
    assert!(
        apps.iter().any(|a| a.name.as_str() == "kernel"),
        "kernel should be in which_applications"
    );
    assert!(
        apps.iter().any(|a| a.name.as_str() == "stdlib"),
        "stdlib should be in which_applications"
    );

    // -- loaded_applications() -> contains kernel and stdlib --
    let loaded = live
        .loaded_applications()
        .await
        .expect("loaded_applications");
    eprintln!(
        "loaded applications: {:?}",
        loaded.iter().map(|a| a.name.as_str()).collect::<Vec<_>>()
    );
    assert!(
        loaded.iter().any(|a| a.name.as_str() == "kernel"),
        "kernel should be in loaded_applications"
    );
    assert!(
        loaded.iter().any(|a| a.name.as_str() == "stdlib"),
        "stdlib should be in loaded_applications"
    );

    // -- which_applications_with_timeout: ready-reply smoke for both
    //    timeout forms. The peer is ready, so these pin the successful
    //    round trip (the finite argument's wire encoding is pinned in
    //    tests/suite/app_runtime/encoding.rs); expiry behaviour belongs
    //    to the application controller's own gen_server timeout.
    let apps_millis = live
        .which_applications_with_timeout(AppTimeout::Millis(5000))
        .await
        .expect("which_applications_with_timeout(Millis(5000))");
    assert!(
        apps_millis.iter().any(|a| a.name.as_str() == "kernel"),
        "kernel should be in which_applications_with_timeout(Millis(5000))"
    );

    // -- which_applications_with_timeout(Infinity) -> contains kernel --
    let apps_inf = live
        .which_applications_with_timeout(AppTimeout::Infinity)
        .await
        .expect("which_applications_with_timeout(Infinity)");
    assert!(
        apps_inf.iter().any(|a| a.name.as_str() == "kernel"),
        "kernel should be in which_applications_with_timeout(Infinity)"
    );

    // -- get_all_env(kernel) -> non-empty --
    let kernel_env = live
        .get_all_env(Atom::known("kernel"))
        .await
        .expect("get_all_env(kernel)");
    eprintln!(
        "kernel env keys: {:?}",
        kernel_env
            .iter()
            .map(|(k, _)| k.as_str())
            .collect::<Vec<_>>()
    );
    assert!(
        !kernel_env.is_empty(),
        "kernel should have a non-empty environment"
    );

    // -- get_all_key(kernel) -> Some(keys), vsn starts with a digit --
    let all_keys = live
        .get_all_key(Atom::known("kernel"))
        .await
        .expect("get_all_key(kernel)");
    let keys = all_keys.expect("kernel should be loaded");
    eprintln!("kernel vsn: {:?}", keys.vsn);
    let vsn = keys.vsn.expect("kernel vsn should be present");
    assert!(
        vsn.chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false),
        "kernel vsn should start with a digit, got: {vsn}"
    );

    // -- maxP / maxT typed-key probe. kernel.app declares neither key,
    //    so the application controller supplies its defaults: both
    //    resolve to `infinity` (`application_controller.erl`: `MaxP =
    //    get_opt(maxP, Opts, infinity)`, same for `maxT`) and
    //    `get_all_key` projects both keys unconditionally. If the
    //    wire-atom case slips back to `max_t`, the value lands in
    //    `AppKeys::other` instead of the typed field, and these asserts
    //    catch it.
    eprintln!("kernel maxP: {:?}", keys.max_p);
    eprintln!("kernel maxT: {:?}", keys.max_t);
    assert_eq!(
        keys.max_p.as_ref(),
        Some(&IntegerOrInfinity::Infinity),
        "kernel maxP should default to infinity, got {:?}",
        keys.max_p
    );
    assert_eq!(
        keys.max_t.as_ref(),
        Some(&IntegerOrInfinity::Infinity),
        "kernel maxT should default to infinity, got {:?}",
        keys.max_t
    );
    assert!(
        !keys
            .other
            .iter()
            .any(|(k, _)| matches!(k.as_str(), "maxP" | "maxT" | "max_p" | "max_t")),
        "maxP/maxT must not leak into AppKeys::other"
    );

    // -- get_all_key(no_such_app) -> Ok(None) --
    let missing = live
        .get_all_key(Atom::known("erly_no_such_app_xyz"))
        .await
        .expect("get_all_key(no_such_app)");
    assert!(missing.is_none(), "non-existent app should return None");

    // -- get_key(kernel, Vsn) -> Some(String(_)) agreeing with
    //    get_all_key's vsn. Both routes read the same loaded-application
    //    record field (`application_controller.erl get_all_key/1`), so
    //    the versions must agree.
    let vsn_val = live
        .get_key(Atom::known("kernel"), ApplicationKey::Vsn)
        .await
        .expect("get_key(kernel, Vsn)");
    let vsn_val = vsn_val.expect("Vsn should be present for kernel");
    eprintln!("get_key kernel vsn: {vsn_val:?}");
    let ApplicationKeyValue::String(single_vsn) = vsn_val else {
        panic!("expected String for Vsn, got {vsn_val:?}");
    };
    assert_eq!(
        single_vsn, vsn,
        "get_key(kernel, Vsn) disagrees with get_all_key(kernel) vsn"
    );

    // -- get_key(stdlib, Applications) -> Some(AtomList(_)) containing kernel.
    //
    // stdlib's `.app` file declares `{applications, [kernel]}`. kernel itself
    // has no application deps (it sits at the bottom of the boot DAG), so
    // querying kernel would return an empty list and provide no shape signal.
    // stdlib gives both: the AtomList arm and a known-membership check.
    let apps_val = live
        .get_key(Atom::known("stdlib"), ApplicationKey::Applications)
        .await
        .expect("get_key(stdlib, Applications)");
    let apps_val = apps_val.expect("Applications should be present for stdlib");
    eprintln!("get_key stdlib applications: {apps_val:?}");
    match apps_val {
        ApplicationKeyValue::AtomList(atoms) => {
            assert!(
                atoms.iter().any(|a| a.as_str() == "kernel"),
                "stdlib Applications should contain kernel, got {atoms:?}"
            );
        }
        other => panic!("expected AtomList for Applications, got {other:?}"),
    }

    // -- get_key(no_such_app, Vsn) -> Ok(None) --
    let missing_key = live
        .get_key(Atom::known("erly_no_such_app_xyz"), ApplicationKey::Vsn)
        .await
        .expect("get_key(no_such_app, Vsn)");
    assert!(missing_key.is_none(), "non-existent app key should be None");

    // -- get_application(<0.0.0>, the peer's init process) -> Ok(None) --
    // `<0.0.0>` is live: it is the peer's `init` process (verified on the
    // pinned OTP 29.1.2 via `whereis(init)`). It belongs to no
    // application -- `init` runs outside every application master -- so
    // `application:get_application/1` returns `undefined`, which decodes
    // to `None`. The pid carries the peer's negotiated creation (read
    // from the wire during the handshake, exposed by `peer()`) so it
    // decodes against the current incarnation.
    let peer_atom = Atom::from_utf8(fixture.peer_node_name().as_str().as_bytes())
        .expect("peer node name fits OTP atom cap");
    let init_pid = Pid::new(
        peer_atom,
        0,                    // process number
        0,                    // serial
        live.peer().creation, // negotiated peer incarnation
    );
    let app_of_init = live
        .get_application(PidOrModule::Pid(init_pid))
        .await
        .expect("get_application(init_pid)");
    eprintln!("get_application(<0.0.0> init): {app_of_init:?}");
    assert!(
        app_of_init.is_none(),
        "init (<0.0.0>) belongs to no application; get_application should return None"
    );

    let shutdown = live.close().await;
    assert!(
        shutdown.clean,
        "app-runtime tokio driver should shut down cleanly"
    );
}

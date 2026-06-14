//! Real-OTP integration tests for `erly-app-runtime-tokio`.
//!
//! Tests self-skip when `epmd`/`erl` are absent (OtpFixture::start returns
//! None). Run directly:
//!   cargo test -p erly-app-runtime-tokio --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips gracefully.
//!
//! Per the scope doc Definition of done:
//! - `which_applications()` -> contains `kernel` and `stdlib`.
//! - `loaded_applications()` -> contains `kernel` and `stdlib`.
//! - `which_applications_with_timeout(Millis(5000))` -> contains `kernel`.
//! - `which_applications_with_timeout(Infinity)` -> contains `kernel`.
//! - `get_all_env(kernel)` -> non-empty list.
//! - `get_all_key(kernel)` -> `Some(keys)`, `keys.vsn` starts with a digit.
//! - `get_all_key(no_such_app)` -> `Ok(None)`.
//! - `get_key(kernel, Vsn)` -> `Some(String(_))`.
//! - `get_key(stdlib, Applications)` -> `Some(AtomList(_))` containing kernel.
//! - `get_key(no_such_app, Vsn)` -> `Ok(None)`.
//! - `get_application(<bogus pid>)` -> `Ok(None)`.

use std::time::{Duration, Instant};

use erly_app_runtime_tokio::{
    AppRuntimeClient, AppRuntimeClientError, AppTimeout, ApplicationKey, ApplicationKeyValue,
    ConnectOptions, IntegerOrInfinity, PidOrModule,
};
use erly_erldist_tokio::DistConnection;
use erly_otp_harness::{OtpFixture, OtpNodeSpec};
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
/// inlined directly.
async fn connect_to_fixture(fixture: &OtpFixture) -> AppRuntimeClient<DistConnection> {
    let budget = Duration::from_secs(10);
    let deadline = Instant::now() + budget;
    let opts = connect_options(fixture);
    let local = fixture.local_identity("appruntime_tokio_client");
    let peer = fixture.peer_node_name();
    let cookie = fixture.cookie().to_string();

    loop {
        assert!(
            Instant::now() < deadline,
            "connect_to_fixture: warmed AppRuntimeClient not obtained within 10s"
        );

        let client = match AppRuntimeClient::connect(&local, &peer, &cookie, &opts).await {
            Ok(c) => c,
            Err(_) => {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };

        // Sentinel: verify kernel is in the running set before handing back.
        match client.which_applications().await {
            Ok(apps) if apps.iter().any(|a| a.name.as_str() == "kernel") => return client,
            Ok(_)
            | Err(AppRuntimeClientError::NodeDown { .. })
            | Err(AppRuntimeClientError::RpcTimeout { .. }) => {
                client.close().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => panic!("connect_to_fixture sentinel fatal: {e:?}"),
        }
    }
}

/// Connect, exercise every public method per the DoD.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn app_runtime_tokio_live_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("appruntimetokiotest")) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    // `connect_to_fixture` retries through the fresh-connection NodeDown race
    // and round-trips one `which_applications()` sentinel before returning.
    let live = connect_to_fixture(&fixture).await;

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

    // -- which_applications_with_timeout(Millis(5000)) -> contains kernel --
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

    // -- maxP / maxT typed-key probe. The kernel `.app` file declares
    //    `{maxT, infinity}`. If the wire-atom case slips back to
    //    `max_t`, the value lands in `AppKeys::other` instead of the
    //    typed field, and this assert catches it.
    eprintln!("kernel maxT: {:?}", keys.max_t);
    let max_t = keys
        .max_t
        .as_ref()
        .expect("kernel maxT should be present and typed");
    assert!(
        matches!(
            max_t,
            IntegerOrInfinity::Infinity | IntegerOrInfinity::Integer(_)
        ),
        "kernel maxT should decode to IntegerOrInfinity, got {max_t:?}"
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

    // -- get_key(kernel, Vsn) -> Some(String(_)) --
    let vsn_val = live
        .get_key(Atom::known("kernel"), ApplicationKey::Vsn)
        .await
        .expect("get_key(kernel, Vsn)");
    let vsn_val = vsn_val.expect("Vsn should be present for kernel");
    eprintln!("get_key kernel vsn: {vsn_val:?}");
    assert!(
        matches!(vsn_val, ApplicationKeyValue::String(_)),
        "expected String for Vsn, got {vsn_val:?}"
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

    // -- get_application(<bogus pid>) -> Ok(None) --
    // Construct a pid with the peer's node atom and a process number that
    // almost certainly doesn't belong to any application (process 0 on the
    // peer doesn't exist as a real process, so the BIF returns `undefined`).
    let peer_atom = Atom::from_utf8(fixture.peer_node_name().as_str().as_bytes())
        .expect("peer node name fits OTP atom cap");
    let bogus_pid = Pid::new(
        peer_atom, 0, // process number
        0, // serial
        1, // creation
    );
    let app_of_pid = live
        .get_application(PidOrModule::Pid(bogus_pid))
        .await
        .expect("get_application(bogus_pid)");
    eprintln!("get_application(bogus_pid): {app_of_pid:?}");
    assert!(
        app_of_pid.is_none(),
        "bogus pid should return None from get_application"
    );

    let shutdown = live.close().await;
    assert!(
        shutdown.clean,
        "app-runtime tokio driver should shut down cleanly"
    );
}

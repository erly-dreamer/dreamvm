//! Real-OTP integration tests for `rizer-app-runtime-live`.
//!
//! Tests self-skip via `OtpFixture::start` returning `None` when
//! `epmd`/`erl` are absent. Run directly:
//!   cargo test -p rizer-app-runtime-live --test realotp
//!
//! Requires `epmd` and `erl` on PATH (from the `mise.toml`-pinned OTP
//! toolchain). If either binary is absent the harness skips the test
//! gracefully.
//!
//! Per the scope doc Definition of done:
//! - `which_applications()` -> contains `kernel` and `stdlib`.
//! - `get_all_env(kernel)` -> non-empty list.
//! - `get_all_key(kernel)` -> `Some(keys)`, `keys.vsn` is `Some(s)`,
//!   `s` starts with a digit (semver-ish).
//! - `get_all_key(no_such_app)` -> `Ok(None)`.
//! - `get_key(kernel, Vsn)` -> `Some(String(_))`.
//! - `get_key(kernel, Applications)` -> `Some(AtomList(_))` containing
//!   at least one entry.
//! - `get_key(no_such_app, Vsn)` -> `Ok(None)`.
//! - `get_application(<bogus pid>)` -> `Ok(None)`.

use std::thread;
use std::time::{Duration, Instant};

use rizer_app_runtime_live::{
    AppRuntimeLive, ApplicationKey, ApplicationKeyValue, IntegerOrInfinity,
};
use rizer_otp_harness::{OtpFixture, OtpNodeSpec};
use rizer_symbols::{Atom, Pid};

fn connect_to_fixture(fixture: &OtpFixture) -> AppRuntimeLive {
    let local = fixture.local_identity("appruntime_client");
    let peer = fixture.peer_node_name();
    let opts = fixture.connect_options();
    AppRuntimeLive::connect(&local, &peer, fixture.cookie(), &opts)
        .expect("AppRuntimeLive::connect")
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// Poll `which_applications` until `kernel` and `stdlib` register as
/// running, or until `deadline` elapses. The harness's EPMD readiness
/// probe confirms the BEAM is dist-listening (net_kernel up), but the
/// application_controller's "running" set is populated slightly later
/// in the boot sequence -- there is a race between the dist port being
/// open and kernel/stdlib being marked running. Polling closes it.
fn wait_for_kernel_and_stdlib(live: &mut AppRuntimeLive, budget: Duration) {
    let deadline = Instant::now() + budget;
    loop {
        let apps = live.which_applications().expect("which_applications");
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        if names.contains(&"kernel") && names.contains(&"stdlib") {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "kernel and stdlib did not register as running within {budget:?}; \
                 last which_applications: {names:?}"
            );
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Connect, exercise every public method per the DoD.
#[test]
fn app_runtime_live_against_real_otp() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("appruntimetest")) {
        Some(f) => f,
        None => return, // toolchain not available; skip gracefully.
    };

    let mut live = connect_to_fixture(&fixture);

    // Wait out the boot-vs-dist-port race before any assertions.
    wait_for_kernel_and_stdlib(&mut live, Duration::from_secs(5));

    // -- which_applications() -> contains kernel and stdlib --
    let apps = live.which_applications().expect("which_applications");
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

    // -- get_all_env(kernel) -> non-empty --
    let kernel_env = live
        .get_all_env(atom("kernel"))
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
        .get_all_key(atom("kernel"))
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
        .get_all_key(atom("rizer_no_such_app_xyz"))
        .expect("get_all_key(no_such_app)");
    assert!(missing.is_none(), "non-existent app should return None");

    // -- get_key(kernel, Vsn) -> Some(String(_)) --
    let vsn_val = live
        .get_key(atom("kernel"), ApplicationKey::Vsn)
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
        .get_key(atom("stdlib"), ApplicationKey::Applications)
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
        .get_key(atom("rizer_no_such_app_xyz"), ApplicationKey::Vsn)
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
        1, // creation (any; the BIF checks for live processes, not encoding)
    );
    let app_of_pid = live
        .get_application(bogus_pid)
        .expect("get_application(bogus_pid)");
    eprintln!("get_application(bogus_pid): {app_of_pid:?}");
    assert!(
        app_of_pid.is_none(),
        "bogus pid should return None from get_application"
    );

    live.close();
}

//! Differential: the standalone `erl_call` interface against pinned OTP 29.
//!
//! ## What this lane pins
//!
//! `erl_call` is the shell's way into a running node: it joins the cluster as a
//! hidden node, runs one `rpc:call`, prints the reply, and exits. Scripts read
//! all three of its channels, so all three are compared here against the pinned
//! `erl_interface` binary (stdout, stderr, and the exit status) for every
//! command form. OTP is the oracle (ADR 0008).
//!
//! Both engines are driven against the **same running node**, so a difference
//! is a difference in `erl_call` and not in the peer.
//!
//! The forms covered are the whole documented flag set except the two switches
//! DREAM's `erl_call` refuses outright rather than accepting and ignoring
//! (`-R`, whose dynamic client name DREAM's dist stack cannot request, and
//! OTP's private `-__uh_test__`; see the `dreamvm-runner` `erl_call_cmd`
//! module docs):
//!
//! * target selection: `-sname`, `-name`, `-n`, and `-address [HOST:]PORT`
//! * `-c` (cookie) and the `~/.erlang.cookie` fallback when it is absent
//! * `-h` (client node name) and `-r` (clock-derived client node name)
//! * `-a 'Mod Fun Args'`, including the `ei_format` argument dialect's failures
//! * `-e` (evaluate stdin) and `-m` (compile a module read from stdin)
//! * `-fetch_stdout`, `-no_result_term`, `-v`, `-d`
//! * `-timeout`, whose expiry is death by `SIGALRM`, not an exit status
//! * `-q` (halt the peer) and `-s` (start a peer), in their own test so the
//!   nodes they create and destroy cannot perturb the shared-node matrix
//!
//! ## Normalisation
//!
//! Exactly one substitution is applied before comparing: `erl_call` interpolates
//! `argv[0]` into every usage line, and the two binaries necessarily live at
//! different paths, so each program's own path becomes `PROG`. Nothing else is
//! rewritten: the diagnostics, the rendered terms, and the statuses are
//! compared as text. Output is decoded as lossy UTF-8 first, so this lane does
//! not distinguish byte sequences that decode to the same replacement text.
//!
//! A probe that hangs is killed with its whole process group and recorded as a
//! distinct `Observed::TimedOut` outcome, so a hang can never equal, or be
//! mistaken for, output that happens to contain the word.

#[allow(unused_imports)]
use crate::support;
use dreamvm_test::toolchain::{SpawnedEpmd, free_port};

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What one probe observed: its rendered result, or the fact that it hung.
#[derive(Debug, PartialEq, Eq)]
enum Observed {
    Done(String),
    TimedOut,
}

impl From<String> for Observed {
    fn from(text: String) -> Self {
        Self::Done(text)
    }
}

/// The shared cookie for every node and client in this file.
const COOKIE: &str = "dreamerlcalldiffcookie";

/// How long any one `erl_call` invocation may take, stdin included, before its
/// process group is killed and it is recorded as a hang.
const PROBE_TIMEOUT: Duration = Duration::from_secs(45);

/// What all probes of one test may spend together, kept under the nextest cap so
/// a wedge reports which probe hung instead of "test timed out".
const TEST_BUDGET: Duration = Duration::from_secs(150);

/// The wall for the next probe: its own cap, or what is left of the test budget.
fn probe_wall() -> Duration {
    static STARTED: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let started = *STARTED.get_or_init(Instant::now);
    TEST_BUDGET
        .saturating_sub(started.elapsed())
        .min(PROBE_TIMEOUT)
}

/// What cleanup may spend quitting one node, independent of the test budget.
const CLEANUP_WALL: Duration = Duration::from_secs(10);

/// How long to wait for a freshly started node to register with EPMD.
const NODE_SETTLE: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// The shared-node matrix
// ---------------------------------------------------------------------------

#[test]
fn erl_call_surface_matches_otp() {
    let otp_root = support::otp_root().expect(
        "the pinned OTP installation is required: this differential compares DREAM's \
         erl_call against OTP's own and cannot report anything without it",
    );
    let otp_erl_call = otp_erl_call(&otp_root);

    let work = support::tempdir("erl-call-surface");
    let home = work.join("home");
    std::fs::create_dir_all(&home).expect("create the probe HOME");
    write_cookie(&home);
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("start private EPMD");

    let dream_erl_call = dream_entry(&work);
    let node = Node::start(&otp_root, epmd_port, "dreamecdiff", &home);
    let port = node.dist_port(&otp_root, epmd_port);

    let otp = probe_matrix(
        &otp_erl_call,
        &otp_root,
        epmd_port,
        &home,
        &node.name,
        port,
        "otpmod",
    );
    let dream = probe_matrix(
        &dream_erl_call,
        &otp_root,
        epmd_port,
        &home,
        &node.name,
        port,
        "dreammod",
    );

    // A probe set that observed almost nothing means the harness broke, not
    // that the two implementations agree.
    assert!(
        otp.len() > 25,
        "the OTP oracle produced too few observations: {otp:#?}"
    );
    assert_no_hangs("OTP", &otp);
    assert_no_hangs("DREAM", &dream);
    assert_eq!(
        dream, otp,
        "DREAM's erl_call surface must match OTP 29.\nDREAM: {dream:#?}\nOTP:   {otp:#?}"
    );
}

/// Every command form that can share one long-lived node.
fn probe_matrix(
    erl_call: &Path,
    otp_root: &Path,
    epmd_port: u16,
    home: &Path,
    node: &str,
    port: u16,
    module: &str,
) -> BTreeMap<String, Observed> {
    let mut seen = BTreeMap::new();
    let seq = Cell::new(0u32);
    let next_client = || {
        let id = seq.get().wrapping_add(1);
        seq.set(id);
        format!("dreamecc{module}{id}")
    };
    let run = |args: &[&str]| {
        Probe::new(erl_call, otp_root, epmd_port, home)
            .args(args)
            .run()
    };
    let run_stdin = |args: &[&str], stdin: &str| {
        Probe::new(erl_call, otp_root, epmd_port, home)
            .args(args)
            .stdin(stdin)
            .run()
    };

    let target = ["-sname", node, "-c", COOKIE];
    // Give shared-node probes distinct `-h` client names unless the probe
    // explicitly exercises client-name selection (`apply/node` tests default
    // `c17`, `client/hidden-name` tests `-h`, and `client/random-name` tests
    // `-r`), so back-to-back probes within one wall-clock second cannot race
    // TCP EOF teardown of a prior `c17@host` connection on the target node.
    let with_unique_client = |extra: &[&str]| -> Vec<String> {
        let client = next_client();
        target
            .iter()
            .copied()
            .chain(["-h", client.as_str()])
            .chain(extra.iter().copied())
            .map(str::to_owned)
            .collect()
    };
    let run_with = |extra: &[&str]| {
        let owned = with_unique_client(extra);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        Probe::new(erl_call, otp_root, epmd_port, home)
            .args(&refs)
            .run()
    };

    // --- argument handling, no connection needed -------------------------
    seen.insert("usage/help".into(), run(&["-?"]));
    seen.insert("usage/no-args".into(), run(&[]));
    seen.insert("usage/illegal-flag".into(), run(&["-zz"]));
    seen.insert("usage/not-a-flag".into(), run(&["notaflag"]));
    seen.insert("usage/three-char-flag".into(), run(&["-sn", "x"]));
    seen.insert("usage/missing-sname".into(), run(&["-sname"]));
    seen.insert("usage/missing-cookie".into(), run(&["-c"]));
    seen.insert("usage/missing-apply".into(), run(&["-a"]));
    seen.insert("usage/address-zero".into(), run(&["-address", "0"]));
    seen.insert("usage/address-too-big".into(), run(&["-address", "65536"]));
    seen.insert("usage/address-junk".into(), run(&["-address", "notaport"]));
    seen.insert("usage/timeout-zero".into(), run(&["-timeout", "0"]));
    seen.insert(
        "usage/timeout-too-big".into(),
        run(&["-timeout", "1048576"]),
    );
    // Conflicting combinations route through usage(), which exits 0.
    seen.insert(
        "usage/address-with-sname".into(),
        run(&["-address", "1234", "-sname", "somenode"]),
    );
    seen.insert(
        "usage/address-with-start".into(),
        run(&["-address", "1234", "-s"]),
    );
    seen.insert(
        "usage/eval-with-module".into(),
        run(&["-sname", "somenode", "-e", "-m"]),
    );

    // --- connection failures ---------------------------------------------
    seen.insert(
        "connect/wrong-cookie".into(),
        run(&[
            "-sname",
            node,
            "-c",
            "definitelywrongcookie",
            "-a",
            "erlang node []",
        ]),
    );
    seen.insert(
        "connect/no-such-node".into(),
        run(&[
            "-sname",
            "dreamecnosuchnode",
            "-c",
            COOKIE,
            "-a",
            "erlang node []",
        ]),
    );
    seen.insert(
        "connect/address-unused-port".into(),
        run(&["-address", "1", "-c", COOKIE, "-a", "erlang node []"]),
    );
    // An explicit host is resolved before any connect attempt.
    seen.insert(
        "connect/address-unresolvable-host".into(),
        run(&[
            "-address",
            "dreamec-no-such-host.invalid:1",
            "-c",
            COOKIE,
            "-a",
            "erlang node []",
        ]),
    );

    // --- applying functions ----------------------------------------------
    // Exercise bare default `c17@host` client naming once here; all other
    // shared-node probes use unique `-h` names or `-r` so back-to-back sockets
    // never race `c17` teardown on the target node.
    seen.insert(
        "apply/node".into(),
        run(&["-sname", node, "-c", COOKIE, "-a", "erlang node []"]),
    );
    seen.insert("apply/seq".into(), run_with(&["-a", "lists seq [1,5]"]));
    seen.insert("apply/float".into(), run_with(&["-a", "erlang float [1]"]));
    seen.insert(
        "apply/long-string".into(),
        run_with(&["-a", "erlang length [\"no tilde in here\"]"]),
    );
    seen.insert(
        "apply/binary-result".into(),
        run_with(&["-a", "erlang term_to_binary [ok]"]),
    );
    seen.insert(
        "apply/map-result".into(),
        run_with(&["-a", "maps from_list [[{a,1},{b,2}]]"]),
    );
    // A remote crash is a printable result term, not a failure status.
    seen.insert(
        "apply/badrpc-undef".into(),
        run_with(&["-a", "no_such_mod_here no_such_fun []"]),
    );
    // Only a module name means Mod:start().
    seen.insert(
        "apply/module-only".into(),
        run_with(&["-a", "no_such_mod_here"]),
    );
    seen.insert(
        "apply/module-and-function".into(),
        run_with(&["-a", "no_such_mod_here some_fun"]),
    );
    seen.insert("apply/empty-string".into(), run_with(&["-a", "   "]));
    // `ei_format` rejects binaries outright...
    seen.insert(
        "apply/binary-argument".into(),
        run_with(&["-a", "erlang length <<1>>"]),
    );
    // ...and reads `~` as a format directive, which erl_call never supplies an
    // argument for, so any tilde anywhere is fatal.
    seen.insert(
        "apply/tilde-bare".into(),
        run_with(&["-a", "erlang length [a~b]"]),
    );
    seen.insert(
        "apply/tilde-in-string".into(),
        run_with(&["-a", "erlang length [[\"a~b\"]]"]),
    );
    seen.insert(
        "apply/no-result-term".into(),
        run_with(&["-no_result_term", "-a", "erlang node []"]),
    );

    // --- client node naming and diagnostics -------------------------------
    seen.insert(
        "client/hidden-name".into(),
        run(&[
            "-sname",
            node,
            "-c",
            COOKIE,
            "-h",
            "dreamecclient",
            "-a",
            "erlang node []",
        ]),
    );
    seen.insert(
        "client/random-name".into(),
        run(&["-sname", node, "-c", COOKIE, "-r", "-a", "erlang node []"]),
    );
    seen.insert(
        "diag/verbose".into(),
        run_with(&["-v", "-a", "erlang node []"]),
    );
    seen.insert(
        "diag/debug".into(),
        run_with(&["-d", "-a", "erlang node []"]),
    );
    // The cookie fallback: no -c, so ~/.erlang.cookie in the probe HOME is read.
    let c_home = next_client();
    seen.insert(
        "client/cookie-from-home".into(),
        run(&["-sname", node, "-h", &c_home, "-a", "erlang node []"]),
    );

    // Long-form target spelling: the peer is the short-name node started
    // above; these cases pass the host-qualified `node@host` spelling through
    // -n / -name / -sname against it, so they pin target spelling, not a
    // long-name distribution session.
    let host = short_hostname(otp_root);
    let long_target = format!("{node}@{host}");
    let c_n = next_client();
    seen.insert(
        "target/dash-n".into(),
        run(&[
            "-n",
            &long_target,
            "-c",
            COOKIE,
            "-h",
            &c_n,
            "-a",
            "erlang node []",
        ]),
    );
    let c_name = next_client();
    seen.insert(
        "target/dash-name".into(),
        run(&[
            "-name",
            &long_target,
            "-c",
            COOKIE,
            "-h",
            &c_name,
            "-a",
            "erlang node []",
        ]),
    );
    let c_shost = next_client();
    seen.insert(
        "target/sname-with-host".into(),
        run(&[
            "-sname",
            &long_target,
            "-c",
            COOKIE,
            "-h",
            &c_shost,
            "-a",
            "erlang node []",
        ]),
    );

    // --- -address ---------------------------------------------------------
    let port_text = port.to_string();
    let host_port = format!("{host}:{port}");
    let c_ap = next_client();
    seen.insert(
        "address/port-only".into(),
        run(&[
            "-address",
            &port_text,
            "-c",
            COOKIE,
            "-h",
            &c_ap,
            "-a",
            "erlang node []",
        ]),
    );
    let c_ahp = next_client();
    seen.insert(
        "address/host-and-port".into(),
        run(&[
            "-address",
            &host_port,
            "-c",
            COOKIE,
            "-h",
            &c_ahp,
            "-a",
            "erlang node []",
        ]),
    );
    let c_av = next_client();
    seen.insert(
        "address/verbose".into(),
        run(&[
            "-address",
            &port_text,
            "-c",
            COOKIE,
            "-h",
            &c_av,
            "-v",
            "-a",
            "erlang node []",
        ]),
    );

    // --- stdout forwarding -------------------------------------------------
    // Without -fetch_stdout the group-leader slot is the atom `user`, so the
    // peer prints to its own io server and the call still returns.
    seen.insert(
        "stdout/not-fetched".into(),
        run_with(&["-a", "io format [\"peer-side output\"]"]),
    );
    seen.insert(
        "stdout/fetched".into(),
        run_with(&["-fetch_stdout", "-a", "io format [\"fetched output\"]"]),
    );
    seen.insert(
        "stdout/fetched-no-result".into(),
        run_with(&[
            "-fetch_stdout",
            "-no_result_term",
            "-a",
            "io format [\"only stdout\"]",
        ]),
    );

    // --- -e ----------------------------------------------------------------
    let eval = |extra: &[&str], source: &str| {
        let owned = with_unique_client(extra);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        Probe::new(erl_call, otp_root, epmd_port, home)
            .args(&refs)
            .stdin(source)
            .run()
    };
    seen.insert("eval/tuple".into(), eval(&["-e"], "X=1,Y=2,{X,Y}.\n"));
    seen.insert("eval/list".into(), eval(&["-e"], "lists:seq(1,3).\n"));
    seen.insert("eval/incomplete".into(), eval(&["-e"], "X=1,Y=2,{X,Y}"));
    seen.insert(
        "eval/syntax-error".into(),
        eval(&["-e"], "this is not erlang.\n"),
    );
    seen.insert(
        "eval/no-result-term".into(),
        eval(&["-no_result_term", "-e"], "{a,b}.\n"),
    );
    seen.insert(
        "eval/fetch-stdout".into(),
        eval(&["-fetch_stdout", "-e"], "io:format(\"eval output\").\n"),
    );

    // --- -m ----------------------------------------------------------------
    // Each engine compiles its own module name so the two runs cannot observe
    // each other's upload; both modules export the same answer, so the
    // follow-up call's output is identical when both engines worked.
    let source =
        format!("-module({module}).\n-export([answer/0]).\nanswer() -> compiled_and_loaded.\n");
    let upload_owned = with_unique_client(&["-m"]);
    let upload_args: Vec<&str> = upload_owned.iter().map(String::as_str).collect();
    seen.insert("module/upload".into(), run_stdin(&upload_args, &source));
    seen.insert(
        "module/call-after-upload".into(),
        run_with(&["-a", &format!("{module} answer []")]),
    );

    // --- -timeout ----------------------------------------------------------
    // The expiry is SIGALRM's default disposition, so the harness records
    // signal death rather than an exit status.
    seen.insert(
        "timeout/expires".into(),
        run_with(&["-timeout", "1", "-a", "timer sleep [10000]"]),
    );
    seen.insert(
        "timeout/not-reached".into(),
        run_with(&["-timeout", "30", "-a", "erlang node []"]),
    );

    seen
}

// ---------------------------------------------------------------------------
// Node lifecycle: -q and -s
// ---------------------------------------------------------------------------

#[test]
fn erl_call_node_lifecycle_matches_otp() {
    let otp_root = support::otp_root().expect(
        "the pinned OTP installation is required: this differential compares DREAM's \
         erl_call against OTP's own and cannot report anything without it",
    );
    let otp_erl_call = otp_erl_call(&otp_root);

    let work = support::tempdir("erl-call-lifecycle");
    let home = work.join("home");
    std::fs::create_dir_all(&home).expect("create the probe HOME");
    write_cookie(&home);
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("start private EPMD");
    let dream_erl_call = dream_entry(&work);

    let otp = probe_lifecycle(&otp_erl_call, &otp_root, epmd_port, &home, "otp");
    let dream = probe_lifecycle(&dream_erl_call, &otp_root, epmd_port, &home, "drm");

    assert!(
        otp.len() >= 6,
        "the OTP oracle produced too few observations: {otp:#?}"
    );
    assert_no_hangs("OTP", &otp);
    assert_no_hangs("DREAM", &dream);
    assert_eq!(
        dream, otp,
        "DREAM's erl_call node lifecycle must match OTP 29.\nDREAM: {dream:#?}\nOTP:   {otp:#?}"
    );
}

/// `-q` and `-s`, each against nodes named for the engine under test.
fn probe_lifecycle(
    erl_call: &Path,
    otp_root: &Path,
    epmd_port: u16,
    home: &Path,
    tag: &str,
) -> BTreeMap<String, Observed> {
    let mut seen = BTreeMap::new();
    let run = |args: &[&str]| {
        Probe::new(erl_call, otp_root, epmd_port, home)
            .args(args)
            .run()
    };
    // Names of the nodes this probe may create: the only text the engine tag is
    // folded out of afterwards.
    let absent = format!("dreamecq{tag}absent");
    let live = format!("dreamecq{tag}live");
    let started = format!("dreamecs{tag}start");
    let via_script = format!("dreamecx{tag}");
    // Nodes `-s` starts are not children of this process; quit them on every
    // exit path, including a failed assertion above.
    let _started_guard = QuitOnDrop::new(erl_call, otp_root, epmd_port, home, &started);
    let _script_guard = QuitOnDrop::new(erl_call, otp_root, epmd_port, home, &via_script);

    // `-q` against a node that was never there is a success: the node is gone,
    // which is what was asked for.
    seen.insert(
        "halt/absent-node".into(),
        run(&["-sname", &absent, "-c", COOKIE, "-q"]),
    );

    // `-q` against a live node halts it.
    let node = Node::start(otp_root, epmd_port, &live, home);
    seen.insert(
        "halt/live-node".into(),
        run(&["-sname", &live, "-c", COOKIE, "-q"]),
    );
    seen.insert(
        "halt/node-is-gone".into(),
        format!("registered={}", node_registered(otp_root, epmd_port, &live)).into(),
    );
    drop(node);

    // `-s` starts a node that is not running, then the call succeeds on it.
    // `erl_call -s` starts `erl` in its own process group, so that group is kept
    // (not killed at client exit) until this probe ends.
    let (start_result, _started_group) = Probe::new(erl_call, otp_root, epmd_port, home)
        .args(&[
            "-sname",
            &started,
            "-c",
            COOKIE,
            "-s",
            "-a",
            "erlang node []",
        ])
        .run_owning_group();
    assert_started("-s", &start_result);
    seen.insert("start/creates-node".into(), start_result);
    let registered = node_registered(otp_root, epmd_port, &started);
    assert!(registered, "-s left no registered node {started}");
    seen.insert(
        "start/node-is-registered".into(),
        format!("registered={registered}").into(),
    );
    // `-q` overrides `-s`: with both, the node is halted, never started.
    let halted = run(&["-sname", &started, "-c", COOKIE, "-s", "-q"]);
    assert_started("-s -q", &halted);
    seen.insert("start/halt-overrides-start".into(), halted);
    wait_deregistered(otp_root, epmd_port, &started);
    seen.insert(
        "start/gone-after-halt".into(),
        format!(
            "registered={}",
            node_registered(otp_root, epmd_port, &started)
        )
        .into(),
    );

    // `-x` runs a named program instead of `erl`. The wrapper records the
    // command line it was handed, which is the observable that matters.
    let log = home.join(format!("wrapper-{tag}.log"));
    let script = home.join(format!("myerl-{tag}.sh"));
    // One argument per line, so argument boundaries survive the capture.
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> {}\necho -- >> {}\nexec {} \"$@\"\n",
            sh_quote(&log),
            sh_quote(&log),
            sh_quote(&otp_root.join("bin").join("erl"))
        ),
    )
    .expect("write the -x wrapper");
    make_executable(&script);
    let (via_start, _script_group) = Probe::new(erl_call, otp_root, epmd_port, home)
        .args(&[
            "-sname",
            &via_script,
            "-c",
            COOKIE,
            "-s",
            "-x",
            &sh_quote(&script),
            "-a",
            "erlang node []",
        ])
        .run_owning_group();
    assert_started("-x", &via_start);
    seen.insert("script/starts-through-x".into(), via_start);
    assert!(
        node_registered(otp_root, epmd_port, &via_script),
        "-s -x left no registered node {via_script}"
    );
    // The wrapper's arguments are normalised: the reply address and the nonce
    // differ per run by construction, and the node name carries the engine tag.
    let logged = std::fs::read_to_string(&log)
        .unwrap_or_else(|e| panic!("the -x wrapper left no record at {}: {e}", log.display()));
    assert!(
        !logged.trim().is_empty(),
        "the -x wrapper was never run for {tag}"
    );
    seen.insert(
        "script/wrapper-command".into(),
        normalise_wrapper(&logged, &via_script, tag).into(),
    );
    seen.insert(
        "script/halt".into(),
        run(&["-sname", &via_script, "-c", COOKIE, "-q"]),
    );
    wait_deregistered(otp_root, epmd_port, &via_script);
    seen.insert(
        "script/gone-after-halt".into(),
        format!(
            "registered={}",
            node_registered(otp_root, epmd_port, &via_script)
        )
        .into(),
    );

    // Each engine has to own the nodes it starts and halts, so the names carry
    // its tag. That is a property of the harness, not of erl_call: fold the tag
    // out of those names, and only those, so the engines' observations compare.
    let names = [&absent, &live, &started, &via_script];
    seen.into_iter()
        .map(|(key, value)| {
            let value = match value {
                Observed::Done(text) => Observed::Done(names.iter().fold(text, |text, name| {
                    text.replace(name.as_str(), &name.replace(tag, "<engine>"))
                })),
                hung => hung,
            };
            (key, value)
        })
        .collect()
}

/// Single-quote a path for the generated `sh` wrapper.
fn sh_quote(path: &Path) -> String {
    let text = path.to_str().expect("utf-8 path");
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Quits a node by name on drop, so a node `erl_call -s` started never outlives
/// the test whatever path left it.
struct QuitOnDrop<'a> {
    erl_call: &'a Path,
    otp_root: &'a Path,
    epmd_port: u16,
    home: &'a Path,
    name: &'a str,
}

impl<'a> QuitOnDrop<'a> {
    fn new(
        erl_call: &'a Path,
        otp_root: &'a Path,
        epmd_port: u16,
        home: &'a Path,
        name: &'a str,
    ) -> Self {
        Self {
            erl_call,
            otp_root,
            epmd_port,
            home,
            name,
        }
    }
}

impl Drop for QuitOnDrop<'_> {
    fn drop(&mut self) {
        let _ = Probe::new(self.erl_call, self.otp_root, self.epmd_port, self.home)
            .args(&["-sname", self.name, "-c", COOKIE, "-q"])
            .run_within(CLEANUP_WALL);
        if !std::thread::panicking() {
            assert!(
                !node_registered(self.otp_root, self.epmd_port, self.name),
                "node {} is still registered after -q",
                self.name
            );
        }
    }
}

/// Reduce a recorded `-x` command line (one argument per line, invocations
/// separated by `--`) to the parts both engines must agree on.
fn normalise_wrapper(logged: &str, node: &str, tag: &str) -> String {
    let mut out = Vec::new();
    let mut lines = logged.lines();
    while let Some(line) = lines.next() {
        if line == "reply" {
            // `-s erl_reply reply ADDR PORT NONCE`: keep the shape, drop the
            // three values that are different on every run.
            out.push("reply".to_owned());
            for _ in 0..3 {
                let value = lines.next();
                assert!(
                    value.is_some_and(|v| v != "--"),
                    "the wrapper's reply marker lacks its address, port and nonce:\n{logged}"
                );
                out.push("<varies>".to_owned());
            }
        } else {
            out.push(line.replace(node, &node.replace(tag, "<engine>")));
        }
    }
    out.join("\n")
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Fail on any probe that had to be killed.
///
/// Two hangs compare equal, so the equality assertion alone would pass while
/// both engines were wedged. This is the check that keeps that from reading as
/// agreement.
fn assert_no_hangs(label: &str, observations: &BTreeMap<String, Observed>) {
    let hung: Vec<&str> = observations
        .iter()
        .filter(|(_, value)| **value == Observed::TimedOut)
        .map(|(key, _)| key.as_str())
        .collect();
    assert!(
        hung.is_empty(),
        "{label} never completed these probes: {hung:?}"
    );
}

/// One `erl_call` invocation.
struct Probe<'a> {
    erl_call: &'a Path,
    otp_root: &'a Path,
    epmd_port: u16,
    home: &'a Path,
    args: Vec<String>,
    stdin: Option<String>,
}

impl<'a> Probe<'a> {
    fn new(erl_call: &'a Path, otp_root: &'a Path, epmd_port: u16, home: &'a Path) -> Self {
        Self {
            erl_call,
            otp_root,
            epmd_port,
            home,
            args: Vec::new(),
            stdin: None,
        }
    }

    fn args(mut self, args: &[&str]) -> Self {
        self.args = args.iter().map(|a| (*a).to_owned()).collect();
        self
    }

    fn stdin(mut self, text: &str) -> Self {
        self.stdin = Some(text.to_owned());
        self
    }

    /// The child command, without its stdin, which the bounded runner owns.
    fn command(&self) -> Command {
        let mut command = Command::new(self.erl_call);
        command
            .args(&self.args)
            .env("HOME", self.home)
            .env("ERL_EPMD_PORT", self.epmd_port.to_string())
            .env("ERL_CRASH_DUMP", "/dev/null")
            // `-s` finds `erl` through PATH, so the pinned installation leads.
            .env("PATH", support::toolchain_path(self.otp_root));
        command
    }

    /// Render stdout, stderr, and the exit status as one comparable string with
    /// the program's own path replaced by `PROG`.
    fn render(&self, status: std::process::ExitStatus, stdout: &str, stderr: &str) -> Observed {
        let program = self.erl_call.display().to_string();
        let clean = |text: &str| text.replace(&program, "PROG");
        let status = match status.code() {
            Some(code) => format!("exit={code}"),
            // `-timeout` kills the process with SIGALRM; the signal number is
            // the observable, and there is no exit code at all.
            None => {
                use std::os::unix::process::ExitStatusExt;
                format!("signal={}", status.signal().unwrap_or(0))
            }
        };
        Observed::Done(format!(
            "{status}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            clean(stdout),
            clean(stderr)
        ))
    }

    /// Run it under the bounded child helper. A hang kills the child's whole
    /// process group; so does a normal exit, which suits every probe except one
    /// that starts a node (see [`Probe::run_owning_group`]).
    fn run(self) -> Observed {
        self.run_within(probe_wall())
    }

    fn run_within(self, wall: Duration) -> Observed {
        let mut command = self.command();
        let run = match &self.stdin {
            Some(text) => {
                let mut child = support::spawn_bounded_with_input(&mut command, text.as_bytes());
                child.close_stdin();
                child.wait(wall)
            }
            None => support::run_bounded(command, wall),
        };
        if run.timed_out {
            return Observed::TimedOut;
        }
        self.render(run.status, &run.stdout, &run.stderr)
    }

    /// Run a probe that starts a node. `erl_call -s` starts `erl` in the client's
    /// process group, so the group must outlive the client: output goes to files
    /// rather than pipes the node would hold open, nothing is killed on exit, and
    /// the returned guard kills the group at teardown. A hang kills it at once.
    fn run_owning_group(self) -> (Observed, OwnedGroup) {
        use std::os::unix::process::CommandExt;
        let mut command = self.command();
        let out = tempfile::NamedTempFile::new_in(self.home).expect("probe stdout file");
        let err = tempfile::NamedTempFile::new_in(self.home).expect("probe stderr file");
        command
            .process_group(0)
            .stdout(Stdio::from(out.reopen().expect("reopen probe stdout")))
            .stderr(Stdio::from(err.reopen().expect("reopen probe stderr")));
        let mut child = command.spawn().expect("spawn erl_call");
        let group = OwnedGroup(child.id());
        let deadline = Instant::now() + probe_wall();
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll erl_call") {
                break status;
            }
            if Instant::now() >= deadline {
                group.kill();
                let _ = child.wait();
                return (Observed::TimedOut, group);
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let read = |file: &tempfile::NamedTempFile| {
            String::from_utf8_lossy(&std::fs::read(file.path()).expect("read probe output"))
                .into_owned()
        };
        let observed = self.render(status, &read(&out), &read(&err));
        (observed, group)
    }
}

/// The process group a node-starting probe leaves behind; killed on drop.
struct OwnedGroup(u32);

impl OwnedGroup {
    fn kill(&self) {
        if let Some(pid) = rustix::process::Pid::from_raw(self.0 as i32) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

impl Drop for OwnedGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

/// A node-starting probe must have succeeded for its lifecycle to mean anything.
fn assert_started(what: &str, observed: &Observed) {
    match observed {
        Observed::Done(text) if text.starts_with("exit=0\n") => {}
        other => panic!("erl_call {what} did not succeed: {other:?}"),
    }
}

/// Wait for EPMD to drop `name`, after a halt that returns before the node is gone.
fn wait_deregistered(otp_root: &Path, epmd_port: u16, name: &str) {
    let deadline = Instant::now() + NODE_SETTLE;
    while node_registered(otp_root, epmd_port, name) {
        assert!(
            Instant::now() < deadline,
            "node {name} is still registered after a halt"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A running OTP node, halted when it leaves scope.
struct Node {
    name: String,
    child: std::process::Child,
}

impl Node {
    // The started child is owned by the returned `Node`, whose `Drop` kills and
    // reaps it; the one path that does not return a `Node` reaps before it
    // panics. Clippy cannot follow ownership into `Drop`, so the lint is
    // silenced rather than satisfied by an extra wait.
    #[allow(clippy::zombie_processes)]
    fn start(otp_root: &Path, epmd_port: u16, name: &str, home: &Path) -> Self {
        let mut child = Command::new(support::tool_bin(otp_root, "erl"))
            .args(["-sname", name, "-setcookie", COOKIE, "-noinput"])
            .env("HOME", home)
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .env("PATH", support::toolchain_path(otp_root))
            // `-m` makes the node write and compile the uploaded module in its
            // own working directory. Keep that inside the probe area rather
            // than wherever the test runner happens to have been started.
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the target OTP node");

        let deadline = Instant::now() + NODE_SETTLE;
        while Instant::now() < deadline {
            if epmd_names_if_up(otp_root, epmd_port)
                .is_ok_and(|names| names_list_node(&names, name))
            {
                return Self {
                    name: name.to_owned(),
                    child,
                };
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let _ = child.kill();
        let _ = child.wait();
        panic!("target node {name} never registered with EPMD");
    }

    /// The distribution port EPMD holds for this node, which `-address` needs.
    fn dist_port(&self, otp_root: &Path, epmd_port: u16) -> u16 {
        for line in epmd_names(otp_root, epmd_port).lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if let ["name", name, "at", "port", port] = fields.as_slice()
                && *name == self.name
            {
                return port.parse().expect("EPMD reported a numeric port");
            }
        }
        panic!("EPMD does not list a port for {}", self.name);
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Whether EPMD currently lists `name`. An EPMD that cannot be queried is a
/// harness failure, not an absent node.
fn node_registered(otp_root: &Path, epmd_port: u16, name: &str) -> bool {
    names_list_node(&epmd_names(otp_root, epmd_port), name)
}

fn names_list_node(names: &str, name: &str) -> bool {
    names
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(name))
}

/// `epmd -names`; panics when EPMD cannot be asked.
fn epmd_names(otp_root: &Path, epmd_port: u16) -> String {
    epmd_names_if_up(otp_root, epmd_port).unwrap_or_else(|e| panic!("cannot query EPMD: {e}"))
}

/// `epmd -names`, or why it could not be read (EPMD not started yet, for one).
fn epmd_names_if_up(otp_root: &Path, epmd_port: u16) -> Result<String, String> {
    let out = Command::new(support::tool_bin(otp_root, "epmd"))
        .args(["-port", &epmd_port.to_string(), "-names"])
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .output()
        .map_err(|e| format!("spawn epmd: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "epmd -names {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

/// The pinned OTP's own `erl_call`, which lives under `erl_interface`'s
/// versioned application directory rather than in `bin`.
fn otp_erl_call(otp_root: &Path) -> PathBuf {
    let lib = otp_root.join("lib");
    let mut candidates: Vec<PathBuf> = std::fs::read_dir(&lib)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", lib.display()))
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("erl_interface-"))
        })
        .map(|path| path.join("bin").join("erl_call"))
        .filter(|path| path.is_file())
        .collect();
    candidates.sort();
    candidates.pop().unwrap_or_else(|| {
        panic!(
            "the pinned OTP at {} ships no erl_interface-*/bin/erl_call",
            otp_root.display()
        )
    })
}

/// A directory holding an `erl_call` entry that runs DREAM.
fn dream_entry(work: &Path) -> PathBuf {
    let dir = work.join("dream-bin");
    std::fs::create_dir_all(&dir).expect("create the DREAM entry directory");
    let entry = dir.join("erl_call");
    std::os::unix::fs::symlink(support::dream_bin(), &entry)
        .expect("create the DREAM erl_call entry");
    entry
}

/// Write the shared cookie into a probe HOME, with the permissions OTP demands.
fn write_cookie(home: &Path) {
    let path = home.join(".erlang.cookie");
    std::fs::write(&path, COOKIE).expect("write the probe cookie");
    set_mode(&path, 0o600);
}

fn make_executable(path: &Path) {
    set_mode(path, 0o755);
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .unwrap_or_else(|e| panic!("cannot chmod {}: {e}", path.display()));
}

/// This host's short name: the default host a `-sname` target expands to.
///
/// Asked of the pinned OTP rather than computed here, so the value is exactly
/// the one the target node registered under.
fn short_hostname(otp_root: &Path) -> String {
    let output = Command::new(support::tool_bin(otp_root, "erl"))
        .args([
            "-noshell",
            "-eval",
            "io:format(\"~s\",[element(2,inet:gethostname())]),halt().",
        ])
        .output()
        .expect("ask OTP for the short hostname");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

#[test]
fn wrapper_normalisation_keeps_argument_boundaries() {
    let logged = "-sname\ndreamecxotp\n-s\nerl_reply\nreply\n127.0.0.1\n4000\nnonce\n--\n";
    assert_eq!(
        normalise_wrapper(logged, "dreamecxotp", "otp"),
        "-sname\ndreamecx<engine>\n-s\nerl_reply\nreply\n<varies>\n<varies>\n<varies>\n--"
    );
}

#[test]
#[should_panic(expected = "lacks its address, port and nonce")]
fn wrapper_normalisation_rejects_a_truncated_reply_marker() {
    normalise_wrapper("reply\n127.0.0.1\n--\n", "n", "t");
}

#[test]
fn a_hang_is_not_output_that_mentions_timeouts() {
    let echoed = BTreeMap::from([("k".to_owned(), Observed::Done("TIMEOUT".into()))]);
    assert_no_hangs("echo", &echoed);
}

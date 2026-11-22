//! Differential: the standalone `erl_call` interface against pinned OTP 29.
//!
//! ## What this lane pins
//!
//! `erl_call` is the shell's way into a running node: it joins the cluster as a
//! hidden node, runs one `rpc:call`, prints the reply, and exits. Scripts read
//! all three of its channels, so all three are compared here against the pinned
//! `erl_interface` binary -- stdout, stderr, and the exit status -- for every
//! command form. OTP is the oracle (ADR 0008).
//!
//! Both engines are driven against the **same running node**, so a difference
//! is a difference in `erl_call` and not in the peer.
//!
//! The forms covered are the whole documented flag set:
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
//! rewritten -- the diagnostics, the rendered terms, and the statuses are
//! compared byte for byte.
//!
//! A probe that hangs is recorded as `TIMEOUT` rather than being allowed to
//! wedge the run, so a hang shows up as an ordinary difference.

#[allow(unused_imports)]
use crate::support;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The shared cookie for every node and client in this file.
const COOKIE: &str = "dreamerlcalldiffcookie";

/// How long any one `erl_call` invocation may take before it is killed and
/// recorded as a hang.
const PROBE_TIMEOUT: Duration = Duration::from_secs(45);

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

    let dream_erl_call = dream_entry(&work);
    let node = Node::start(&otp_root, "dreamecdiff", &home);
    let port = node.dist_port(&otp_root);

    let otp = probe_matrix(&otp_erl_call, &otp_root, &home, &node.name, port, "otpmod");
    let dream = probe_matrix(
        &dream_erl_call,
        &otp_root,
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
    home: &Path,
    node: &str,
    port: u16,
    module: &str,
) -> BTreeMap<String, String> {
    let mut seen = BTreeMap::new();
    let run = |args: &[&str]| Probe::new(erl_call, otp_root, home).args(args).run();
    let run_stdin = |args: &[&str], stdin: &str| {
        Probe::new(erl_call, otp_root, home)
            .args(args)
            .stdin(stdin)
            .run()
    };

    let target = ["-sname", node, "-c", COOKIE];
    let with = |extra: &[&str]| -> Vec<String> {
        target
            .iter()
            .chain(extra.iter())
            .map(|s| (*s).to_owned())
            .collect()
    };
    let run_with = |extra: &[&str]| {
        let owned = with(extra);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        Probe::new(erl_call, otp_root, home).args(&refs).run()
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

    // --- applying functions ----------------------------------------------
    seen.insert("apply/node".into(), run_with(&["-a", "erlang node []"]));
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
        run_with(&["-h", "dreamecclient", "-a", "erlang node []"]),
    );
    seen.insert(
        "client/random-name".into(),
        run_with(&["-r", "-a", "erlang node []"]),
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
    seen.insert(
        "client/cookie-from-home".into(),
        run(&["-sname", node, "-a", "erlang node []"]),
    );

    // --- long names -------------------------------------------------------
    let host = short_hostname(otp_root);
    let long_target = format!("{node}@{host}");
    seen.insert(
        "target/dash-n".into(),
        run(&["-n", &long_target, "-c", COOKIE, "-a", "erlang node []"]),
    );
    seen.insert(
        "target/dash-name".into(),
        run(&["-name", &long_target, "-c", COOKIE, "-a", "erlang node []"]),
    );
    seen.insert(
        "target/sname-with-host".into(),
        run(&["-sname", &long_target, "-c", COOKIE, "-a", "erlang node []"]),
    );

    // --- -address ---------------------------------------------------------
    let port_text = port.to_string();
    let host_port = format!("{host}:{port}");
    seen.insert(
        "address/port-only".into(),
        run(&["-address", &port_text, "-c", COOKIE, "-a", "erlang node []"]),
    );
    seen.insert(
        "address/host-and-port".into(),
        run(&["-address", &host_port, "-c", COOKIE, "-a", "erlang node []"]),
    );
    seen.insert(
        "address/verbose".into(),
        run(&[
            "-address",
            &port_text,
            "-c",
            COOKIE,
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
        let owned = with(extra);
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        Probe::new(erl_call, otp_root, home)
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
    let upload_args: Vec<&str> = target.iter().copied().chain(["-m"]).collect();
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
    let dream_erl_call = dream_entry(&work);

    let otp = probe_lifecycle(&otp_erl_call, &otp_root, &home, "otp");
    let dream = probe_lifecycle(&dream_erl_call, &otp_root, &home, "drm");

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
    home: &Path,
    tag: &str,
) -> BTreeMap<String, String> {
    let mut seen = BTreeMap::new();
    let run = |args: &[&str]| Probe::new(erl_call, otp_root, home).args(args).run();

    // `-q` against a node that was never there is a success: the node is gone,
    // which is what was asked for.
    let absent = format!("dreamecq{tag}absent");
    seen.insert(
        "halt/absent-node".into(),
        run(&["-sname", &absent, "-c", COOKIE, "-q"]),
    );

    // `-q` against a live node halts it.
    let live = format!("dreamecq{tag}live");
    let node = Node::start(otp_root, &live, home);
    seen.insert(
        "halt/live-node".into(),
        run(&["-sname", &live, "-c", COOKIE, "-q"]),
    );
    seen.insert(
        "halt/node-is-gone".into(),
        format!("registered={}", node_registered(otp_root, &live)),
    );
    drop(node);

    // `-s` starts a node that is not running, then the call succeeds on it.
    let started = format!("dreamecs{tag}start");
    seen.insert(
        "start/creates-node".into(),
        run(&[
            "-sname",
            &started,
            "-c",
            COOKIE,
            "-s",
            "-a",
            "erlang node []",
        ]),
    );
    seen.insert(
        "start/node-is-registered".into(),
        format!("registered={}", node_registered(otp_root, &started)),
    );
    // `-q` overrides `-s`: with both, the node is halted, never started.
    seen.insert(
        "start/halt-overrides-start".into(),
        run(&["-sname", &started, "-c", COOKIE, "-s", "-q"]),
    );
    seen.insert(
        "start/gone-after-halt".into(),
        format!("registered={}", node_registered(otp_root, &started)),
    );

    // `-x` runs a named program instead of `erl`. The wrapper records the
    // command line it was handed, which is the observable that matters.
    let log = home.join(format!("wrapper-{tag}.log"));
    let script = home.join(format!("myerl-{tag}.sh"));
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$@\" >> {}\nexec {} \"$@\"\n",
            log.display(),
            otp_root.join("bin").join("erl").display()
        ),
    )
    .expect("write the -x wrapper");
    make_executable(&script);
    let via_script = format!("dreamecx{tag}");
    seen.insert(
        "script/starts-through-x".into(),
        run(&[
            "-sname",
            &via_script,
            "-c",
            COOKIE,
            "-s",
            "-x",
            script.to_str().expect("utf-8 path"),
            "-a",
            "erlang node []",
        ]),
    );
    // The wrapper's arguments are normalised: the reply address and the nonce
    // differ per run by construction, and the node name carries the engine tag.
    let logged = std::fs::read_to_string(&log).unwrap_or_default();
    seen.insert(
        "script/wrapper-command".into(),
        normalise_wrapper(&logged, tag),
    );
    let _ = run(&["-sname", &via_script, "-c", COOKIE, "-q"]);

    // Each engine has to own the nodes it starts and halts, so the names carry
    // its tag. That is a property of the harness, not of erl_call: fold the tag
    // out so the two engines' observations are comparable.
    seen.into_iter()
        .map(|(key, value)| (key, value.replace(tag, "<engine>")))
        .collect()
}

/// Reduce a recorded `-x` command line to the parts both engines must agree on.
fn normalise_wrapper(logged: &str, tag: &str) -> String {
    let mut out = Vec::new();
    for line in logged.lines() {
        let mut fields: Vec<String> = Vec::new();
        let mut tokens = line.split_whitespace().peekable();
        while let Some(token) = tokens.next() {
            match token {
                // `-s erl_reply reply ADDR PORT NONCE`: keep the shape, drop
                // the three values that are different on every run.
                "reply" => {
                    fields.push("reply".into());
                    for _ in 0..3 {
                        if tokens.next().is_some() {
                            fields.push("<varies>".into());
                        }
                    }
                }
                other if other.contains(tag) => fields.push("<node>".into()),
                other => fields.push(other.to_owned()),
            }
        }
        out.push(fields.join(" "));
    }
    out.join("\n")
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Fail on any probe that had to be killed.
///
/// A hang records as `TIMEOUT`, and two hangs compare equal -- so the equality
/// assertion alone would pass while both engines were wedged. This is the check
/// that keeps that from reading as agreement.
fn assert_no_hangs(label: &str, observations: &BTreeMap<String, String>) {
    let hung: Vec<&str> = observations
        .iter()
        .filter(|(_, value)| value.contains("TIMEOUT"))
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
    home: &'a Path,
    args: Vec<String>,
    stdin: Option<String>,
}

impl<'a> Probe<'a> {
    fn new(erl_call: &'a Path, otp_root: &'a Path, home: &'a Path) -> Self {
        Self {
            erl_call,
            otp_root,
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

    /// Run it and render stdout, stderr, and the exit status as one comparable
    /// string with the program's own path replaced by `PROG`.
    fn run(self) -> String {
        let mut command = Command::new(self.erl_call);
        command
            .args(&self.args)
            .env("HOME", self.home)
            // `-s` finds `erl` through PATH, so the pinned installation leads.
            .env("PATH", support::toolchain_path(self.otp_root))
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command.spawn().expect("spawn erl_call");
        if let Some(text) = &self.stdin {
            let mut pipe = child.stdin.take().expect("stdin was requested");
            pipe.write_all(text.as_bytes()).expect("write probe stdin");
            drop(pipe);
        }

        let deadline = Instant::now() + PROBE_TIMEOUT;
        loop {
            match child.try_wait().expect("poll erl_call") {
                Some(_) => break,
                None if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return "TIMEOUT".to_owned();
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        let output = child.wait_with_output().expect("collect erl_call output");

        let program = self.erl_call.display().to_string();
        let clean = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace(&program, "PROG");
        let status = match output.status.code() {
            Some(code) => format!("exit={code}"),
            // `-timeout` kills the process with SIGALRM; the signal number is
            // the observable, and there is no exit code at all.
            None => {
                use std::os::unix::process::ExitStatusExt;
                format!("signal={}", output.status.signal().unwrap_or(0))
            }
        };
        format!(
            "{status}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            clean(&output.stdout),
            clean(&output.stderr)
        )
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
    fn start(otp_root: &Path, name: &str, home: &Path) -> Self {
        let mut child = Command::new(support::tool_bin(otp_root, "erl"))
            .args(["-sname", name, "-setcookie", COOKIE, "-noinput"])
            .env("HOME", home)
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
            if node_registered(otp_root, name) {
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
    fn dist_port(&self, otp_root: &Path) -> u16 {
        for line in epmd_names(otp_root).lines() {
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

/// Whether EPMD currently lists `name`.
fn node_registered(otp_root: &Path, name: &str) -> bool {
    epmd_names(otp_root)
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(name))
}

/// `epmd -names`, or an empty string when EPMD is not answering.
fn epmd_names(otp_root: &Path) -> String {
    Command::new(support::tool_bin(otp_root, "epmd"))
        .arg("-names")
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default()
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

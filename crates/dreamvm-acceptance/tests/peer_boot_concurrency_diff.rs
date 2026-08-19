//! Default-dist `peer:start_link/1` boot-concurrency (peer gap #2).
//!
//! A `dreamvm` node must be able to start a DEFAULT-DISTRIBUTION peer child --
//! `peer:start_link(#{name => ..., host => ..., args => ["-setcookie", C]})` --
//! and have that child connect BACK to the origin over Erlang distribution.
//!
//! # The bug this guards (boot sequencing)
//!
//! A default-dist peer child (no `connection` option) re-execs the `dreamvm`
//! binary with `-user peer -origin <Base64OriginPid> -detached`. The child's
//! `peer:start/0` runs as the `user` process and, in its dist branch, makes a
//! SYNCHRONOUS `gen_server:call(OriginProcess, {starting, node()})` whose reply
//! must arrive over the child's dist receive loop (and which itself triggers the
//! auto-connect dial back to the origin).
//!
//! Before the fix, the daemon ran the `-user peer` process to completion
//! SYNCHRONOUSLY (`start_custom_user_process`), BEFORE the dist listener bound
//! and BEFORE the serve loop (`run_until_signal`) that drives the dist receive
//! loop + drains BEAM-triggered connect requests started. So the child's
//! `gen_server:call` could never complete -- nothing dialled the origin and no
//! reply was ever received -- and it deadlocked until peer's `wait_boot`
//! deadline, surfacing on the origin as `peer:start_link(...) -> {'EXIT',
//! timeout}`. The fix runs the `-user peer` process CONCURRENTLY with the dist
//! serve loop on the distributed path.
//!
//! # What this proves (when green)
//!
//! One `dreamvm` daemon (the origin) runs a test-compiled driver that calls
//! `peer:start_link/1` for a default-dist child and reports whether the child
//! connected back: the call returns `{ok, Pid, Node}` and the origin's
//! `erlang:nodes()` then lists the child node. This is what OTP 29.0.5 does for
//! the same call (`{ok, Pid, Node}`, child a real connected node).
//!
//! # Self-skip convention
//!
//! Same as the other ClusterLab differentials: self-skips green when the mise
//! OTP toolchain or the `dreamvm` binary is absent, or when the origin daemon
//! never answers `cluster ping` (a sandboxed-loopback box where dist cannot
//! form). A timeout / wrong result on a box where dist DOES form fails loud.
//!
//! Run single-threaded (binds dist sockets + a shared embedded EPMD):
//!   cargo test -p dreamvm-acceptance --test peer_boot_concurrency_diff \
//!       -- --test-threads=1

mod harness;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use harness::cluster_lab::{COOKIE, ClusterLab, NodeSpec, compile_fixture};

/// The driver module run ON the origin node. `run/0` starts a default-dist peer
/// child, holds the `peer:start_link` link in a SEPARATE long-lived process (so
/// the child survives this short-lived rpc process exiting), and returns a flat,
/// timing-free string describing the outcome:
///
///   "started=<childnode>|connected=true"   -- the success path (child up + meshed)
///   "started=none|connected=false|reason=<...>"  -- start_link failed/timed out
fn driver_source() -> String {
    // The cookie is baked into the source as a quoted string literal so the peer
    // child's `-setcookie` argv entry is a proper string (not an atom that would
    // arrive via `cluster rpc --arg` parsing).
    format!(
        r#"-module(peer_boot_drv).
-export([run/0]).

run() ->
    %% The mechanism `peer` re-execs through, checked on the ORIGIN before any
    %% child exists. `peer:exec/1` calls `os:find_executable(progname)` and
    %% falls back to `default_erts()` on `false`; that fallback is what starts
    %% the wrong emulator. Reported separately so a regression here names its
    %% own cause instead of surfacing as a generic child-boot timeout.
    ExecResolves = case init:get_argument(progname) of
                       {{ok, [[EP]]}} -> os:find_executable(EP) =/= false;
                       _ -> false
                   end,
    Parent = self(),
    _Holder = spawn(fun() -> hold(Parent) end),
    receive
        {{peer_started, Node}} ->
            Connected = lists:member(Node, nodes()),
            %% Which EMULATOR is the child? `peer` re-execs whatever
            %% `os:find_executable(progname)` resolves to, so this is the
            %% observable that says whether the child is DREAM or OTP.
            ChildProg = case rpc:call(Node, init, get_argument, [progname]) of
                            {{ok, [[CP]]}} -> CP;
                            Other -> lists:flatten(io_lib:format("~0p", [Other]))
                        end,
            SelfProg = case init:get_argument(progname) of
                           {{ok, [[SP]]}} -> SP;
                           _ -> "unknown"
                       end,
            "started=" ++ atom_to_list(Node) ++
                "|connected=" ++ atom_to_list(Connected) ++
                "|childprog=" ++ ChildProg ++
                "|selfprog=" ++ SelfProg ++
                "|execresolves=" ++ atom_to_list(ExecResolves);
        {{peer_failed, Reason}} ->
            "started=none|connected=false|execresolves=" ++
                atom_to_list(ExecResolves) ++ "|reason=" ++
                lists:flatten(io_lib:format("~0p", [Reason]))
    after 25000 ->
        "started=none|connected=false|execresolves=" ++
            atom_to_list(ExecResolves) ++ "|reason=no_reply"
    end.

hold(Parent) ->
    try peer:start_link(#{{name => peerchild,
                          host => "127.0.0.1",
                          args => ["-setcookie", "{cookie}"]}}) of
        {{ok, _Pid, Node}} ->
            Parent ! {{peer_started, Node}},
            receive _ -> ok end;
        Other ->
            Parent ! {{peer_failed, Other}}
    catch
        Class:Err -> Parent ! {{peer_failed, {{Class, Err}}}}
    end.
"#,
        cookie = COOKIE
    )
}

/// Decode a `cluster rpc`-rendered charlist (a `List` of `SmallInteger`s) back
/// to its string. The driver's `run/0` returns an Erlang string (charlist); the
/// `cluster rpc` verb prints the reply with the `erly_etf::Term` Debug
/// formatter, so a charlist renders as `List { elements: [SmallInteger(NN), ...
/// }`. Pull the integers and map to chars. (Same shape as the rpc/erpc surface
/// differential's decoder.)
fn decode_charlist(rendered: &str) -> Option<String> {
    if !rendered.contains("List {") {
        return None;
    }
    let mut out = String::new();
    let mut found = false;
    for cap in rendered.split("SmallInteger(").skip(1) {
        if let Some(end) = cap.find(')')
            && let Ok(n) = cap[..end].parse::<u32>()
            && let Some(c) = char::from_u32(n)
        {
            out.push(c);
            found = true;
        }
    }
    found.then_some(out)
}

#[test]
fn default_dist_peer_start_link_child_connects_back() {
    let origin = "peerorigin@127.0.0.1";

    // Materialise + compile the driver into a per-test ebin.
    let workdir = std::env::temp_dir().join(format!("peer_boot_drv_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&workdir);
    let src = workdir.join("peer_boot_drv.erl");
    if std::fs::write(&src, driver_source()).is_err() {
        eprintln!("SKIP peer_boot_concurrency_diff: could not write the driver source.");
        return;
    }
    let ebin = workdir.join("ebin");
    let Some(ebin) = compile_fixture(&src, &ebin) else {
        return; // compile_fixture printed the skip reason (no mise erlc).
    };
    let extra: Vec<PathBuf> = vec![ebin];

    // One origin daemon. `export_epmd_env` so the re-execed peer child inherits
    // the cluster's ephemeral shared EPMD (otherwise it defaults to 4369 and
    // never finds the origin).
    let Some(lab) =
        ClusterLab::boot(&[NodeSpec::dream(origin).extra_ebins(extra).export_epmd_env()])
    else {
        return; // boot() printed the skip reason.
    };

    // Wait for the origin to answer `cluster ping`.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut up = false;
    while Instant::now() < deadline {
        up = lab.ping(origin);
        if up {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if !up {
        eprintln!(
            "SKIP peer_boot_concurrency_diff: origin daemon never answered \
             `cluster ping` (cluster did not come up -- likely a sandboxed-loopback \
             environment)."
        );
        return;
    }

    // Drive the origin: call peer:start_link/1 for a default-dist child and
    // report whether it connected back. The driver's own receive bounds this; a
    // pre-fix daemon deadlocks the child's `gen_server:call`, peer's `wait_boot`
    // fires, `start_link` exits `timeout`, and the driver reports
    // `started=none`.
    let rendered = lab
        .rpc(origin, "peer_boot_drv", "run", &[])
        .expect("cluster rpc peer_boot_drv:run/0 on the origin must answer");
    // The driver returns an Erlang string; `cluster rpc` prints it as a charlist
    // (a `List` of `SmallInteger`s). Decode back to the flat token string.
    let outcome = decode_charlist(&rendered).unwrap_or(rendered.clone());

    println!("peer_boot_concurrency_diff: origin reported {outcome:?}");

    // Checked BEFORE the start assertion, because it is the upstream cause: if
    // `os:find_executable(progname)` fails on the origin, `peer:exec/1` falls
    // back to `default_erts()` and re-execs some other emulator (or none at
    // all). Asserting it here makes that regression name itself instead of
    // arriving as an opaque child-boot timeout.
    assert_eq!(
        field(&outcome, "execresolves"),
        "true",
        "`os:find_executable(init:get_argument(progname))` must resolve on the \
         origin, or `peer` re-execs the wrong emulator; origin reported \
         {outcome:?}"
    );

    assert!(
        outcome.contains("started=peerchild@127.0.0.1"),
        "default-dist peer:start_link/1 must return {{ok, Pid, Node}} with the \
         child node; origin reported {outcome:?} (pre-fix: the child's \
         gen_server:call deadlocks and start_link exits timeout)"
    );
    assert!(
        outcome.contains("connected=true"),
        "after peer:start_link/1, the origin's erlang:nodes() must list the peer \
         child (it connected back over dist); origin reported {outcome:?}"
    );

    // The child must be a DREAM emulator, not OTP's.
    //
    // This assertion exists because the test spent a long time proving the
    // wrong thing. `peer` re-execs whatever `os:find_executable(progname)`
    // resolves to; DREAM reported a progname that did not resolve, so
    // `peer:exec/1` fell through to `default_erts()` and started OTP's own
    // `beam.smp`. The suite was green-by-construction on the parts that did
    // pass, because a test written to prove DREAM's peer support was proving
    // OTP's. Comparing the child's progname to the ORIGIN's is the direct
    // observable and survives renaming the binary, where hardcoding "dreamvm"
    // would not.
    let child_prog = field(&outcome, "childprog");
    let self_prog = field(&outcome, "selfprog");
    assert_eq!(
        child_prog, self_prog,
        "the peer child must re-exec the SAME emulator as its origin; origin \
         reported {outcome:?}. A child progname of \"erl\" means \
         `os:find_executable(progname)` failed on the origin and `peer:exec/1` \
         fell back to `default_erts()`, so this test is exercising OTP's peer \
         support rather than DREAM's."
    );
}

/// Pull one `key=value` field out of the driver's flat `|`-separated report.
fn field<'a>(outcome: &'a str, key: &str) -> &'a str {
    outcome
        .split('|')
        .find_map(|part| part.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("driver report {outcome:?} has no {key}= field"))
}

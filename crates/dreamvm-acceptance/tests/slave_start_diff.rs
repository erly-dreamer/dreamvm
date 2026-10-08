//! Differential: a node made distributed at RUNTIME can start a `slave` node
//! and call it, through both emulator-selection paths `slave` offers.
//!
//! # The gap this closes
//!
//! `slave:start/3,5` decides how to qualify the host part by asking
//! `net_kernel:longnames/0` (`lib/stdlib/src/slave.erl`, `start/5`):
//!
//! ```erlang
//! Host = case net_kernel:longnames() of
//!            true    -> dns(Host0);
//!            false   -> strip_host_name(to_list(Host0));
//!            ignored -> exit(not_alive)
//!        end,
//! ```
//!
//! DREAM answered `net_kernel:longnames/0` from the BOOT command line only, so
//! a node that became distributed through `net_kernel:start/1,2` rather than
//! through `-name`/`-sname` reported `ignored` while `erlang:is_alive/0` was
//! already `true`. `slave:start/5` then took the `ignored` arm and exited
//! `not_alive` in about a millisecond.
//!
//! That exit is not contained. `test_server_node:do_start_node_slave/6`
//! (`lib/common_test/src/test_server_node.erl`) calls `slave:start/5` with no
//! catch, and `test_server_ctrl` calls `test_server_node:start_node/5` INLINE
//! from its `handle_call({start_node, ...}, ...)` clause
//! (`lib/common_test/src/test_server_ctrl.erl`). The exit therefore kills
//! `test_server_ctrl` and takes the whole Common Test run down at the first
//! case that starts a node the legacy way, which is why five upstream kernel
//! suites recorded a single `init_per_suite` verdict and nothing after it.
//!
//! # Which emulator the child is, and how it got there
//!
//! `slave` reaches the emulator two different ways, and this file covers both
//! because they exercise different DREAM machinery:
//!
//!   * `slave:start/5` takes the program name as its last argument. Passing
//!     `"erl"` sends both engines through the `erl` BASENAME, and DREAM puts its
//!     own `erl` compat entry first on the VM `PATH`, so the DREAM half spawns a
//!     DREAM child, not the pinned `erl`. (Sampled directly: the child's
//!     `/proc/<pid>/exe` is the DREAM binary and its
//!     `erlang:system_info(system_version)` reports `DREAM`, while the OTP half's
//!     is `beam.smp` reporting `Erlang/OTP`.) The comparison is therefore between
//!     two engines each running their own child, which is what makes the `SAMEVM`
//!     field below meaningful rather than tautological.
//!
//!   * `slave:start/3` takes no program name and calls `progname()`, i.e.
//!     `init:get_argument(progname)`, which `mk_cmd/5` runs through `sh`. That is
//!     the same re-exec contract `peer:exec/1` uses, and it needs two things
//!     from DREAM: the reported progname must RESOLVE on `PATH`, and the
//!     launcher must boot an emulator when re-executed under its own name with
//!     bare emulator flags. Both were once false, and the second stayed false
//!     after the first was fixed because the self-exec gate was keyed to
//!     `peer`'s `-user peer` marker, which `slave:mk_cmd/5` does not emit.
//!
//! `ct_slave:get_cmd/2` (`lib/common_test/src/ct_slave.erl`) is deliberately not
//! covered here: it hardcodes the literal `"erl "` rather than reading progname,
//! so it arrives through the same basename path as `slave:start/5`.
//!
//! # What this proves (when green)
//!
//! From inside a node that started NON-distributed and then called
//! `net_kernel:start([Name, shortnames])`:
//!
//!   * `net_kernel:longnames/0` reports `false` (the name domain actually in
//!     force), not `ignored`;
//!   * `os:find_executable(progname)` resolves on the origin;
//!   * `slave:start/3,5` returns `{ok, Node}`;
//!   * the child is the SAME emulator as the origin; and
//!   * `rpc:call(Node, erlang, node, [])` answers with that node's own name,
//!     so the child booted, connected back to the master, and serves calls.
//!
//! DREAM's values must equal the pinned OTP's values.
//!
//! # Self-skip convention
//!
//! The ORACLE gate runs first: if the pinned OTP cannot itself start a `slave`
//! node in this environment (no loopback distribution, no spawnable child), the
//! test skips rather than reporting a DREAM defect. Once the oracle is green a
//! DREAM divergence is a real bug and fails.
//!
//! Run single-threaded (binds dist sockets and a private epmd):
//!   cargo test -p dreamvm-acceptance --test slave_start_diff -- --test-threads=1

mod harness;

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use harness::{EpmdGuard, otp_executable, require_otp, run_command_with_input};

/// Locate the `dreamvm` binary: `DREAM_CLI_BIN`, then this test's own profile
/// directory, then the sibling profile.
fn dream_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("DREAM_CLI_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let profile_dir = exe.parent()?.parent()?; // <target>/<profile>/deps/<test> -> <profile>
    for name in ["dreamvm", "dreamvm-cli"] {
        let here = profile_dir.join(name);
        if here.is_file() {
            return Some(here);
        }
    }
    let target = profile_dir.parent()?;
    for profile in ["release", "debug"] {
        for name in ["dreamvm", "dreamvm-cli"] {
            let candidate = target.join(profile).join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// The probe run through `-eval` on a node that boots WITHOUT `-name`/`-sname`.
///
/// The sequence is the corpus harness's own: bring distribution up at runtime
/// with `net_kernel:start([Name, shortnames])`, then take the legacy path.
/// `start_call` is the `slave:start/N` expression under test, so the two arities
/// share one probe and differ only in how the emulator is selected.
///
/// The cookie is passed through `Args`, which `slave:mk_cmd/5` appends to the
/// child's command line. Without it the child would fall back to
/// `$HOME/.erlang.cookie` and be rejected by a master using a test cookie.
///
/// `SAMEVM` compares the child's emulator IDENTITY to the origin's: the first
/// token of `erlang:system_info(system_version)`, which is `Erlang/OTP` for
/// C BEAM and `DREAM` here. Only the first token, so the field survives version
/// bumps and per-node scheduler counts, and comparing against the ORIGIN rather
/// than a hardcoded name means renaming the binary cannot make it pass wrongly.
///
/// `EXECRESOLVES` reports `os:find_executable(progname)` on the ORIGIN, before
/// any child exists. It is the upstream cause of a `slave:start/3` failure, and
/// reporting it separately keeps that regression from arriving as an opaque
/// child-boot timeout.
fn probe_expr(master: &str, start_call: &str) -> String {
    format!(
        "{{ok,_}} = net_kernel:start(['{master}', shortnames]), \
         L = net_kernel:longnames(), \
         {{ok,H}} = inet:gethostname(), \
         X = case init:get_argument(progname) of \
                 {{ok,[[P]]}} -> os:find_executable(P) =/= false; \
                 _ -> false \
             end, \
         S = (catch {start_call}), \
         R = case S of {{ok,N}} -> rpc:call(N, erlang, node, []); _ -> no_node end, \
         V = case S of \
                 {{ok,N1}} -> \
                     case rpc:call(N1, erlang, system_info, [system_version]) of \
                         Str when is_list(Str) -> lists:flatten(Str); \
                         Bad -> lists:flatten(io_lib:format(\"~0p\", [Bad])) \
                     end; \
                 _ -> \"no_child\" \
             end, \
         Id = fun(Text) -> case string:lexemes(Text, \" \") of [T|_] -> T; [] -> \"none\" end end, \
         Same = Id(V) =:= Id(lists:flatten(erlang:system_info(system_version))), \
         io:format(\"SLAVE_START_RESULT=~0p~n\", [S]), \
         io:format(\"LONGNAMES=~p SLAVE_OK=~p SAMEVM=~p EXECRESOLVES=~p RPC=~p~n\", \
                   [L, element(1, S) =:= ok, Same, X, R]), \
         case S of {{ok,N2}} -> catch slave:stop(N2); _ -> ok end, \
         halt(0)."
    )
}

/// The `slave:start/5` call: the emulator is named explicitly, so both engines
/// resolve it through the `erl` basename on their own `PATH`.
fn start_5(slave: &str, cookie: &str) -> String {
    format!("slave:start(H, '{slave}', \"-setcookie {cookie}\", no_link, \"erl\")")
}

/// The `slave:start/3` call: no emulator argument, so `slave` re-execs whatever
/// `init:get_argument(progname)` names.
fn start_3(slave: &str, cookie: &str) -> String {
    format!("slave:start(H, '{slave}', \"-setcookie {cookie}\")")
}

/// Extract the single marker line the probe prints.
fn marker(output: &str) -> Option<&str> {
    output.lines().find(|line| line.starts_with("LONGNAMES="))
}

/// Pull one `key=value` field out of the marker's space-separated report.
fn field<'a>(marker_line: &'a str, key: &str) -> &'a str {
    marker_line
        .split(' ')
        .find_map(|part| part.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("marker {marker_line:?} has no {key}= field"))
}

/// The host part of a printed node atom such as `name@host` or `'name@host'`.
fn host_of(node_atom: &str) -> String {
    node_atom
        .trim_matches('\'')
        .rsplit_once('@')
        .map(|(_, host)| host.to_owned())
        .unwrap_or_default()
}

/// Run one arity's probe on both engines and compare.
///
/// `tag` distinguishes the two cases' node names, because epmd is
/// process-global and both tests can share one process id.
fn run_slave_differential(context: &str, tag: &str, start_call: fn(&str, &str) -> String) {
    let Some(otp) = require_otp(context) else {
        return;
    };
    let Some(dream) = dream_bin() else {
        eprintln!("SKIP {context}: dreamvm binary not found");
        return;
    };
    let erl = otp_executable(&otp, "erl");
    let erl_dir = erl.parent().map(std::path::Path::to_path_buf);
    let Some(erl_dir) = erl_dir else {
        eprintln!("SKIP {context}: cannot resolve the pinned OTP bin directory");
        return;
    };

    let Some(epmd_guard) = EpmdGuard::start() else {
        eprintln!("SKIP {context}: could not start private epmd");
        return;
    };
    let epmd_port = epmd_guard.port().to_string();

    // epmd is process-global, so the names carry the pid and the case tag.
    let uid = std::process::id();
    let cookie = "dream_slave_start_cookie";

    // The pinned bin directory goes first so a stale `erl` elsewhere on the
    // developer's PATH cannot be picked up. It does NOT decide which emulator
    // DREAM's child is: DREAM prepends its own compat-command directory to the
    // VM `PATH` it hands its children, so `erl` and the launcher's own name both
    // resolve to the binary under test.
    let path = match std::env::var_os("PATH") {
        Some(existing) => {
            let mut entries = vec![erl_dir.clone()];
            entries.extend(std::env::split_paths(&existing));
            std::env::join_paths(entries).ok()
        }
        None => Some(erl_dir.clone().into_os_string()),
    };
    let Some(path) = path else {
        eprintln!("SKIP {context}: could not build a PATH containing the pinned erl");
        return;
    };

    // --- ORACLE gate: the pinned OTP running the same probe. ---
    let oracle_slave = format!("slvorcs{tag}{uid}");
    let mut oracle_cmd = Command::new(&erl);
    oracle_cmd
        .env("ERL_EPMD_PORT", &epmd_port)
        .env("PATH", &path)
        .args(["-setcookie", cookie, "-noshell", "-eval"])
        .arg(probe_expr(
            &format!("slvorc{tag}{uid}"),
            &start_call(&oracle_slave, cookie),
        ));
    let oracle =
        run_command_with_input(oracle_cmd, &[], Duration::from_secs(90)).unwrap_or_default();
    let Some(oracle_marker) = marker(&oracle) else {
        eprintln!(
            "SKIP {context}: the pinned OTP printed no marker line \
             (environment cannot run the probe). Output: {oracle:?}"
        );
        return;
    };
    if !oracle_marker
        .starts_with("LONGNAMES=false SLAVE_OK=true SAMEVM=true EXECRESOLVES=true RPC=")
        || !oracle_marker.contains('@')
    {
        eprintln!(
            "SKIP {context}: the pinned OTP could not start a slave node here \
             (no loopback distribution or no spawnable child). Oracle: {oracle_marker:?}"
        );
        return;
    }

    // --- DREAM running the identical probe. ---
    let dream_slave = format!("slvdrms{tag}{uid}");
    let mut dream_cmd = Command::new(&dream);
    dream_cmd
        .arg("erl")
        .env("ERL_EPMD_PORT", &epmd_port)
        .env("PATH", &path)
        .env("DREAM_OTP_ROOT", otp.root())
        .args([
            "-setcookie",
            cookie,
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
        ])
        .arg(probe_expr(
            &format!("slvdrm{tag}{uid}"),
            &start_call(&dream_slave, cookie),
        ));
    let dream_out =
        run_command_with_input(dream_cmd, &[], Duration::from_secs(120)).unwrap_or_default();
    let dream_marker = marker(&dream_out).unwrap_or_else(|| {
        panic!(
            "DREAM printed no marker line: a runtime-distributed node must reach \
             `slave:start` and report, got:\n{dream_out}"
        )
    });

    // Asserted before the start result, because it is the upstream cause: OTP
    // re-execs the emulator by resolving `progname` on `PATH`, and a `false`
    // here makes `slave:start/3` fail as an opaque child-boot timeout rather
    // than naming what broke.
    assert_eq!(
        field(dream_marker, "EXECRESOLVES"),
        "true",
        "`os:find_executable(init:get_argument(progname))` must resolve on the \
         origin, or `slave` cannot re-exec this emulator at all.\n  \
         OTP:   {oracle_marker}\n  DREAM: {dream_marker}"
    );

    // Child identity is meaningful only after the original startup succeeds.
    assert_eq!(
        field(dream_marker, "SLAVE_OK"),
        "true",
        "slave:start must return an original successful child result.\n  \
         OTP: {oracle_marker}\n  DREAM output:\n{dream_out}"
    );

    // The child must be the same emulator as the origin, not OTP's.
    //
    // This assertion exists because the peer differentials spent a long time
    // proving the wrong thing: they re-execed OTP's `beam.smp` and passed, so a
    // test written to prove DREAM's support was proving OTP's. Comparing the
    // child's emulator identity to the ORIGIN's is the direct observable and
    // survives renaming the binary, where hardcoding "DREAM" would not.
    assert_eq!(
        field(dream_marker, "SAMEVM"),
        "true",
        "the slave child must be the SAME emulator as its origin; a `false` here \
         means `slave` launched some other engine (OTP's own `beam.smp` where one \
         is reachable), so this test is exercising OTP's slave support rather \
         than DREAM's.\n  OTP:   {oracle_marker}\n  DREAM: {dream_marker}"
    );

    // Both markers name their own slave node, so compare the fields that are
    // engine-independent and then the RPC answer against each engine's own name.
    let oracle_fields = oracle_marker
        .rsplit_once(" RPC=")
        .expect("oracle RPC field");
    let dream_fields = dream_marker.rsplit_once(" RPC=").expect("DREAM RPC field");
    assert_eq!(
        dream_fields.0, oracle_fields.0,
        "net_kernel:longnames/0 and slave:start on a node made distributed by \
         net_kernel:start/1 must match the pinned OTP.\n  OTP:   {oracle_marker}\n  DREAM: {dream_marker}"
    );
    assert_eq!(
        dream_fields.1.trim_matches('\''),
        format!("{dream_slave}@{}", host_of(oracle_fields.1)),
        "the slave node DREAM started must answer rpc:call(Node, erlang, node, []) \
         with its own name.\n  OTP:   {oracle_marker}\n  DREAM: {dream_marker}"
    );

    println!("{context}: OTP {oracle_marker} | DREAM {dream_marker}");
}

/// `slave:start/5`: the emulator is named, so the child is reached through the
/// `erl` compat basename.
#[test]
fn runtime_started_node_starts_and_calls_a_slave_node() {
    run_slave_differential("slave_start_diff/named-emulator", "n", start_5);
}

/// `slave:start/3`: no emulator argument, so the child is reached by re-execing
/// whatever `init:get_argument(progname)` names -- the same contract
/// `peer:exec/1` relies on.
#[test]
fn runtime_started_node_starts_a_slave_node_through_progname() {
    run_slave_differential("slave_start_diff/progname", "p", start_3);
}

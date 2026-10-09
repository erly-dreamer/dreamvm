//! Differential test for the node / distribution introspection + cookie BIF
//! surface on a NON-distributed node, run end-to-end through the `dreamvm`
//! binary against OTP-29's own `escript`.
//!
//! This battery pins the single-node contract shapes that a real BEAM program
//! observes when distribution has not been started -- the common case for an
//! escript or a `-noshell` one-liner. It asserts DREAM's stdout is byte-for-byte
//! identical to OTP's for each probe, so it tracks OTP behaviour if it shifts
//! rather than freezing a hand-coded golden.
//!
//! ## What it covers
//!
//! - `erlang:node/0` (`nonode@nohost`), `node/1` of `self()` / a ref.
//! - `erlang:is_alive/0` -> `false`.
//! - `erlang:nodes/{0,1,2}` across the `visible | hidden | connected | this |
//!   known` arg forms, the list form, the `nodes/2` info-map shape, and the
//!   `badarg` rejections.
//! - `erlang:monitor_node/{2,3}` -> `true`, with NO `{nodedown, _}` delivered
//!   for the self-node (OTP's self-monitor no-op).
//! - `erlang:get_cookie/{0,1}` / `set_cookie/{1,2}`: the `distribution_not_
//!   started` contract. OTP's `erlang:set_cookie` delegates to `auth`, which
//!   raises `error(distribution_not_started)` when distribution is down and
//!   never stores a cookie; `get_cookie` returns `nocookie`. The DREAM bug this
//!   guards: the native `set_cookie` / `get_cookie` BIFs accepted/stored a
//!   cookie regardless of distribution state, so `erlang:set_cookie(foo)`
//!   returned `true` (OTP: `{error, distribution_not_started}`) and a later
//!   `get_cookie/0` returned `foo` (OTP: `nocookie`).
//! - `erlang:disconnect_node/1` -> `ignored`.
//! - `erlang:setnode/2` -> `badarg` without a distribution handoff target.
//! - `net_adm:ping/1` of a bogus node -> `pang`.
//!
//! The single probe escript prints one deterministic `key=value` line per
//! probe; the test asserts the full stdout matches OTP's (no pids or other
//! non-reproducible values are printed).
//!
//! Skips when the mise-pinned OTP is not installed (CI without `mise install`).

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;
use support::{TempFile, executable_tempfile};

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

/// The DREAM binary under test, invoked as the `escript` subcommand.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Probe script body. Each `pr(Key, Value)` emits one deterministic line. We
/// use `try/catch` (wrapped in a closure) so a raised exception surfaces as a
/// printable `{Class, Reason}` tuple rather than aborting the run. No pids or
/// other non-reproducible terms are printed.
const PROBE_BODY: &str = r#"
    Pr = fun(K, V) -> io:format("~s=~0p~n", [K, V]) end,
    S = fun(F) -> try F() catch C:E -> {C, E} end end,
    SF = fun(F) -> try F() catch C:E:Stack -> {C, E, hd(Stack)} end end,
    Pr("node", node()),
    Pr("node_self", node(self())),
    Pr("node_ref", node(make_ref())),
    Pr("is_alive", is_alive()),
    Pr("nodes0", nodes()),
    Pr("nodes_visible", nodes(visible)),
    Pr("nodes_hidden", nodes(hidden)),
    Pr("nodes_connected", nodes(connected)),
    Pr("nodes_this", nodes(this)),
    Pr("nodes_known", nodes(known)),
    Pr("nodes_list", nodes([visible, this])),
    Pr("nodes_repeated_types", nodes(lists:duplicate(130, this))),
    Pr("nodes2_repeated_types",
       nodes(lists:duplicate(130, this), #{connection_id => true, node_type => true})
       =:= nodes(this, #{connection_id => true, node_type => true})),
    %% Flatmap atom-key order uses node-local atom indices (erl_utils.h).
    %% Compare every metadata entry while still requiring a map per node.
    Pr("nodes2_info", [{N, lists:sort(maps:to_list(Info))} ||
                      {N, Info} <- nodes(this, #{connection_id => true, node_type => true})]),
    Pr("nodes2_empty", nodes(this, #{})),
    Pr("nodes_badarg", S(fun() -> nodes(bogus) end)),
    Pr("nodes_listbadarg", S(fun() -> nodes([visible, bogus]) end)),
    Pr("nodes_nonlist", S(fun() -> nodes(42) end)),
    Pr("nodes2_badkey", S(fun() -> nodes(this, #{bad => true}) end)),
    Pr("nodes2_nonbool", S(fun() -> nodes(this, #{connection_id => notbool}) end)),
    Pr("monitor_node_true", monitor_node(node(), true)),
    Pr("monitor_node_false", monitor_node(node(), false)),
    Pr("monitor_node3", erlang:monitor_node(node(), true, [allow_passive_connect])),
    Pr("monitor_node_msg",
       receive {nodedown, _} = M -> M after 100 -> none end),
    Pr("get_cookie0", erlang:get_cookie()),
    Pr("get_cookie1_self", erlang:get_cookie(node())),
    Pr("get_cookie1_other", erlang:get_cookie('peer@host')),
    Pr("get_cookie1_badarg", S(fun() -> erlang:get_cookie(42) end)),
    Pr("set_cookie1", S(fun() -> erlang:set_cookie(mycookie) end)),
    Pr("set_cookie1_auth_frame", SF(fun() -> erlang:set_cookie(mycookie) end)),
    Pr("get_cookie0_after_set", erlang:get_cookie()),
    Pr("set_cookie1_badarg", S(fun() -> erlang:set_cookie(42) end)),
    Pr("set_cookie2_real", S(fun() -> erlang:set_cookie('peer@host', c) end)),
    Pr("set_cookie2_auth_frame", SF(fun() -> erlang:set_cookie('peer@host', c) end)),
    Pr("set_cookie2_nonode", S(fun() -> erlang:set_cookie('nonode@nohost', c) end)),
    Pr("set_cookie2_nonode_bif_frame",
       SF(fun() -> erlang:set_cookie('nonode@nohost', c) end)),
    Pr("disconnect_self", erlang:disconnect_node(node())),
    Pr("disconnect_bogus", erlang:disconnect_node('bogus@nohost')),
    Pr("setnode_valid", S(fun() -> erlang:setnode('foo@bar', 1) end)),
    Pr("setnode_sentinel", S(fun() -> erlang:setnode('nonode@nohost', 0) end)),
    Pr("setnode_bad_creation", S(fun() -> erlang:setnode('foo@bar', -1) end)),
    Pr("ping_bogus", net_adm:ping('bogus@nohost')),
    halt(0).
"#;

/// Write the probe escript and `chmod +x` it.
fn write_probe_escript() -> TempFile {
    let src = format!(
        "#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{}\n",
        PROBE_BODY
    );
    executable_tempfile("node-introspect", ".escript", src)
}

/// Stdout of `OTP escript <script>`, decoded lossily and with the only-stderr
/// `catch`-deprecation warnings ignored (we read stdout only). Keeps only the
/// `key=value` probe lines so any incidental boot chatter cannot perturb the
/// comparison.
fn run_otp(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(otp_bin(otp_root, "escript"))
        .arg(script)
        .current_dir(script.parent().expect("node probe has a scratch directory"))
        .output()
        .expect("spawn OTP escript");
    assert!(
        out.status.success(),
        "OTP node probe exited {}:\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    probe_lines(&String::from_utf8_lossy(&out.stdout))
}

/// Stdout of `dreamvm escript <script>`, filtered to the probe lines. `RUST_LOG=
/// off` + the launcher's quiet mode keep daemon progress lines off stdout.
fn run_dream(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .current_dir(script.parent().expect("node probe has a scratch directory"))
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    assert!(
        out.status.success(),
        "DREAM node probe exited {}:\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    probe_lines(&String::from_utf8_lossy(&out.stdout))
}

/// Keep only the deterministic `key=value` probe lines, in order. Drops any
/// blank lines or supervisor/error reports that a substrate gap (e.g. the
/// `inet_gethost_native` port on a headless host) might emit -- those are
/// orthogonal to the node/cookie contract under test.
fn probe_lines(stdout: &str) -> String {
    let mut out = String::new();
    for line in stdout.lines() {
        // A probe line is `<lowercase-key>=<value>` with no leading whitespace.
        if let Some((key, _)) = line.split_once('=')
            && !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The full node/distribution/cookie introspection battery: DREAM's stdout must
/// equal OTP-29's, line for line, on a non-distributed node.
#[test]
fn dream_node_introspection_matches_otp_non_distributed() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_node_introspection_matches_otp requires mise OTP 29.0.5");
        return;
    };
    let script = write_probe_escript();

    let otp = run_otp(&otp_root, &script);
    // Sanity: OTP produced the expected non-distributed contract (guards against
    // a silently-empty oracle).
    assert!(
        otp.contains("node=nonode@nohost\n"),
        "OTP sanity: node/0 should be nonode@nohost; got:\n{otp}"
    );
    assert!(
        otp.contains("is_alive=false\n"),
        "OTP sanity: is_alive/0 should be false; got:\n{otp}"
    );
    assert!(
        otp.contains("set_cookie1={error,distribution_not_started}\n"),
        "OTP sanity: set_cookie/1 must error distribution_not_started when not \
         distributed; got:\n{otp}"
    );
    assert!(
        otp.contains("set_cookie1_auth_frame={error,distribution_not_started,{auth,set_cookie,1,[{file,\"auth.erl\"},{line,174}]}}\n"),
        "OTP sanity: set_cookie/1 must keep the auth source frame; got:\n{otp}"
    );
    assert!(
        otp.contains("set_cookie2_auth_frame={error,distribution_not_started,{auth,set_cookie,2,[{file,\"auth.erl\"},{line,187}]}}\n"),
        "OTP sanity: set_cookie/2 must keep the auth source frame; got:\n{otp}"
    );
    assert!(
        otp.contains("get_cookie0_after_set=nocookie\n"),
        "OTP sanity: get_cookie/0 must stay nocookie after a rejected set; got:\n{otp}"
    );
    assert!(
        otp.contains("monitor_node_msg=none\n"),
        "OTP sanity: monitor_node(node(), true) must NOT deliver a nodedown for \
         the self-node; got:\n{otp}"
    );
    assert!(
        otp.contains("setnode_valid={error,badarg}\n"),
        "OTP sanity: setnode/2 needs a distribution handoff target; got:\n{otp}"
    );

    let dream = run_dream(&otp_root, &script);

    assert_eq!(
        dream, otp,
        "DREAM node/distribution introspection diverged from OTP-29 \
         (non-distributed).\n--- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}

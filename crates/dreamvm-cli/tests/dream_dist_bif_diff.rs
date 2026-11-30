//! Differential test for the cross-node spawn / monitor / send BIF surface on a
//! NON-distributed node, run end-to-end through the `dreamvm` binary against
//! OTP-29's own `escript`.
//!
//! This battery pins the single-node-observable contracts a real BEAM program
//! sees when it issues a *cross-node* primitive without distribution started --
//! the common case for an escript or a `-noshell` one-liner that names a peer
//! that is not (and cannot be) connected. It asserts DREAM's stdout is
//! byte-for-byte identical to OTP's per probe, so it tracks OTP if it shifts.
//!
//! ## What it covers (and the DREAM bugs it guards)
//!
//! - `erlang:spawn_request/5` to an unconnected node: returns a `reference()`
//!   AND synchronously delivers `{spawn_reply, Ref, error, noconnection}`. The
//!   DREAM bug this closes: `erts_internal:dist_spawn_request/4` queued a
//!   `PendingDistSpawnRequest` that only the daemon's distribution loop drains,
//!   so on a non-distributed / escript VM nothing ever produced the reply and
//!   the requesting process (and the whole boot driver) HUNG forever in its
//!   `receive {spawn_reply, Ref, ...}`. OTP's `erts_dsig_prepare` NOT_ALIVE /
//!   NOT_CONNECTED arm delivers a LOCAL `send_error` reply immediately; DREAM
//!   now mirrors that when the target is absent from the connection pool.
//! - `erlang:spawn/4` / `spawn_link/4` / `spawn_monitor/4` to an unconnected
//!   node: the preloaded `erlang.erl` wrappers ride the same
//!   `dist_spawn_request` -> `spawn_reply` round trip, so they unblock too --
//!   `spawn/4` returns a (crasher) pid, `spawn_monitor/4` returns `{Pid, Ref}`
//!   and an immediate `{'DOWN', Ref, process, _, noconnection}`.
//! - `erlang:monitor(process, {Name, RemoteNode})` and a remote pid on a
//!   non-distributed node: raises `error:badarg` (OTP's `erts_dsig_prepare`
//!   NOT_ALIVE -> BADARG). The DREAM bug this closes: the BIF queued a
//!   `PendingDistMonitor` and returned a ref the (absent) daemon never resolved,
//!   leaking a monitor that never fired.
//! - `erlang:send/3` with `noconnect` to a `{Name, RemoteNode}` that is not
//!   connected: returns the atom `noconnect` (NOT `ok`). `nosuspend` to the same
//!   target returns `ok` (the send is dropped, not suspended); `noconnect` wins
//!   regardless of option order.
//! - `erlang:monitor_node/{2,3}` to a remote node on a non-distributed VM:
//!   raises `error:notalive` (OTP's `erts_dsig_prepare` NOT_ALIVE arm), for both
//!   the `true` and `false` flag -- it does NOT return `true` + a synchronous
//!   `{nodedown, Node}` (the *distributed*-but-unreachable behaviour). The
//!   self-node form stays the benign `true` no-op. The DREAM bug this closes:
//!   `monitor_node_impl` delivered an immediate `{nodedown, Node}` for ANY
//!   non-local atom regardless of distribution state.
//! - `erlang:system_info(dist_ctrl)` on a non-distributed node: returns `[]`
//!   (no distribution controllers), not a `badarg` for an unhandled key.
//! - Direct dist-controller calls without a distribution handle retain OTP's
//!   two exception reasons: controller operations raise `notsup`, while
//!   `dist_ctrl_put_data/2` and `dist_get_stat/1` raise `badarg`.
//! - Dist handles from `erts_internal:new_connection/1`: the pending-entry
//!   state machine (`dist.c`), `abort_pending_connection/2`, node-name
//!   validation, `create_dist_channel/3` raising `badarg` while no true
//!   `net_kernel` runs, and how each `dist_ctrl_*` BIF treats a resolving
//!   handle. These replaced placeholder atoms that stood in for handles.
//!
//! Each probe runs inside an isolated monitored child so a `noconnection`
//! link-exit (`spawn_link/4`) cannot abort the run; the classifier collapses
//! every outcome into a pid/ref/timing-free token, so the comparison is on
//! BEHAVIOUR, not on non-reproducible values.
//!
//! Skips when the mise-pinned OTP is not installed (CI without `mise install`).

mod support;

use std::path::Path;
use std::process::Command;
use support::{TempFile, executable_tempfile};

/// Probe script body. `Iso` runs each probe in an isolated monitored child so a
/// `noconnection` link-exit (`spawn_link/4`) does not abort the run; every
/// outcome collapses to `{ok, V}` | `{ex, Class, Reason}` | `{downexit, R}` |
/// `timeout`. No pids / refs / timings are printed -- only stable shapes.
const PROBE_BODY: &str = r#"
    Pr = fun(K, V) -> io:format("~s=~p~n", [K, V]) end,
    Iso = fun(F) ->
        Self = self(), Tag = make_ref(),
        {P, M} = spawn_monitor(fun() ->
            R = (try {ok, F()} catch C:E -> {ex, C, E} end),
            Self ! {Tag, R}
        end),
        receive
            {Tag, R} -> erlang:demonitor(M, [flush]), R;
            {'DOWN', M, process, P, Rs} -> {downexit, Rs}
        after 3000 -> erlang:demonitor(M, [flush]), exit(P, kill), timeout end
    end,
    Bogus = 'ghost@nohost',
    %% --- spawn_request/5 to an unconnected node ---
    Pr("sr5_ret_isref",
       Iso(fun() -> is_reference(spawn_request(Bogus, erlang, self, [], [])) end)),
    Pr("sr5_reply",
       Iso(fun() ->
           R = spawn_request(Bogus, erlang, self, [], []),
           receive {spawn_reply, R, Res, Rsn} -> {Res, Rsn} after 1500 -> no_reply end
       end)),
    %% --- spawn/4, spawn_link/4, spawn_monitor/4 to an unconnected node ---
    Pr("spawn4_ispid", Iso(fun() -> is_pid(spawn(Bogus, erlang, self, [])) end)),
    Pr("spawn_link4_survives",
       Iso(fun() -> spawn_link(Bogus, erlang, self, []), still_here end)),
    Pr("spawn_monitor4_shape",
       Iso(fun() ->
           {P, R} = spawn_monitor(Bogus, erlang, self, []),
           {is_pid(P), is_reference(R)}
       end)),
    Pr("spawn_monitor4_down",
       Iso(fun() ->
           {_, R} = spawn_monitor(Bogus, erlang, self, []),
           receive {'DOWN', R, process, _, Rsn} -> Rsn after 1500 -> no_down end
       end)),
    %% --- monitor(process, {Name, RemoteNode}) on a non-distributed node ---
    Pr("monitor_name_remote",
       Iso(fun() -> is_reference(monitor(process, {nm, Bogus})) end)),
    %% --- send/3 noconnect / nosuspend to an unconnected {Name, Node} ---
    Pr("send3_noconnect", Iso(fun() -> erlang:send({nm, Bogus}, hi, [noconnect]) end)),
    Pr("send3_nosuspend", Iso(fun() -> erlang:send({nm, Bogus}, hi, [nosuspend]) end)),
    Pr("send3_both", Iso(fun() -> erlang:send({nm, Bogus}, hi, [nosuspend, noconnect]) end)),
    Pr("send3_both_rev", Iso(fun() -> erlang:send({nm, Bogus}, hi, [noconnect, nosuspend]) end)),
    %% --- send/3 to a LOCAL unregistered {Name, node()} stays ok ---
    Pr("send3_local", Iso(fun() -> erlang:send({nm, node()}, hi, [noconnect]) end)),
    %% --- monitor of a LOCAL unregistered {Name, node()}: ref + noproc DOWN ---
    Pr("monitor_name_local",
       Iso(fun() ->
           R = monitor(process, {nm, node()}),
           receive {'DOWN', R, process, O, Rs} -> {O, Rs} after 500 -> no_down end
       end)),
    %% --- monitor_node/2,3 to a remote node on a non-distributed VM: notalive ---
    Pr("monitor_node_remote_true",
       Iso(fun() -> monitor_node(Bogus, true) end)),
    Pr("monitor_node_remote_false",
       Iso(fun() -> monitor_node(Bogus, false) end)),
    Pr("monitor_node3_remote",
       Iso(fun() -> erlang:monitor_node(Bogus, true, []) end)),
    %% monitor_node of the SELF node is a benign no-op -> true (no nodedown).
    Pr("monitor_node_self",
       Iso(fun() ->
           R = monitor_node(node(), true),
           Msg = receive {nodedown, _} -> got_nodedown after 200 -> none end,
           {R, Msg}
       end)),
    %% --- system_info(dist_ctrl) on a non-distributed node -> [] ---
    Pr("si_dist_ctrl", Iso(fun() -> erlang:system_info(dist_ctrl) end)),
    %% --- absent distribution handle: OTP distinguishes notsup and badarg ---
    Pr("dist_input_handler", Iso(fun() -> erlang:dist_ctrl_input_handler(0, 0) end)),
    Pr("dist_put_data", Iso(fun() -> erlang:dist_ctrl_put_data(0, <<>>) end)),
    Pr("dist_get_data", Iso(fun() -> erlang:dist_ctrl_get_data(0) end)),
    Pr("dist_get_data_notification",
       Iso(fun() -> erlang:dist_ctrl_get_data_notification(0) end)),
    Pr("dist_get_opt", Iso(fun() -> erlang:dist_ctrl_get_opt(0, 0) end)),
    Pr("dist_set_opt", Iso(fun() -> erlang:dist_ctrl_set_opt(0, 0, 0) end)),
    Pr("dist_get_stat", Iso(fun() -> erlang:dist_get_stat(0) end)),
    %% A reference is the shape of a real dist handle, and iolists take the
    %% `erts_internal:dist_ctrl_put_data/2` trap; neither changes the reason.
    Pr("dist_put_data_list", Iso(fun() -> erlang:dist_ctrl_put_data(make_ref(), [1, <<2>>]) end)),
    Pr("dist_put_data_badlist", Iso(fun() -> erlang:dist_ctrl_put_data(make_ref(), [foo]) end)),
    Pr("dist_put_data_ref", Iso(fun() -> erlang:dist_ctrl_put_data(make_ref(), <<1>>) end)),
    Pr("dist_get_stat_ref", Iso(fun() -> erlang:dist_get_stat(make_ref()) end)),
    Pr("dist_input_handler_ref",
       Iso(fun() -> erlang:dist_ctrl_input_handler(make_ref(), self()) end)),
    Pr("dist_get_opt_ref", Iso(fun() -> erlang:dist_ctrl_get_opt(make_ref(), get_size) end)),
    Pr("dist_set_opt_ref",
       Iso(fun() -> erlang:dist_ctrl_set_opt(make_ref(), get_size, true) end)),
    %% --- dist handles from erts_internal:new_connection/1 (pending entries) ---
    Peer = 'probe@nowhere',
    Pr("nc_shape",
       Iso(fun() ->
           {C, R} = erts_internal:new_connection(Peer),
           {is_integer(C), is_reference(R)}
       end)),
    Pr("nc_pending_is_shared",
       Iso(fun() ->
           {C, R} = erts_internal:new_connection(Peer),
           {C, R} =:= erts_internal:new_connection(Peer)
       end)),
    Pr("nc_abort_then_next_id",
       Iso(fun() ->
           {C1, R1} = erts_internal:new_connection(Peer),
           Aborted = erts_internal:abort_pending_connection(Peer, {C1, R1}),
           Again = erts_internal:abort_pending_connection(Peer, {C1, R1}),
           {C2, R2} = erts_internal:new_connection(Peer),
           {Aborted, Again, R1 =:= R2, C2 - C1}
       end)),
    Pr("nc_abort_stale_keeps_new_attempt",
       Iso(fun() ->
           {C1, R} = erts_internal:new_connection(Peer),
           true = erts_internal:abort_pending_connection(Peer, {C1, R}),
           New = erts_internal:new_connection(Peer),
           Stale = erts_internal:abort_pending_connection(Peer, {C1, R}),
           {Stale, New =:= erts_internal:new_connection(Peer)}
       end)),
    Pr("nc_abort_other_node",
       Iso(fun() ->
           H = erts_internal:new_connection(Peer),
           erts_internal:abort_pending_connection('other@nowhere', H)
       end)),
    Pr("nc_abort_not_a_handle",
       Iso(fun() -> erts_internal:abort_pending_connection(Peer, foo) end)),
    Pr("nc_abort_not_atom",
       Iso(fun() ->
           H = erts_internal:new_connection(Peer),
           erts_internal:abort_pending_connection("probe@nowhere", H)
       end)),
    Pr("nc_abort_ref_handle",
       Iso(fun() -> erts_internal:abort_pending_connection(Peer, {1, make_ref()}) end)),
    Pr("nc_names",
       Iso(fun() ->
           [begin
                try is_tuple(erts_internal:new_connection(N)) catch error:badarg -> badarg end
            end || N <- ['a@', '@b', '@', 'a@b@c', 'a b@c', a, '', 'a@b c', 'a@b.c', 'n-1_x@h']]
       end)),
    Pr("nc_not_atom", Iso(fun() -> erts_internal:new_connection("a@b") end)),
    Pr("nc_local_node", Iso(fun() -> erts_internal:new_connection(node()) end)),
    Pr("create_dist_channel",
       Iso(fun() -> erts_internal:create_dist_channel(Peer, self(), {1, 1}) end)),
    Pr("dh_get_stat",
       Iso(fun() -> erlang:dist_get_stat(erts_internal:new_connection(Peer)) end)),
    Pr("dh_get_stat_stale",
       Iso(fun() ->
           H = erts_internal:new_connection(Peer),
           true = erts_internal:abort_pending_connection(Peer, H),
           erlang:dist_get_stat(H)
       end)),
    Pr("dh_put_data_binary",
       Iso(fun() -> erlang:dist_ctrl_put_data(erts_internal:new_connection(Peer), <<1>>) end)),
    Pr("dh_put_data_iolist",
       Iso(fun() -> erlang:dist_ctrl_put_data(erts_internal:new_connection(Peer), [1, <<2>>]) end)),
    Pr("dh_put_data_bad_iolist",
       Iso(fun() -> erlang:dist_ctrl_put_data(erts_internal:new_connection(Peer), [foo]) end)),
    Pr("dh_put_data_not_data",
       Iso(fun() -> erlang:dist_ctrl_put_data(erts_internal:new_connection(Peer), foo) end)),
    Pr("dh_input_handler",
       Iso(fun() -> erlang:dist_ctrl_input_handler(erts_internal:new_connection(Peer), self()) end)),
    Pr("dh_get_data", Iso(fun() -> erlang:dist_ctrl_get_data(erts_internal:new_connection(Peer)) end)),
    Pr("dh_get_opt",
       Iso(fun() -> erlang:dist_ctrl_get_opt(erts_internal:new_connection(Peer), get_size) end)),
    Pr("dh_set_opt",
       Iso(fun() -> erlang:dist_ctrl_set_opt(erts_internal:new_connection(Peer), get_size, true) end)),
    Pr("dh_nodes_unchanged", Iso(fun() -> nodes(connected) end)),
    halt(0).
"#;

/// Write the probe escript and `chmod +x` it.
fn write_probe_escript() -> TempFile {
    let src = format!(
        "#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->{}\n",
        PROBE_BODY
    );
    executable_tempfile("dist-bif", ".escript", src)
}

/// Stdout of `OTP escript <script>`, filtered to the `key=value` probe lines.
fn run_otp(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(support::tool_bin(otp_root, "escript"))
        .arg(script)
        .output()
        .expect("spawn OTP escript");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect::<String>()
}

/// Stdout of `dreamvm escript <script>`, filtered to the probe lines.
fn run_dream(otp_root: &Path, script: &Path) -> String {
    let out = Command::new(support::dream_bin())
        .arg("escript")
        .arg(script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    support::tagged_lines(&String::from_utf8_lossy(&out.stdout), '=')
        .into_iter()
        .map(|line| line + "\n")
        .collect::<String>()
}

/// The cross-node spawn / monitor / send BIF battery: DREAM's stdout must equal
/// OTP-29's, line for line, on a non-distributed node.
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_dist_bif_matches_otp_non_distributed() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: dream_dist_bif_matches_otp requires mise-pinned OTP");
        return;
    };
    let script = write_probe_escript();

    let otp = run_otp(&otp_root, &script);
    // Sanity: the oracle exercised the contracts (guards a silently-empty oracle).
    assert!(
        otp.contains("sr5_reply={ok,{error,noconnection}}\n"),
        "OTP sanity: spawn_request/5 to an unconnected node must reply \
         {{error, noconnection}}; got:\n{otp}"
    );
    assert!(
        otp.contains("monitor_name_remote={ex,error,badarg}\n"),
        "OTP sanity: monitor(process, {{Name, RemoteNode}}) on a non-distributed \
         node must raise error:badarg; got:\n{otp}"
    );
    assert!(
        otp.contains("send3_noconnect={ok,noconnect}\n"),
        "OTP sanity: send/3 [noconnect] to an unconnected node must return \
         noconnect; got:\n{otp}"
    );
    assert!(
        otp.contains("spawn_monitor4_down={ok,noconnection}\n"),
        "OTP sanity: spawn_monitor/4 to an unconnected node must DOWN with \
         noconnection; got:\n{otp}"
    );
    assert!(
        otp.contains("monitor_node_remote_true={ex,error,notalive}\n"),
        "OTP sanity: monitor_node/2 to a remote node on a non-distributed VM \
         must raise error:notalive; got:\n{otp}"
    );
    assert!(
        otp.contains("si_dist_ctrl={ok,[]}\n"),
        "OTP sanity: system_info(dist_ctrl) must be [] on a non-distributed \
         node; got:\n{otp}"
    );
    assert!(
        otp.contains("dist_input_handler={ex,error,notsup}\n")
            && otp.contains("dist_put_data={ex,error,badarg}\n")
            && otp.contains("dist_get_stat={ex,error,badarg}\n"),
        "OTP sanity: absent distribution handles must retain the distinct \
         notsup and badarg reasons; got:\n{otp}"
    );

    let dream = run_dream(&otp_root, &script);

    assert_eq!(
        dream, otp,
        "DREAM cross-node spawn/monitor/send BIF surface diverged from OTP-29 \
         (non-distributed).\n--- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
    );
}

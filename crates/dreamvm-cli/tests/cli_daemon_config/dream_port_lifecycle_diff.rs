//! Differential sweep of `erlang` PORT lifecycle BIFs on DREAM vs the pinned
//! The pinned OTP, driving a real external program (`/bin/cat`, `/bin/sh`) over a
//! port and asserting DREAM produces byte-identical escript stdout to OTP's own
//! `escript`.
//!
//! The contracts pinned here are all reproduced on a fresh worktree binary:
//!
//! - **`port_close/1` is silent.** The `erlang:port_close/1` BIF
//!   (`erts_internal:port_close/1`) does NOT deliver `{Port, closed}` to the
//!   owner. OTP reaches `terminate_port` with the bang-op flag clear -- the
//!   `ERTS_PORT_SFLG_SEND_CLOSED`-guarded `deliver_result(..., am_closed)` is
//!   skipped (`erts_internal_port_close_1` calls `erts_port_exit(BIF_P, 0, ..)`
//!   in `erl_bif_port.c`). The `{Port, closed}` ack belongs solely to the
//!   bang-op `Port ! {Owner, close}` form. DREAM previously sent `{Port,
//!   closed}` from the BIF path too -- this test pins the silent close.
//!
//! - **`port_info(Port, registered_name)` returns a bare `[]`.** When a port
//!   has no registered name OTP returns the bare `NIL` (`[]`), NOT
//!   `{registered_name, []}` -- the same quirk as `process_info`. Only a
//!   registered port returns `{registered_name, Name}`. OTP:
//!   `erl_bif_info.c::erts_bld_port_info` `am_registered_name`.
//!
//! - **Port-death link-exit propagation.** `open_port/2` links the port to its
//!   opener (`erl_bif_port.c` lines 92-100). A trapping owner therefore
//!   receives `{'EXIT', Port, Reason}` when the port terminates. This is a
//!   regression guard: the close fix above touches the same port-exit area,
//!   and the link-exit signal must keep flowing (DREAM already matches OTP).
//!
//! - **Pipe EOF is not process exit.** Unless `exit_status` was requested, the
//!   Unix spawn driver reports EOF as soon as the data pipe closes. A child may
//!   close stdout and stderr and keep running. With `exit_status`, OTP waits for
//!   the child so it can report the status before EOF. OTP:
//!   `sys_drivers.c::port_inp_failure` (`dd->alive == 1`).
//!
//! - **Port command options and names are real.** Port BIFs accept a
//!   registered port name, `port_info/1,2` report it, and closing the port frees
//!   it for reuse. `port_command/3` rejects unknown options, reports `notsup`
//!   for `force` when the driver has no soft-busy support, and accepts
//!   `nosuspend`. The raw `erts_internal` call returns its sentinel atoms;
//!   the public wrapper turns them into exceptions.
//!
//! - **Port commands use OTP's full iodata grammar.** Binary roots, nested
//!   lists, and binary improper tails flatten in byte order. Byte integers are
//!   valid only as list elements. Whole-byte sub-binaries remain valid even
//!   when their bit offset is unaligned, while a partial bitstring is rejected.
//!   OTP: `generic_iolist_size` and `generic_iolist_copy` in
//!   `erts/emulator/beam/erl_iolist.c`.
//!
//! - **Unsupported driver callbacks keep the wrapper contract.** The raw
//!   `erts_internal:port_control/3` and `port_call/3` entries return the atom
//!   `badarg` for an OS-process port. Their public `erlang` wrappers raise
//!   `badarg` instead. The in-VM IP trace driver keeps its supported `$p`
//!   get-listen-port control. Invalid control targets, operation codes and
//!   iodata retain that raw sentinel and the loaded public wrapper's actual
//!   argument frame, formatter metadata and rendered error.
//!
//! - **Busy-port watermarks span a whole machine word.** OTP reads
//!   `busy_limits_port` / `busy_limits_msgq` with `term_to_Uint`, so a
//!   watermark may be a bignum, and bounds it by `ERL_DRV_BUSY_MSGQ_LIM_MIN`
//!   (`1`) and `ERL_DRV_BUSY_MSGQ_LIM_MAX` (one below the `~0` `disabled`
//!   sentinel). A reversed `{Low, High}` pair is clamped, not refused. OTP:
//!   `erl_bif_port.c:920-975`; `erl_driver.h:320-323`.
//!
//! - **Port programs lead their own session.** OTP's `erl_child_setup` calls
//!   `setsid()` in every port child before `exec`, so the program is its own
//!   session and process-group leader, outside the VM's process group, and has
//!   no controlling terminal. OTP: `erts/emulator/sys/unix/erl_child_setup.c`.
//!
//! - **`{spawn, Command}` execs its command line.** OTP passes
//!   `exec Command` to `/bin/sh -c`, so the first command replaces the shell:
//!   later commands in a `;` list never run, and a shell builtin that `exec`
//!   cannot run exits `127`. OTP: `spawn_start` in
//!   `erts/emulator/sys/unix/sys_drivers.c`.
//!
//! Why differential, not golden: the message shapes + exit_status are the port
//! contract; we assert DREAM emits the *same* bytes as OTP-29 on the same
//! script, so the test tracks OTP if it shifts. Every spawned external program
//! is bounded by a hard wall timeout and the port is closed, so no external
//! procs leak.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

/// Write `body` as a `-noshell` escript, run it on OTP's `escript` and on
/// DREAM's `escript` subcommand, and assert byte-identical stdout + exit code.
fn assert_escript_matches(otp_root: &Path, label: &str, body: impl AsRef<[u8]>) {
    let script = support::tempfile(&format!("port-lifecycle-{label}"), ".escript", body);

    let mut otp_cmd = Command::new(otp_root.join("bin").join("escript"));
    otp_cmd.arg(&script);
    let otp = support::run_bounded(otp_cmd, Duration::from_secs(20));

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("escript")
        .arg(&script)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(dream_cmd, Duration::from_secs(40));

    assert!(!otp.timed_out, "[{label}] OTP escript timed out");
    assert!(
        !dream.timed_out,
        "[{label}] DREAM escript timed out; stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        otp.code(),
        0,
        "[{label}] OTP escript nonzero exit; stderr:\n{}",
        otp.stderr
    );
    assert_eq!(
        dream.code(),
        0,
        "[{label}] DREAM escript nonzero exit; stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, otp.stdout,
        "[{label}] port-lifecycle stdout diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        otp.stdout, dream.stdout
    );
}

/// `port_close/1` must NOT deliver `{Port, closed}` to the owner: after reading
/// the echoed data and closing the port, the owner mailbox is empty.
#[test]
fn port_close_bif_is_silent_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port_close_bif_is_silent_like_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "close",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, [binary, exit_status, use_stdio]),\n\
         \x20\x20\x20\x20port_command(P, <<\"abc\">>),\n\
         \x20\x20\x20\x20D = receive {P, {data, Bin}} -> Bin after 2000 -> timeout end,\n\
         \x20\x20\x20\x20io:format(\"data=~p~n\", [D]),\n\
         \x20\x20\x20\x20port_close(P),\n\
         \x20\x20\x20\x20Rest = drain(P, []),\n\
         \x20\x20\x20\x20io:format(\"after_close=~p~n\", [Rest]),\n\
         \x20\x20\x20\x20halt(0).\n\
         drain(P, Acc) -> receive {P, X} -> drain(P, [X | Acc]) after 300 -> lists:reverse(Acc) end.\n",
    );
}

/// The private close NIF returns a raw `badarg` atom for invalid and already
/// closed ports; the public wrapper raises on that sentinel.
#[test]
fn port_close_private_sentinel_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port_close_private_sentinel_matches_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "close-private",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20Catch = fun(F) -> try F() of V -> {ok, V} catch C:R -> {C, R} end end,\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio]),\n\
         \x20\x20\x20\x20Invalid = [erts_internal:port_close(0),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_close(dream_absent_port_18b),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20Catch(fun() -> erlang:port_close(0) end)],\n\
         \x20\x20\x20\x20Live = erts_internal:port_close(P),\n\
         \x20\x20\x20\x20Closed = erts_internal:port_close(P),\n\
         \x20\x20\x20\x20io:format(\"port_close=~p~n\", [{Invalid, Live, Closed}]),\n\
         \x20\x20\x20\x20halt(0).\n",
    );
}

/// The private open NIF returns option, name, and host error atoms before the
/// public wrapper maps them to exceptions.
#[test]
fn port_open_private_error_atoms_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port_open_private_error_atoms_match_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "open-private-errors",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20Catch = fun(F) -> try F() of V -> {ok, V} catch C:R -> {C, R} end end,\n\
         \x20\x20\x20\x20Name = {spawn_executable, \"/bin/cat\"},\n\
         \x20\x20\x20\x20Badopt = erts_internal:open_port(Name, [bogus]),\n\
         \x20\x20\x20\x20Priority = erts_internal:open_port(foo, [bogus]),\n\
         \x20\x20\x20\x20Badname = erts_internal:open_port(foo, []),\n\
         \x20\x20\x20\x20Missing = erts_internal:open_port({spawn_executable, \"/dream-no-such-port-program-54b\"}, []),\n\
         \x20\x20\x20\x20Public = Catch(fun() -> erlang:open_port(Name, [bogus]) end),\n\
         \x20\x20\x20\x20Opened = erts_internal:open_port(Name, [binary, use_stdio]),\n\
         \x20\x20\x20\x20P = case Opened of Ref when is_reference(Ref) -> receive {Ref, Port} -> Port end; Port -> Port end,\n\
         \x20\x20\x20\x20Live = erlang:is_port(P),\n\
         \x20\x20\x20\x20true = erlang:port_close(P),\n\
         \x20\x20\x20\x20io:format(\"port_open=~p~n\", [{Badopt, Priority, Badname, Missing, Public, Live}]),\n\
         \x20\x20\x20\x20halt(0).\n",
    );
}

/// `port_info(Port, registered_name)` on an unnamed port returns the bare `[]`,
/// not `{registered_name, []}`.
#[test]
fn port_info_registered_name_is_bare_nil_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port_info_registered_name_is_bare_nil_like_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "regname",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio]),\n\
         \x20\x20\x20\x20io:format(\"regname=~p~n\", [erlang:port_info(P, registered_name)]),\n\
         \x20\x20\x20\x20port_close(P),\n\
         \x20\x20\x20\x20halt(0).\n",
    );
}

/// The private port-info NIF returns sentinel atoms for a wrong target or
/// item, and `undefined` for an absent name or closed port before item checks.
/// The preloaded public wrappers translate error sentinels to `error:badarg`.
#[test]
fn port_info_private_sentinels_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port_info_private_sentinels_match_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "port-info-wrong-target",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20Catch = fun(F) -> try F() of V -> {ok, V} catch C:R -> {C, R} end end,\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio]),\n\
         \x20\x20\x20\x20Live = [erts_internal:port_info(P, 0),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_info(P, dream_unknown_info_item),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20Catch(fun() -> erlang:port_info(P, 0) end)],\n\
         \x20\x20\x20\x20port_close(P),\n\
         \x20\x20\x20\x20Closed = erts_internal:port_info(P, 0),\n\
         \x20\x20\x20\x20Raw = [erts_internal:port_info(0),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_info(0, id),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_info(0, 0),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_info(dream_port_info_absent_9b3e),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_info(dream_port_info_absent_9b3e, 0)],\n\
         \x20\x20\x20\x20Public = [Catch(fun() -> erlang:port_info(0) end),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20Catch(fun() -> erlang:port_info(0, id) end),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20Catch(fun() -> erlang:port_info(dream_port_info_absent_9b3e, 0) end)],\n\
         \x20\x20\x20\x20io:format(\"port_info_sentinels=~p~n\", [{Raw, Live, Closed, Public}]),\n\
         \x20\x20\x20\x20halt(0).\n",
    );
}

/// The private connect NIF returns a raw `badarg` atom for invalid handles or
/// owners. A valid call transfers the port's connected process and returns
/// `true`; the public wrapper raises for the sentinel.
#[test]
fn port_connect_private_sentinel_and_transfer_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: port_connect_private_sentinel_and_transfer_match_otp requires mise-pinned OTP"
        );
        return;
    };
    assert_escript_matches(
        &otp_root,
        "port-connect-private",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20Catch = fun(F) -> try F() of V -> {ok, V} catch C:R -> {C, R} end end,\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio]),\n\
         \x20\x20\x20\x20Child = spawn(fun() -> receive stop -> ok end end),\n\
         \x20\x20\x20\x20Invalid = [erts_internal:port_connect(0, self()),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_connect(dream_absent_port_93a, self()),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_connect(P, 0),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20Catch(fun() -> erlang:port_connect(0, self()) end)],\n\
         \x20\x20\x20\x20Connected = erts_internal:port_connect(P, Child),\n\
         \x20\x20\x20\x20OwnerChanged = erlang:port_info(P, connected) =:= {connected, Child},\n\
         \x20\x20\x20\x20erlang:port_close(P),\n\
         \x20\x20\x20\x20Closed = erts_internal:port_connect(P, self()),\n\
         \x20\x20\x20\x20Child ! stop,\n\
         \x20\x20\x20\x20io:format(\"port_connect=~p~n\", [{Invalid, Connected, OwnerChanged, Closed}]),\n\
         \x20\x20\x20\x20halt(0).\n",
    );
}

/// Registered port names work across the public and raw command surfaces, and
/// option errors keep OTP's public-versus-internal result contract. Combined
/// invalid inputs establish options-before-target and options-before-data.
#[test]
fn port_command_options_and_registered_names_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: port_command_options_and_registered_names_match_otp requires mise-pinned OTP"
        );
        return;
    };
    assert_escript_matches(
        &otp_root,
        "command_options",
        "#!/usr/bin/env escript\n\
         %%! -noshell -kernel logger_level none\n\
         main(_) ->\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio]),\n\
         \x20\x20\x20\x20true = register(named_cat_port, P),\n\
         \x20\x20\x20\x20Public = [port_command(named_cat_port, <<\"a\">>, []),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20capture(fun() -> port_command(named_cat_port, <<\"x\">>, [bogus]) end),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20capture(fun() -> port_command(named_cat_port, <<\"x\">>, [nosuspend | bogus]) end),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20capture(fun() -> port_command(named_cat_port, <<\"x\">>, [force]) end),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20port_command(named_cat_port, <<\"b\">>, [nosuspend])],\n\
         \x20\x20\x20\x20Raw = [erts_internal:port_command(named_cat_port, <<\"x\">>, [bogus]),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_command(named_cat_port, <<\"x\">>, [nosuspend | bogus]),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_command(named_cat_port, <<\"x\">>, [force])],\n\
         \x20\x20\x20\x20Ordering = [erts_internal:port_command(0, 7, [bogus]),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_command(0, 7, []),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_command(P, 7, [bogus]),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20erts_internal:port_command(P, 7, [force])],\n\
         \x20\x20\x20\x20Info = [erlang:port_info(P, registered_name),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20erlang:port_info(named_cat_port, registered_name),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20lists:keyfind(registered_name, 1, erlang:port_info(P))],\n\
         \x20\x20\x20\x20io:format(\"public=~p raw=~p ordering=~p info=~p~n\", [Public, Raw, Ordering, Info]),\n\
         \x20\x20\x20\x20true = port_close(named_cat_port),\n\
         \x20\x20\x20\x20undefined = whereis(named_cat_port),\n\
         \x20\x20\x20\x20P2 = open_port({spawn_executable, \"/bin/cat\"}, []),\n\
         \x20\x20\x20\x20true = register(named_cat_port, P2),\n\
         \x20\x20\x20\x20true = port_close(P2),\n\
         \x20\x20\x20\x20P3 = open_port({spawn_executable, \"/bin/cat\"}, []),\n\
         \x20\x20\x20\x20true = register(bang_close_port, P3),\n\
         \x20\x20\x20\x20P3 ! {self(), close},\n\
         \x20\x20\x20\x20receive {P3, closed} -> ok after 1500 -> erlang:error(close_timeout) end,\n\
         \x20\x20\x20\x20undefined = whereis(bang_close_port),\n\
         \x20\x20\x20\x20halt(0).\n\
         capture(Fun) -> try Fun() catch error:Reason -> Reason end.\n",
    );
}

/// `port_command/2` accepts precisely OTP's byte-oriented iodata grammar.
///
/// Each valid case traverses the registered BIF and a real `/bin/cat` port, so
/// the assertion covers flattening and write ordering together. Each invalid
/// case then writes a marker through the same still-live port. Seeing only the
/// marker proves the rejected iodata emitted no prefix before `badarg`.
#[test]
fn port_command_iodata_grammar_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port_command_iodata_grammar_matches_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "command_iodata",
        "#!/usr/bin/env escript\n\
         %%! -noshell -kernel logger_level none\n\
         main(_) ->\n\
         \x20\x20\x20\x20AlignedBacking = <<0, (binary:copy(<<$a>>, 80))/binary, 0>>,\n\
         \x20\x20\x20\x20Aligned = binary:part(AlignedBacking, 1, 80),\n\
         \x20\x20\x20\x20UnalignedPayload = binary:copy(<<$u>>, 80),\n\
         \x20\x20\x20\x20UnalignedBacking = <<0:3, UnalignedPayload/binary, 0:5>>,\n\
         \x20\x20\x20\x20<<_:3, Unaligned:640/bits, _:5>> = UnalignedBacking,\n\
         \x20\x20\x20\x20Valid = [valid(binary_root, <<\"root\">>, <<\"root\">>),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20valid(nested, [<<\"ne\">>, [115, <<\"t\">>]], <<\"nest\">>),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20valid(binary_improper_tail, [65 | <<\"tail\">>], <<\"Atail\">>),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20valid(aligned_sub_binary, Aligned, binary:copy(<<$a>>, 80)),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20valid(unaligned_whole_bytes, Unaligned, UnalignedPayload)],\n\
         \x20\x20\x20\x20Invalid = [invalid(integer_root, 65),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20invalid(integer_improper_tail, [65 | 66]),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20invalid(partial_bitstring, <<1:1>>)],\n\
         \x20\x20\x20\x20io:format(\"valid=~p~ninvalid=~p~n\", [Valid, Invalid]),\n\
         \x20\x20\x20\x20halt(0).\n\
         open_cat() ->\n\
         \x20\x20\x20\x20open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio]).\n\
         valid(Label, Data, Expected) ->\n\
         \x20\x20\x20\x20P = open_cat(),\n\
         \x20\x20\x20\x20Result = capture(fun() -> port_command(P, Data) end),\n\
         \x20\x20\x20\x20Echo = receive_bytes(P, byte_size(Expected), <<>>),\n\
         \x20\x20\x20\x20true = port_close(P),\n\
         \x20\x20\x20\x20{Label, Result, Echo =:= Expected}.\n\
         invalid(Label, Data) ->\n\
         \x20\x20\x20\x20P = open_cat(),\n\
         \x20\x20\x20\x20Result = capture(fun() -> port_command(P, Data) end),\n\
         \x20\x20\x20\x20true = port_command(P, <<\"ok\">>),\n\
         \x20\x20\x20\x20Echo = receive_bytes(P, 2, <<>>),\n\
         \x20\x20\x20\x20true = port_close(P),\n\
         \x20\x20\x20\x20{Label, Result, Echo}.\n\
         receive_bytes(_P, Size, Acc) when byte_size(Acc) >= Size -> Acc;\n\
         receive_bytes(P, Size, Acc) ->\n\
         \x20\x20\x20\x20receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, {data, Chunk}} when is_binary(Chunk) ->\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20receive_bytes(P, Size, <<Acc/binary, Chunk/binary>>)\n\
         \x20\x20\x20\x20after 2000 -> timeout\n\
         \x20\x20\x20\x20end.\n\
         capture(Fun) ->\n\
         \x20\x20\x20\x20try Fun() of Value -> {ok, Value}\n\
         \x20\x20\x20\x20catch Class:Reason -> {Class, Reason}\n\
         \x20\x20\x20\x20end.\n",
    );
}

/// OS-process ports have no synchronous driver callbacks. The internal BIFs
/// return a sentinel while the public wrappers raise.
#[test]
fn unsupported_driver_control_and_call_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: unsupported_driver_control_and_call_match_otp requires mise-pinned OTP");
        return;
    };
    let mut script = b"#!/usr/bin/env escript\n%%\n%%! -noshell\n".to_vec();
    script.extend_from_slice(dreamvm_test_support::fixtures::fixture_bytes(
        "port_driver_callbacks_probe",
    ));
    assert_escript_matches(&otp_root, "driver_callbacks", script);
}

/// A trapping owner receives `{'EXIT', Port, Reason}` when the port's external
/// program exits: the port<->owner link from `open_port/2` propagates the exit
/// signal. Regression guard against the silent-close fix.
#[test]
fn port_death_propagates_link_exit_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port_death_propagates_link_exit_like_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "linkexit",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20process_flag(trap_exit, true),\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/sh\"}, [exit_status, use_stdio, {args, [\"-c\", \"exit 3\"]}]),\n\
         \x20\x20\x20\x20true = register(natural_exit_port, P),\n\
         \x20\x20\x20\x20Msgs = collect(P, [], 2),\n\
         \x20\x20\x20\x20undefined = whereis(natural_exit_port),\n\
         \x20\x20\x20\x20P2 = open_port({spawn_executable, \"/bin/cat\"}, []),\n\
         \x20\x20\x20\x20true = register(natural_exit_port, P2),\n\
         \x20\x20\x20\x20true = port_close(P2),\n\
         \x20\x20\x20\x20io:format(\"msgs=~p~n\", [Msgs]),\n\
         \x20\x20\x20\x20halt(0).\n\
         collect(_P, Acc, 0) -> lists:reverse(Acc);\n\
         collect(P, Acc, N) ->\n\
         \x20\x20\x20\x20receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, {exit_status, S}} -> collect(P, [{exit_status, S} | Acc], N - 1);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{'EXIT', P, R} -> collect(P, [{exit_signal, R} | Acc], N - 1)\n\
         \x20\x20\x20\x20after 1500 -> lists:reverse(Acc)\n\
         \x20\x20\x20\x20end.\n",
    );
}

/// A name registered to a port is released when the owning process exits and
/// scheduler cleanup closes that port.
#[test]
fn owner_exit_releases_registered_port_name_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: owner_exit_releases_registered_port_name_like_otp requires mise-pinned OTP"
        );
        return;
    };
    assert_escript_matches(
        &otp_root,
        "owner_name_cleanup",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20Parent = self(),\n\
         \x20\x20\x20\x20{Owner, Ref} = spawn_monitor(fun() ->\n\
         \x20\x20\x20\x20\x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, []),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20true = register(owner_exit_port, P),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20Parent ! ready,\n\
         \x20\x20\x20\x20\x20\x20\x20\x20receive stop -> ok end\n\
         \x20\x20\x20\x20end),\n\
         \x20\x20\x20\x20receive ready -> ok after 1500 -> erlang:error(ready_timeout) end,\n\
         \x20\x20\x20\x20exit(Owner, kill),\n\
         \x20\x20\x20\x20receive {'DOWN', Ref, process, Owner, killed} -> ok\n\
         \x20\x20\x20\x20after 1500 -> erlang:error(down_timeout) end,\n\
         \x20\x20\x20\x20undefined = whereis(owner_exit_port),\n\
         \x20\x20\x20\x20P2 = open_port({spawn_executable, \"/bin/cat\"}, []),\n\
         \x20\x20\x20\x20true = register(owner_exit_port, P2),\n\
         \x20\x20\x20\x20true = port_close(P2),\n\
         \x20\x20\x20\x20{TraceOwner, TraceRef} = spawn_monitor(fun() ->\n\
         \x20\x20\x20\x20\x20\x20\x20\x20TracePort = (dbg:trace_port(ip, 0))(),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20true = register(owner_trace_port, TracePort),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20Parent ! trace_ready,\n\
         \x20\x20\x20\x20\x20\x20\x20\x20receive stop -> ok end\n\
         \x20\x20\x20\x20end),\n\
         \x20\x20\x20\x20receive trace_ready -> ok after 1500 -> erlang:error(trace_ready_timeout) end,\n\
         \x20\x20\x20\x20exit(TraceOwner, kill),\n\
         \x20\x20\x20\x20receive {'DOWN', TraceRef, process, TraceOwner, killed} -> ok\n\
         \x20\x20\x20\x20after 1500 -> erlang:error(trace_down_timeout) end,\n\
         \x20\x20\x20\x20undefined = whereis(owner_trace_port),\n\
         \x20\x20\x20\x20io:format(\"released=true~n\"),\n\
         \x20\x20\x20\x20halt(0).\n",
    );
}

/// Closing the child data descriptors reports EOF / normal port exit before
/// the child itself exits unless `exit_status` was requested. With
/// `exit_status`, status remains ordered before EOF.
#[test]
fn pipe_eof_waits_for_child_only_when_exit_status_is_requested() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: pipe_eof_waits_for_child_only_when_exit_status_is_requested requires mise-pinned OTP"
        );
        return;
    };
    assert_escript_matches(
        &otp_root,
        "eof_timing",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20process_flag(trap_exit, true),\n\
         \x20\x20\x20\x20Command = \"exec 1>&- 2>&-; sleep 2\",\n\
         \x20\x20\x20\x20Base = [binary, stderr_to_stdout, {args, [\"-c\", Command]}],\n\
         \x20\x20\x20\x20PEof = open_port({spawn_executable, \"/bin/sh\"}, [eof | Base]),\n\
         \x20\x20\x20\x20PExit = open_port({spawn_executable, \"/bin/sh\"}, Base),\n\
         \x20\x20\x20\x20EofEarly = receive {PEof, eof} -> true after 500 -> false end,\n\
         \x20\x20\x20\x20ExitEarly = receive {'EXIT', PExit, normal} -> true after 500 -> false end,\n\
         \x20\x20\x20\x20io:format(\"without_status={~p,~p}~n\", [EofEarly, ExitEarly]),\n\
         \x20\x20\x20\x20PStatus = open_port({spawn_executable, \"/bin/sh\"}, [eof, exit_status | Base]),\n\
         \x20\x20\x20\x20StatusEarly = receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{PStatus, Message} -> {early, Message}\n\
         \x20\x20\x20\x20after 500 -> none\n\
         \x20\x20\x20\x20end,\n\
         \x20\x20\x20\x20StatusTail = collect_status(PStatus, [], 2),\n\
         \x20\x20\x20\x20io:format(\"with_status={~p,~p}~n\", [StatusEarly, StatusTail]),\n\
         \x20\x20\x20timer:sleep(2100),\n\
         \x20\x20\x20case erlang:port_info(PEof) of undefined -> ok; _ -> port_close(PEof) end,\n\
         \x20\x20\x20halt(0).\n\
         collect_status(_P, Acc, 0) -> lists:reverse(Acc);\n\
         collect_status(P, Acc, N) ->\n\
         \x20\x20\x20\x20receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, {exit_status, S}} -> collect_status(P, [{exit_status, S} | Acc], N - 1);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, eof} -> collect_status(P, [eof | Acc], N - 1)\n\
         %% The child sleeps for two seconds. The first 500 ms receive above
         %% proves no completion is reported while it is alive; allow enough
         %% time here to observe and order both completion messages.
         \x20\x20\x20\x20after 3000 -> lists:reverse(Acc)\n\
         \x20\x20\x20\x20end.\n",
    );
}

/// A port without `eof` ends in the driver callback that reports its last
/// output and exit status (`driver_report_exit`, then `driver_failure_eof`), so
/// a process that has received `{Port, {exit_status, S}}` finds the port gone.
/// Repeated, because DREAM's reader thread races the receiver.
#[test]
fn a_port_is_gone_once_its_exit_status_arrives_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: a_port_is_gone_once_its_exit_status_arrives_like_otp requires mise OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "gone_at_exit_status",
        r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    process_flag(trap_exit, true),
    Runs = [run(Cmd, Opts) || _ <- lists:seq(1, 25),
                              {Cmd, Opts} <- [{"exit 3", []}, {"echo hi; exit 3", [{line, 80}]}]],
    io:format("~p~n", [lists:usort(Runs)]),
    halt(0).
run(Cmd, Opts) ->
    P = open_port({spawn_executable, "/bin/sh"}, [exit_status, {args, ["-c", Cmd]} | Opts]),
    Msgs = collect(P),
    Info = erlang:port_info(P, connected),
    Close = try port_close(P) catch error:Reason -> Reason end,
    Exit = receive {'EXIT', P, Why} -> Why after 1000 -> none end,
    {Cmd, Msgs, Info, Close, Exit}.
collect(P) ->
    receive
        {P, {exit_status, S}} -> [{exit_status, S}];
        {P, {data, D}} -> [D | collect(P)]
    after 2000 -> [timeout]
    end.
"#,
    );
}

/// OTP reports an optional exit status before flushing the final partial line.
/// The EOF flush still honours the configured line length, including a held
/// trailing carriage return.
#[test]
fn exit_status_precedes_bounded_trailing_line_units() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: exit_status_precedes_bounded_trailing_line_units requires mise-pinned OTP"
        );
        return;
    };
    assert_escript_matches(
        &otp_root,
        "line_eof_order",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20Partial = \"printf 'ok\\nabc\\r'\",\n\
         \x20\x20\x20\x20Base = [binary, eof, stderr_to_stdout, {line, 3}],\n\
         \x20\x20\x20\x20Slow = Partial ++ \"; exec 1>&- 2>&-; sleep 2\",\n\
         \x20\x20\x20\x20PImmediate = open_port({spawn_executable, \"/bin/sh\"}, [{args, [\"-c\", Slow]} | Base]),\n\
         \x20\x20\x20\x20io:format(\"without_status=~p~n\", [collect_early(PImmediate, [], 4)]),\n\
         \x20\x20\x20\x20case erlang:port_info(PImmediate) of undefined -> ok; _ -> port_close(PImmediate) end,\n\
         \x20\x20\x20\x20Opts = [exit_status, {args, [\"-c\", Partial]} | Base],\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/sh\"}, Opts),\n\
         \x20\x20\x20\x20io:format(\"with_status=~p~n\", [collect(P, [], 5)]),\n\
         \x20\x20\x20\x20timer:sleep(2100),\n\
         \x20\x20\x20\x20halt(0).\n\
         collect_early(_P, Acc, 0) -> lists:reverse(Acc);\n\
         collect_early(P, Acc, N) ->\n\
         \x20\x20\x20\x20receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, {data, Unit}} -> collect_early(P, [{data, Unit} | Acc], N - 1);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, eof} -> collect_early(P, [eof | Acc], N - 1)\n\
         \x20\x20\x20\x20after 500 -> lists:reverse(Acc)\n\
         \x20\x20\x20\x20end.\n\
         collect(_P, Acc, 0) -> lists:reverse(Acc);\n\
         collect(P, Acc, N) ->\n\
         \x20\x20\x20\x20receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, {data, Unit}} -> collect(P, [{data, Unit} | Acc], N - 1);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, {exit_status, S}} -> collect(P, [{exit_status, S} | Acc], N - 1);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{P, eof} -> collect(P, [eof | Acc], N - 1)\n\
         \x20\x20\x20\x20after 1500 -> lists:reverse(Acc)\n\
         \x20\x20\x20\x20end.\n",
    );
}

/// `Port ! {Owner, {command, Data}}` on a BUSY port must suspend its sender.
///
/// OTP's `do_send` port branch answers `ERTS_PORT_OP_BUSY` by suspending the
/// sender on the port and yielding the send, with nothing written
/// (`erts/emulator/beam/bif.c:2566-2570`):
///
/// ```text
/// case ERTS_PORT_OP_BUSY:
///     /* Nothing has been sent */
///     if (suspend)
///         erts_suspend(p, ERTS_PROC_LOCK_MAIN, pt);
///     return SEND_YIELD;
/// ```
///
/// The writer below uses the bang operator. `erlang:send/2,3` reach the same
/// `do_send` port branch, and the companion resume test drives all three forms.
///
/// The probe floods a port whose child never reads (`/bin/sleep`), so the
/// child's stdin pipe fills, the port's output queue stays over its high
/// watermark, and the port stays busy. A writer that honours back-pressure
/// cannot finish; one that does not, finishes at memory speed. Asserting on the
/// writer's COMPLETION keeps this deterministic; the parked writer's status is
/// read after the wait and must be `suspended`, as in OTP.
///
/// DREAM used to throw the write's parking trap away in the bang-op arm
/// (`BangOpResult::CommandWritten`), so a flooding writer ran at full speed and
/// the port's busy state was invisible from BEAM: `flood=finished`,
/// `alive=false` against OTP's `flood=still_writing`, `alive=true`.
#[test]
fn busy_port_suspends_a_bang_op_sender_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: busy_port_suspends_a_bang_op_sender_like_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "busy-port-suspend",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20Parent = self(),\n\
         \x20\x20\x20\x20W = spawn(fun() -> writer(Parent) end),\n\
         \x20\x20\x20\x20R = receive done -> finished after 1000 -> still_writing end,\n\
         \x20\x20\x20\x20io:format(\"flood=~p~n\", [R]),\n\
         \x20\x20\x20\x20io:format(\"alive=~p~n\", [is_process_alive(W)]),\n\
         \x20\x20\x20\x20io:format(\"status=~p~n\", [process_info(W, status)]),\n\
         \x20\x20\x20\x20halt(0).\n\
         writer(Parent) ->\n\
         \x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/sleep\"},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20[{args, [\"3\"]}, use_stdio, binary,\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20{busy_limits_port, {1024, 4096}}]),\n\
         \x20\x20\x20\x20flood(P, 64),\n\
         \x20\x20\x20\x20Parent ! done.\n\
         flood(_, 0) -> ok;\n\
         flood(P, N) ->\n\
         \x20\x20\x20\x20P ! {self(), {command, <<0:65536>>}},\n\
         \x20\x20\x20\x20flood(P, N - 1).\n",
    );
}

/// A sender resumed from a busy-port suspend must still complete its command
/// and still evaluate to what OTP says a port send evaluates to.
///
/// The companion to `busy_port_suspends_a_bang_op_sender_like_otp`: that one
/// proves the writer stops; this one pins what a send evaluates to and that
/// the flood completes. The port's child DOES read (`cat > /dev/null`) and the
/// high watermark is two bytes, so nearly every command in the flood takes the
/// busy path. Every send must yield the message for `Port ! Msg` and
/// `erlang:send/2` and `ok` for `erlang:send/3`; the value has to survive a
/// park that resolves off the scheduler thread.
///
/// This is a ratchet rather than a discriminator: the sink discards payloads
/// and the probe observes only completion and the send's return values, not
/// the parking itself. It is here so a later rewrite of the park cannot wedge
/// the writer or hand back the trap's own `true` in place of the send's value.
#[test]
fn a_resumed_busy_port_sender_keeps_its_value_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: a_resumed_busy_port_sender_keeps_its_value_like_otp requires mise-pinned OTP"
        );
        return;
    };
    assert_escript_matches(
        &otp_root,
        "busy-port-resume",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20io:format(\"bang=~p~n\", [probe(fun(P, M) -> P ! M end)]),\n\
         \x20\x20\x20\x20io:format(\"send2=~p~n\", [probe(fun(P, M) -> erlang:send(P, M) end)]),\n\
         \x20\x20\x20\x20io:format(\"send3=~p~n\", [probe(fun(P, M) -> tail3(P, M) end)]),\n\
         \x20\x20\x20\x20halt(0).\n\
         tail3(P, M) -> erlang:send(P, M, []).\n\
         probe(Send) ->\n\
         \x20\x20\x20\x20Parent = self(),\n\
         \x20\x20\x20\x20spawn(fun() ->\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20P = open_port({spawn, \"cat > /dev/null\"},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20[use_stdio, binary, {busy_limits_port, {1, 2}}]),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20Parent ! {done, flood(P, Send, 24, [])}\n\
         \x20\x20\x20\x20\x20\x20\x20\x20end),\n\
         \x20\x20\x20\x20receive {done, Vals} -> Vals after 15000 -> timeout end.\n\
         flood(_, _, 0, Acc) -> lists:usort(Acc);\n\
         flood(P, Send, N, Acc) ->\n\
         \x20\x20\x20\x20M = {self(), {command, <<\"payload\">>}},\n\
         \x20\x20\x20\x20flood(P, Send, N - 1, [classify(Send(P, M), M) | Acc]).\n\
         classify(V, M) when V =:= M -> msg;\n\
         classify(ok, _) -> ok;\n\
         classify(V, _) -> {unexpected, V}.\n",
    );
}

/// The `busy_limits_port` / `busy_limits_msgq` watermark band spans a whole
/// machine word, so most legal values are bignums rather than small integers.
///
/// OTP reads each watermark with `term_to_Uint` (`big.c:2312`), which takes a
/// non-negative small OR a non-negative bignum of at most one machine word,
/// and then bounds it by `ERL_DRV_BUSY_MSGQ_LIM_MIN` / `_LIM_MAX`
/// (`erl_driver.h:320-323`, where `_DISABLED` is `~0` and `_LIM_MAX` is one
/// below it). This pins all six edges of that band in both directions --
/// `0` refused, `1` accepted, `(1 bsl 64) - 2` accepted, `(1 bsl 64) - 1`
/// (the `disabled` sentinel spelled as an integer) refused, a negative
/// refused, and a reversed pair silently clamped rather than refused -- plus
/// the `disabled` atom as the control. The numeric edges assume a 64-bit
/// host, which is the only word size DREAM and the pinned OTP run on here;
/// `_LIM_MAX` is word-size dependent, so a 32-bit oracle would need the
/// 32-bit endpoints.
///
/// DREAM used to read only the small-integer arm, whose ceiling is `2^60 - 1`,
/// so every watermark above that was refused as `badarg`.
#[test]
fn busy_limit_watermark_band_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: busy_limit_watermark_band_matches_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "busy-limits",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20Max = (1 bsl 64) - 2,\n\
         \x20\x20\x20\x20Sentinel = (1 bsl 64) - 1,\n\
         \x20\x20\x20\x20Cases = [{\"disabled\", disabled},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20{\"below_min\", {0, 4096}},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20{\"min\", {1, 1}},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20{\"max\", {Max, Max}},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20{\"above_max\", {Sentinel, Sentinel}},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20{\"negative\", {-1, 4096}},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20{\"reversed\", {4096, 1024}}],\n\
         \x20\x20\x20\x20[io:format(\"~w_~s=~p~n\", [Key, Label, probe(Key, Value)])\n\
         \x20\x20\x20\x20\x20|| Key <- [busy_limits_port, busy_limits_msgq], {Label, Value} <- Cases],\n\
         \x20\x20\x20\x20halt(0).\n\
         probe(Key, Value) ->\n\
         \x20\x20\x20\x20try open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio, {Key, Value}]) of\n\
         \x20\x20\x20\x20\x20\x20\x20\x20P -> port_close(P), accepted\n\
         \x20\x20\x20\x20catch C:E -> {C, E} end.\n",
    );
}

/// `erlang:unlink/1` and `erlang:exit/2` accept a PORT, and the port's exit
/// travels over the open-time owner link and nowhere else.
///
/// `open_port` links the owner to the port atomically
/// (`erts/emulator/beam/erl_bif_port.c` lines 92-100 build both halves).
/// `bif.c::unlink_1` has an `is_internal_port` arm that takes that link back
/// out and returns `true` -- whether a link was there or not, and whether the
/// port is alive or not. `bif.c::send_exit_signal_bif` (behind `exit_2`) has an
/// `is_internal_port(id)` arm that routes the target through `erts_port_exit`
/// and likewise always answers `true`.
///
/// DREAM answered `badarg` to both, because their bodies see only the
/// `ProcessTable` and fell through to its `_ => badarg` arm.
///
/// This is the pair OTP's own test system uses to stop a build it has finished
/// reading without dying alongside it -- `ts_make:get_port_data/3` answers
/// `{Port, eof}` with `unlink(Port), exit(Port, die)` -- so the `badarg` failed
/// `init_per_suite` for every Common Test suite whose data directory ships C
/// sources.
///
/// Three contracts beyond "does not raise":
///
/// - **`kill` is rewritten to `killed`** on the way out, once, for both the
///   link and the monitor walk (`io.c:3850`,
///   `modified_reason = (reason == am_kill) ? am_killed : reason;`). A port
///   exit is therefore always trappable, unlike `exit(Pid, kill)`.
/// - **`normal` is not special.** `exit_2` reaches `erts_deliver_port_exit`
///   with `drop_normal` clear, so `exit(Port, normal)` kills the port and
///   delivers `normal` over the link.
/// - **A port monitor observes the same reason as the link**, because
///   `pectxt.reason` is assigned once before both walks.
///
/// `exit_signal/2` is the same call for a port: `exit_2` and `exit_signal_2`
/// both reach `send_exit_signal_bif`, differing only in the `exit2` flag,
/// which the port branch never reads.
#[test]
fn unlink_and_exit_accept_a_port_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: unlink_and_exit_accept_a_port_like_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "port-signal",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20process_flag(trap_exit, true),\n\
         \x20\x20\x20\x20U = open(),\n\
         \x20\x20\x20\x20io:format(\"links_open=~p~n\", [erlang:port_info(U, links) =:= {links, [self()]}]),\n\
         \x20\x20\x20\x20io:format(\"unlink=~p~n\", [erlang:unlink(U)]),\n\
         \x20\x20\x20\x20io:format(\"links_unlinked=~p~n\", [erlang:port_info(U, links)]),\n\
         \x20\x20\x20\x20io:format(\"exit_unlinked=~p~n\", [erlang:exit(U, die)]),\n\
         \x20\x20\x20\x20io:format(\"unlinked_mail=~p dead=~p~n\", [drain(U), erlang:port_info(U)]),\n\
         \x20\x20\x20\x20L = open(),\n\
         \x20\x20\x20\x20io:format(\"exit_linked=~p~n\", [erlang:exit(L, die)]),\n\
         \x20\x20\x20\x20io:format(\"linked_mail=~p dead=~p~n\", [drain(L), erlang:port_info(L)]),\n\
         \x20\x20\x20\x20K = open(),\n\
         \x20\x20\x20\x20io:format(\"exit_kill=~p~n\", [erlang:exit(K, kill)]),\n\
         \x20\x20\x20\x20io:format(\"kill_mail=~p~n\", [drain(K)]),\n\
         \x20\x20\x20\x20N = open(),\n\
         \x20\x20\x20\x20io:format(\"exit_normal=~p~n\", [erlang:exit(N, normal)]),\n\
         \x20\x20\x20\x20io:format(\"normal_mail=~p dead=~p~n\", [drain(N), erlang:port_info(N)]),\n\
         \x20\x20\x20\x20M = open(),\n\
         \x20\x20\x20\x20_ = erlang:monitor(port, M),\n\
         \x20\x20\x20\x20io:format(\"exit_monitored=~p~n\", [erlang:exit(M, boom)]),\n\
         \x20\x20\x20\x20io:format(\"monitored_mail=~p~n\", [drain(M)]),\n\
         \x20\x20\x20\x20D = open(),\n\
         \x20\x20\x20\x20true = erlang:port_close(D),\n\
         \x20\x20\x20\x20_ = drain(D),\n\
         \x20\x20\x20\x20io:format(\"exit_dead=~p unlink_dead=~p mail=~p~n\",\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20[erlang:exit(D, die), erlang:unlink(D), drain(D)]),\n\
         \x20\x20\x20\x20io:format(\"unlink_twice=~p~n\", [[erlang:unlink(open_and_close()) || _ <- [1, 2]]]),\n\
         \x20\x20\x20\x20S = open(),\n\
         \x20\x20\x20\x20io:format(\"exit_signal2=~p~n\", [erlang:exit_signal(S, die)]),\n\
         \x20\x20\x20\x20io:format(\"exit_signal2_mail=~p dead=~p~n\", [drain(S), erlang:port_info(S)]),\n\
         \x20\x20\x20\x20halt(0).\n\
         open() -> open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio]).\n\
         open_and_close() ->\n\
         \x20\x20\x20\x20P = open(),\n\
         \x20\x20\x20\x20true = erlang:port_close(P),\n\
         \x20\x20\x20\x20P.\n\
         drain(P) -> lists:sort(drain(P, [])).\n\
         drain(P, Acc) ->\n\
         \x20\x20\x20\x20receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{'EXIT', Q, R} when Q =:= P -> drain(P, [{'EXIT', thePort, R} | Acc]);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{'DOWN', _, port, Q, R} when Q =:= P -> drain(P, [{'DOWN', thePort, R} | Acc]);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{'EXIT', Q, R} when is_port(Q) -> drain(P, [{'EXIT', aPort, R} | Acc]);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20Other -> drain(P, [Other | Acc])\n\
         \x20\x20\x20\x20after 400 -> Acc\n\
         \x20\x20\x20\x20end.\n\
         ",
    );
}

/// A port exit reaches a process only over a link that is still there.
///
/// The half a `badarg` probe cannot see: DREAM delivered the natural-EOF port
/// exit to the owner unconditionally, with no link check, so a fix that only
/// taught `unlink/1` to accept a port would have left the `unlink(Port)` half
/// of `ts_make`'s idiom cosmetic. OTP propagates a port's death by walking
/// `ERTS_P_LINKS(prt)` in `erts_deliver_port_exit`, and `unlink/1` emptied that
/// tree.
///
/// The non-trapping arms pin the other side of the same signal: an owner that
/// does not trap dies of the reason its own port carried (`killed` for a
/// `kill`), and an owner that unlinked first survives.
///
/// The natural-exit child parks on its first stdin line, so the `eof_unlinked`
/// arm observes `unlink/1` on a port that is still alive; releasing the line
/// afterwards lets the port die with its exit deliverable only over links
/// that are still in place.
#[test]
fn port_exit_reaches_only_a_live_link_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port_exit_reaches_only_a_live_link_like_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "port-signal-link",
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20\x20\x20\x20process_flag(trap_exit, true),\n\
         \x20\x20\x20\x20E = eof_port(),\n\
         \x20\x20\x20\x20erlang:port_command(E, <<\"release\\n\">>),\n\
         \x20\x20\x20\x20io:format(\"eof_linked=~p~n\", [drain(E)]),\n\
         \x20\x20\x20\x20U = eof_port(),\n\
         \x20\x20\x20\x20true = erlang:unlink(U),\n\
         \x20\x20\x20\x20%% The child is still parked on stdin here, so the unlink\n\
         \x20\x20\x20\x20%% lands on a live port; releasing the line lets it exit.\n\
         \x20\x20\x20\x20erlang:port_command(U, <<\"release\\n\">>),\n\
         \x20\x20\x20\x20io:format(\"eof_unlinked=~p~n\", [drain(U)]),\n\
         \x20\x20\x20\x20io:format(\"untrapped_linked=~p~n\", [owner_fate(fun(P) -> erlang:exit(P, boom) end)]),\n\
         \x20\x20\x20\x20io:format(\"untrapped_kill=~p~n\", [owner_fate(fun(P) -> erlang:exit(P, kill) end)]),\n\
         \x20\x20\x20\x20io:format(\"untrapped_unlinked=~p~n\",\n\
         \x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20\x20[owner_fate(fun(P) -> true = erlang:unlink(P), erlang:exit(P, boom) end)]),\n\
         \x20\x20\x20\x20halt(0).\n\
          eof_port() ->\n\
          \x20\x20\x20\x20open_port({spawn_executable, \"/bin/sh\"},\n\
          \x20\x20\x20\x20\x20\x20\x20\x20[binary, use_stdio, {args, [\"-c\", \"read _; exit 0\"]}]).\n\
         owner_fate(Act) ->\n\
         \x20\x20\x20\x20Parent = self(),\n\
         \x20\x20\x20\x20{_, Ref} = spawn_monitor(fun() ->\n\
         \x20\x20\x20\x20\x20\x20\x20\x20P = open_port({spawn_executable, \"/bin/cat\"}, [binary, use_stdio]),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20Act(P),\n\
         \x20\x20\x20\x20\x20\x20\x20\x20Parent ! {alive, self()},\n\
         \x20\x20\x20\x20\x20\x20\x20\x20receive after 400 -> ok end\n\
         \x20\x20\x20\x20end),\n\
         \x20\x20\x20\x20receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{'DOWN', Ref, process, _, R} -> {died, R}\n\
         \x20\x20\x20\x20after 1500 -> {survived, receive {alive, _} -> yes after 0 -> no end}\n\
         \x20\x20\x20\x20end.\n\
         drain(P) -> lists:sort(drain(P, [])).\n\
         drain(P, Acc) ->\n\
         \x20\x20\x20\x20receive\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{'EXIT', Q, R} when Q =:= P -> drain(P, [{'EXIT', thePort, R} | Acc]);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{Q, {data, D}} when Q =:= P -> drain(P, [{data, D} | Acc]);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20{Q, X} when Q =:= P -> drain(P, [{thePort, X} | Acc]);\n\
         \x20\x20\x20\x20\x20\x20\x20\x20Other -> drain(P, [Other | Acc])\n\
         \x20\x20\x20\x20after 600 -> Acc\n\
         \x20\x20\x20\x20end.\n\
         ",
    );
}

/// Each scheduler's caller observes both original live port identities, not
/// just the descriptors in its local table. Explicit owners keep both ports
/// alive until all snapshots and real echo operations have completed.
#[test]
fn ports_lists_live_identities_across_scheduler_homes() {
    let Some(otp_root) = support::otp_root() else {
        return;
    };
    assert_escript_matches(
        &otp_root,
        "node-wide-enumeration",
        r#"#!/usr/bin/env escript
%%! -noshell +S 2:2
main(_) ->
    Parent = self(),
    {Runner, Ref} = spawn_opt(fun() -> run(Parent) end, [{scheduler, 1}, monitor]),
    receive
        {result, Runner, Result} -> io:format("ports=~p~n", [Result]);
        {'DOWN', Ref, process, Runner, Reason} -> error({runner_failed, Reason})
    after 5000 -> error(result_timeout)
    end,
    receive {'DOWN', Ref, process, Runner, normal} -> ok
    after 5000 -> error(runner_timeout)
    end.

run(Parent) ->
    Self = self(),
    A = spawn_opt(fun() -> owner(Self) end, [{scheduler, 1}]),
    B = spawn_opt(fun() -> owner(Self) end, [{scheduler, 2}]),
    PA = receive {opened, A, PortA} -> PortA after 2000 -> error(open_a_timeout) end,
    PB = receive {opened, B, PortB} -> PortB after 2000 -> error(open_b_timeout) end,
    Before = membership(PA, PB),
    A ! {inspect, PA, PB},
    B ! {inspect, PA, PB},
    RA = receive {inspected, A, ValueA} -> ValueA after 2000 -> error(inspect_a_timeout) end,
    RB = receive {inspected, B, ValueB} -> ValueB after 2000 -> error(inspect_b_timeout) end,
    A ! close,
    receive {closed, A} -> ok after 2000 -> error(close_a_timeout) end,
    AfterA = membership(PA, PB),
    B ! close,
    receive {closed, B} -> ok after 2000 -> error(close_b_timeout) end,
    AfterB = membership(PA, PB),
    Parent ! {result, Self, {is_port(PA), is_port(PB), PA =/= PB,
                             Before, RA, RB, AfterA, AfterB}}.

membership(A, B) ->
    Ports = erlang:ports(),
    {lists:member(A, Ports), lists:member(B, Ports)}.

owner(Parent) ->
    P = open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]),
    Parent ! {opened, self(), P},
    receive
        {inspect, A, B} ->
            Members = membership(A, B),
            true = port_command(P, <<"original-port">>),
            Echo = receive {P, {data, Data}} -> Data =:= <<"original-port">>
                   after 2000 -> error(echo_timeout) end,
            Parent ! {inspected, self(), {Members, Echo}}
    end,
    receive close -> true = port_close(P), Parent ! {closed, self()} end.
"#,
    );
}

/// Option validation precedes target classification, and a port consumes the
/// same original exit reason for both option-taking signal APIs. Priority is
/// accepted without promoting the port's linked exit ahead of ordinary mail.
#[test]
fn option_taking_port_exits_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: option_taking_port_exits_match_otp requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "exit-options",
        r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    process_flag(trap_exit, true),
    Reason = {port_reason, <<1, 2, 3>>, [original]},
    true = close_with(exit, [], Reason, Reason),
    true = close_with(exit_signal, [priority], Reason, Reason),
    true = close_with(exit, [priority, priority], kill, killed),
    true = close_with(exit_signal, [], normal, normal),
    P = open(),
    lists:foreach(fun(Operation) ->
        lists:foreach(fun(Options) ->
            badopt = failure(Operation, P, Options),
            badopt = failure(Operation, invalid_target, Options)
        end, [[unknown], [priority | improper], priority]),
        badarg = failure(Operation, invalid_target, [])
    end, [exit, exit_signal]),
    true = port_command(P, <<"still open">>),
    receive {P, {data, <<"still open">>}} -> ok after 2000 -> error(port_closed_on_badopt) end,
    true = port_close(P),
    io:format("port_exit_options=true~n"),
    halt(0).
open() -> open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]).
close_with(Operation, Options, Reason, Expected) ->
    PriorityAlias = alias([priority]),
    P = open(),
    Ref = monitor(port, P),
    self() ! ordinary_before_exit,
    true = apply(erlang, Operation, [P, Reason, Options]),
    receive {'DOWN', Ref, port, P, Expected} -> ok after 2000 -> error(missing_original_down) end,
    {messages, [ordinary_before_exit, {'EXIT', P, Expected}]} = process_info(self(), messages),
    receive ordinary_before_exit -> ok; Other -> error({priority_not_ignored, Other}) end,
    receive {'EXIT', P, Expected} -> ok after 2000 -> error(missing_original_exit) end,
    undefined = erlang:port_info(P),
    true = unalias(PriorityAlias),
    receive {'EXIT', P, _} -> error(duplicate_exit); {'DOWN', Ref, _, _, _} -> error(duplicate_down) after 0 -> ok end,
    true.
failure(Operation, Target, Options) ->
    try apply(erlang, Operation, [Target, rejected, Options]) of
        Value -> error({unexpected_success, Value})
    catch
        error:badarg:Stack ->
            [{erlang, Operation, _, Info} | _] = Stack,
            case proplists:get_value(error_info, Info, #{}) of
                #{cause := badopt} -> badopt;
                _ -> badarg
            end
    end.
"#,
    );
}

/// `stream` clears the packet width only; line buffering is a separate setting,
/// and the two conflict only if both are still set after every option is read.
///
/// `erl_bif_port.c` keeps `linebuf` and `packet_bytes` apart, `stream` sets
/// `packet_bytes = 0`, and `(linebuf && packet_bytes)` is the sole conflict
/// test. So `[line, stream]` is still line mode and `[{packet, 2}, stream,
/// line]` is accepted, while `[{packet, 2}, line]` is refused.
#[test]
fn stream_clears_the_packet_width_but_not_line_mode_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: stream_clears_the_packet_width_but_not_line_mode_like_otp requires mise-pinned OTP"
        );
        return;
    };
    assert_escript_matches(
        &otp_root,
        "framing-options",
        r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Cases = [{"line_stream", [line, stream]},
             {"packet_stream_line", [{packet, 2}, stream, line]},
             {"packet_stream", [{packet, 2}, stream]},
             {"line_n_stream", [{line, 4}, stream]},
             {"line_packet", [line, {packet, 2}]},
             {"packet_line", [{packet, 2}, line]},
             {"stream_packet", [stream, {packet, 2}]}],
    [io:format("~s=~p~n", [Label, probe(Opts)]) || {Label, Opts} <- Cases],
    halt(0).
probe(Opts) ->
    try open_port({spawn_executable, "/bin/cat"}, [use_stdio | Opts]) of
        P ->
            true = port_command(P, "abcdef\ngh\n"),
            R = receive {P, {data, D}} -> D after 2000 -> timeout end,
            port_close(P),
            R
    catch C:E -> {C, E} end.
"#,
    );
}

/// Runs `script` on `engine` with a Unix socket as its standard input and output
/// and resets that socket once the script reports it is ready: the script has
/// written data the peer never reads, so closing the peer makes the engine's
/// next read fail with `ECONNRESET`. Returns what the script wrote to `out`.
fn read_failure_on_an_fd_port(engine: Command) -> String {
    use rustix::io::{FdFlags, fcntl_setfd};
    use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
    use std::os::fd::AsRawFd;

    let dir = support::tempdir("fd-port-reset");
    let (engine_end, peer) = socketpair(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::empty(),
        None,
    )
    .expect("socketpair");
    // Only the engine's end is inherited, so closing `peer` here resets it.
    fcntl_setfd(&peer, FdFlags::CLOEXEC).expect("close-on-exec peer");
    let fd = engine_end.as_raw_fd();
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c")
        .arg(format!("exec \"$0\" \"$@\" <&{fd} >&{fd} {fd}>&-"))
        .arg(engine.get_program())
        .args(engine.get_args())
        .arg(&*dir)
        .env("RUST_LOG", "off");
    for (key, value) in engine.get_envs() {
        match value {
            Some(value) => cmd.env(key, value),
            None => cmd.env_remove(key),
        };
    }
    let child = support::spawn_bounded(&mut cmd);
    drop(engine_end);
    let ready = dir.join("ready");
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    while !ready.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the script never got ready"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    drop(peer);
    let run = child.wait(Duration::from_secs(40));
    assert!(
        !run.timed_out,
        "the script did not finish:\n{}",
        run.combined()
    );
    std::fs::read_to_string(dir.join("out"))
        .unwrap_or_else(|error| format!("no report ({error}):\n{}", run.combined()))
}

/// A read error on a port over inherited descriptors does not close the port:
/// `port_inp_failure` deselects the descriptor and reports through
/// `erl_drv_init_ack`, which has no effect once the port is published
/// (`sys_drivers.c`, `io.c`). The port stays open and silent.
#[test]
fn a_read_error_on_an_fd_port_leaves_it_open_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!(
            "skip: a_read_error_on_an_fd_port_leaves_it_open_like_otp requires mise-pinned OTP"
        );
        return;
    };
    let script = support::tempfile(
        "fd-port-reset",
        ".escript",
        r#"#!/usr/bin/env escript
%%! -noinput
main([Dir]) ->
    P = open_port({fd, 0, 1}, [binary, eof]),
    port_command(P, <<"unread">>),
    ok = file:write_file(Dir ++ "/ready", <<>>),
    Seen = receive M -> M after 3000 -> none end,
    Info = case erlang:port_info(P, name) of undefined -> closed; _ -> open end,
    ok = file:write_file(Dir ++ "/out", io_lib:format("~p ~p~n", [Seen, Info])),
    halt(0).
"#,
    );
    let mut otp = Command::new(otp_root.join("bin").join("escript"));
    otp.arg(&*script);
    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("escript")
        .arg(&*script)
        .env("DREAMVM_OTP_ROOT", &otp_root);
    let expected = read_failure_on_an_fd_port(otp);
    let actual = read_failure_on_an_fd_port(dream);
    assert_eq!(actual, expected, "OTP:\n{expected}\nDREAM:\n{actual}");
}

/// Exercise the original Port link cohort in both signal directions, including
/// an unlinked controlling owner that dies before another process closes it.
#[test]
fn port_link_cohort_and_unlinked_owner_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port link lifecycle requires mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "port-link-cohort",
        r#"#!/usr/bin/env escript
%%! +S 2:2 -noshell
main(_) ->
    process_flag(trap_exit, true),
    process_flag(scheduler, 1),
    io:format("cohort=~p~n", [result(fun cohort/0)]),
    io:format("orphan=~p~n", [result(fun orphan/0)]),
    io:format("missing=~p~n", [result(fun missing/0)]),
    io:format("traces=~p~n", [result(fun traces/0)]).
result(F) -> try F() catch Class:Reason -> {Class, Reason} end.
open() -> open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]).
cohort() ->
    P = open(),
    true = link(P),
    true = unlink(P),
    {links, []} = erlang:port_info(P, links),
    true = link(P),
    true = link(P),
    {links, OwnLinks} = process_info(self(), links),
    true = lists:member(P, OwnLinks),
    Parent = self(),
    {Peer, PeerRef} = spawn_opt(fun() ->
        process_flag(trap_exit, true),
        2 = erlang:system_info(scheduler_id),
        true = link(P),
        {links, PeerLinks} = process_info(self(), links),
        true = lists:member(P, PeerLinks),
        Parent ! {linked, self()},
        receive {'EXIT', P, {port_failure, 17}} -> Parent ! {fanout, self()} end
    end, [monitor, {scheduler, 2}]),
    receive {linked, Peer} -> ok after 2000 -> error(link_timeout) end,
    {links, Links} = erlang:port_info(P, links),
    true = lists:sort(Links) =:= lists:sort([self(), Peer]),
    true = exit(P, {port_failure, 17}),
    receive {'EXIT', P, {port_failure, 17}} -> ok after 2000 -> error(owner_exit_timeout) end,
    receive {fanout, Peer} -> ok after 2000 -> error(fanout_timeout) end,
    receive {'DOWN', PeerRef, process, Peer, normal} -> ok after 2000 -> error(peer_timeout) end,
    undefined = erlang:port_info(P),
    Q = open(),
    {Other, OtherRef} = spawn_opt(fun() ->
        1 = erlang:system_info(scheduler_id),
        true = link(Q),
        Parent ! {linked, self()},
        receive fail -> exit(linked_process_failed) end
    end, [monitor, {scheduler, 1}]),
    receive {linked, Other} -> ok after 2000 -> error(reverse_link_timeout) end,
    PortRef = monitor(port, Q),
    Other ! fail,
    receive {'DOWN', OtherRef, process, Other, linked_process_failed} -> ok after 2000 -> error(other_timeout) end,
    receive {'DOWN', PortRef, port, Q, linked_process_failed} -> ok after 2000 -> error(reverse_down_timeout) end,
    receive {'EXIT', Q, linked_process_failed} -> ok after 2000 -> error(reverse_exit_timeout) end,
    undefined = erlang:port_info(Q),
    true.
orphan() ->
    Parent = self(),
    {Owner, OwnerRef} = spawn_monitor(fun() ->
        P = open(),
        true = unlink(P),
        Parent ! {unlinked, self(), P},
        receive finish -> exit(owner_finished) end
    end),
    P = receive {unlinked, Owner, Port} -> Port after 2000 -> error(birth_timeout) end,
    Ref = monitor(port, P),
    Owner ! finish,
    receive {'DOWN', OwnerRef, process, Owner, owner_finished} -> ok after 2000 -> error(owner_timeout) end,
    {connected, Owner} = erlang:port_info(P, connected),
    {links, []} = erlang:port_info(P, links),
    true = exit(P, orphan_cleanup),
    receive {'DOWN', Ref, port, P, orphan_cleanup} -> ok after 2000 -> error(cleanup_timeout) end,
    undefined = erlang:port_info(P),
    true.
missing() ->
    P = open(),
    true = unlink(P),
    true = erlang:port_close(P),
    noproc = failed_link(P),
    true = link(P),
    receive {'EXIT', P, noproc} -> ok after 2000 -> error(missing_exit_timeout) end,
    Node = atom_to_binary(node(), utf8),
    Creation = erlang:system_info(creation),
    Stale = binary_to_term(<<131, 120, 119, (byte_size(Node)):8, Node/binary,
                             1:64, (Creation bxor 1):32>>),
    noproc = failed_link(Stale),
    true = link(Stale),
    receive {'EXIT', Stale, noproc} -> ok after 2000 -> error(stale_exit_timeout) end,
    Remote = <<"port_link_foreign@invalid">>,
    Foreign = binary_to_term(<<131, 120, 119, (byte_size(Remote)):8, Remote/binary,
                               1:64, Creation:32>>),
    badarg = failed_link(Foreign),
    true.
traces() ->
    P = open(),
    true = unlink(P),
    Dead = open(),
    true = unlink(Dead),
    true = erlang:port_close(Dead),
    Parent = self(),
    {Collector, CollectorRef} = spawn_monitor(fun() -> collect(Parent, P, Dead, []) end),
    1 = stage(caller_on, fun() -> erlang:trace(self(), true, [procs, {tracer, Collector}]) end),
    1 = stage(port_on, fun() -> erlang:trace(P, true, [ports, {tracer, Collector}]) end),
    true = stage(link, fun() -> link(P) end),
    true = stage(link, fun() -> link(P) end),
    noproc = failed_link(Dead),
    1 = stage(port_off, fun() -> erlang:trace(P, false, [all]) end),
    1 = stage(caller_off, fun() -> erlang:trace(self(), false, [all]) end),
    Barrier = erlang:trace_delivered(all),
    receive {trace_delivered, all, Barrier} -> ok after 2000 -> error(trace_barrier_timeout) end,
    Collector ! {events, self()},
    receive {events, Collector, Events} ->
        [link, getting_linked, link, failed_link] = Events
    after 2000 -> error(trace_readback_timeout) end,
    receive {'DOWN', CollectorRef, process, Collector, normal} -> ok after 2000 -> error(collector_timeout) end,
    true = unlink(P),
    true = erlang:port_close(P),
    true.
stage(Name, F) -> try F() catch C:R -> error({Name, C, R}) end.
collect(Owner, P, Dead, Acc) ->
    receive
        {trace, Owner, link, P} -> collect(Owner, P, Dead, [link | Acc]);
        {trace, P, getting_linked, Owner} -> collect(Owner, P, Dead, [getting_linked | Acc]);
        {trace, Owner, link, Dead} -> collect(Owner, P, Dead, [failed_link | Acc]);
        {events, From} -> From ! {events, self(), lists:reverse(Acc)};
        _ -> collect(Owner, P, Dead, Acc)
    end.
failed_link(P) ->
    process_flag(trap_exit, false),
    try link(P) of _ -> unexpected_success
    catch error:Reason -> Reason
    after process_flag(trap_exit, true) end.
"#,
    );
}

/// OTP keeps Port priority-link options on the caller's relationship half.
#[test]
fn port_priority_links_match_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: Port priority links require mise-pinned OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "port-priority-links",
        r#"#!/usr/bin/env escript
%%! +S 2:2 -noshell
main(_) ->
    process_flag(trap_exit, true),
    process_flag(scheduler, 1),
    lists:foreach(fun(Mode) ->
        io:format("~p=~p~n", [Mode, result(fun() -> delivery(Mode) end)])
    end, [priority, repeated, plain_reset, empty_reset, unlink_reset]),
    io:format("missing=~p~n", [result(fun missing/0)]),
    io:format("validation=~p~n", [result(fun validation/0)]),
    io:format("cross_home=~p~n", [result(fun cross_home/0)]).
result(F) -> try F() catch C:R -> {C, R} end.
open() -> open_port({spawn_executable, "/bin/cat"}, [binary, use_stdio]).
priority_flag(Expected) -> {priority_messages, Expected} = process_info(self(), priority_messages).
delivery(Mode) ->
    P = open(),
    true = link(P, [priority]),
    priority_flag(true),
    Expected = case Mode of
        priority -> priority;
        repeated -> true = link(P, [priority, priority]), priority;
        plain_reset -> true = link(P), ordinary;
        empty_reset -> true = link(P, []), ordinary;
        unlink_reset -> true = unlink(P), priority_flag(false), true = link(P), ordinary
    end,
    priority_flag(Expected =:= priority),
    {links, Links} = process_info(self(), links),
    true = lists:member(P, Links),
    Ref = monitor(port, P),
    self() ! ordinary_before_exit,
    true = exit(P, {priority_port, Mode}),
    receive {'DOWN', Ref, port, P, {priority_port, Mode}} -> ok
        after 2000 -> error(port_down_timeout) end,
    {messages, Messages} = process_info(self(), messages),
    case Expected of
        priority -> [{'EXIT', P, {priority_port, Mode}}, ordinary_before_exit] = Messages;
        ordinary -> [ordinary_before_exit, {'EXIT', P, {priority_port, Mode}}] = Messages
    end,
    receive ordinary_before_exit -> ok after 0 -> error(ordinary_lost) end,
    receive {'EXIT', P, {priority_port, Mode}} -> ok after 0 -> error(exit_lost) end,
    priority_flag(false),
    true.
missing() ->
    P = open(),
    true = unlink(P),
    true = erlang:port_close(P),
    self() ! ordinary_before_missing,
    true = link(P, [priority]),
    {messages, [{'EXIT', P, noproc}, ordinary_before_missing]} = process_info(self(), messages),
    receive {'EXIT', P, noproc} -> ok after 0 -> error(missing_exit_lost) end,
    receive ordinary_before_missing -> ok after 0 -> error(missing_ordinary_lost) end,
    priority_flag(false),
    process_flag(trap_exit, false),
    noproc = try link(P, [priority]) of _ -> unexpected catch error:R -> R end,
    process_flag(trap_exit, true),
    priority_flag(false),
    Node = atom_to_binary(node(), utf8),
    Creation = erlang:system_info(creation),
    Stale = binary_to_term(<<131, 120, 119, (byte_size(Node)):8, Node/binary,
                             1:64, (Creation bxor 1):32>>),
    self() ! ordinary_before_stale,
    true = link(Stale, [priority]),
    {messages, [{'EXIT', Stale, noproc}, ordinary_before_stale]} = process_info(self(), messages),
    receive {'EXIT', Stale, noproc} -> ok after 0 -> error(stale_exit_lost) end,
    receive ordinary_before_stale -> ok after 0 -> error(stale_ordinary_lost) end,
    priority_flag(false),
    true.
cross_home() ->
    P = open(),
    true = unlink(P),
    Parent = self(),
    {Actor, ActorRef} = spawn_opt(fun() ->
        process_flag(trap_exit, true),
        2 = erlang:system_info(scheduler_id),
        Answer = result(fun() ->
            true = link(P, [priority]),
            priority_flag(true),
            {links, Links} = process_info(self(), links),
            true = lists:member(P, Links),
            Ref = monitor(port, P),
            self() ! ordinary_cross_home,
            Parent ! {armed, self()},
            receive {'DOWN', Ref, port, P, cross_home_reason} -> ok
                after 2000 -> error(cross_home_down_timeout) end,
            {messages, [{'EXIT', P, cross_home_reason}, ordinary_cross_home]} = process_info(self(), messages),
            receive {'EXIT', P, cross_home_reason} -> ok after 0 -> error(cross_home_exit_lost) end,
            receive ordinary_cross_home -> ok after 0 -> error(cross_home_ordinary_lost) end,
            priority_flag(false),
            true
        end),
        Parent ! {cross_result, self(), Answer}
    end, [monitor, {scheduler, 2}]),
    Early = receive
        {armed, Actor} -> true = exit(P, cross_home_reason), none;
        {cross_result, Actor, Failure} -> {failed, Failure}
    after 2000 -> error(cross_home_admission_timeout) end,
    Answer = case Early of
        none -> receive {cross_result, Actor, Value} -> Value
            after 2000 -> error(cross_home_result_timeout) end;
        {failed, FailureValue} -> FailureValue
    end,
    receive {'DOWN', ActorRef, process, Actor, normal} -> ok
        after 2000 -> error(cross_home_actor_timeout) end,
    true = Answer,
    true.
validation() ->
    P = open(),
    Node = <<"priority_foreign@invalid">>,
    Creation = erlang:system_info(creation),
    Foreign = binary_to_term(<<131, 120, 119, (byte_size(Node)):8, Node/binary, 1:64, Creation:32>>),
    lists:foreach(fun(Options) ->
        badopt = bad_link(P, Options),
        badopt = bad_link(Foreign, Options),
        badopt = bad_link(not_a_target, Options)
    end, [[unknown], [priority | improper], priority]),
    badarg = bad_link(Foreign, [priority]),
    priority_flag(false),
    true = erlang:port_command(P, <<"still_live">>),
    receive {P, {data, <<"still_live">>}} -> ok after 2000 -> error(validation_closed_port) end,
    true = unlink(P),
    true = erlang:port_close(P),
    true.
bad_link(Target, Options) ->
    try link(Target, Options) of _ -> unexpected_success
    catch error:badarg:Stack ->
        [{erlang, link, _, Info} | _] = Stack,
        case proplists:get_value(error_info, Info) of
            #{cause := Cause} -> Cause;
            _ -> badarg
        end
    end.
"#,
    );
}

/// Every spawned port program leads a new session and process group, apart
/// from the VM's, whether started through `spawn` or `spawn_executable`, with
/// `use_stdio`, `stderr_to_stdout`, or `nouse_stdio` descriptors. The child
/// reads `/proc` itself and reports only booleans, which are equal across
/// runtimes.
#[cfg(target_os = "linux")]
#[test]
fn port_children_lead_a_new_session_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: port_children_lead_a_new_session_like_otp requires mise OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "new_session",
        r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Report = report(os:getpid()),
    Spawn = run(open_port({spawn, "/bin/sh -c '" ++ Report ++ "'"}, [binary, exit_status])),
    Exec = run(open_port({spawn_executable, "/bin/sh"},
                         [binary, exit_status, {args, ["-c", Report]}])),
    Merged = run(open_port({spawn_executable, "/bin/sh"},
                           [binary, exit_status, stderr_to_stdout, {args, ["-c", Report]}])),
    NoStdio = run(open_port({spawn_executable, "/bin/sh"},
                            [binary, exit_status, nouse_stdio,
                             {args, ["-c", Report ++ " >&4"]}])),
    io:format("spawn=~p~nspawn_executable=~p~nstderr_to_stdout=~p~nnouse_stdio=~p~n",
              [Spawn, Exec, Merged, NoStdio]),
    halt(0).
%% Fields 5 and 6 of /proc/PID/stat are the process group and session.
report(Vm) ->
    "read -r _ _ _ _ pg sid _ < /proc/$$/stat; "
    "read -r _ _ _ _ vpg vsid _ < /proc/" ++ Vm ++ "/stat; "
    "t() { if \"$@\"; then printf \"true \"; else printf \"false \"; fi; }; "
    "{ t [ $sid = $$ ]; t [ $pg = $$ ]; t [ $pg != $vpg ]; t [ $sid != $vsid ]; echo; }".
run(P) -> collect(P, <<>>).
collect(P, Acc) ->
    receive
        {P, {data, D}} -> collect(P, <<Acc/binary, D/binary>>);
        {P, {exit_status, S}} -> {S, Acc}
    after 5000 -> {timeout, Acc}
    end.
"#,
    );
}

/// `{spawn, Command}` runs `exec Command` in `/bin/sh`: the first command
/// replaces the shell, so the rest of a command list does not run, and a
/// builtin that `exec` cannot find exits with status `127`.
#[test]
fn spawn_execs_its_command_line_like_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: spawn_execs_its_command_line_like_otp requires mise OTP");
        return;
    };
    assert_escript_matches(
        &otp_root,
        "spawn_exec",
        r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    List = run(open_port({spawn, "echo first; echo second"}, [binary, exit_status])),
    Builtin = run(open_port({spawn, "read line"}, [binary, exit_status, {env, []}])),
    Nested = run(open_port({spawn, "/bin/sh -c 'echo first; echo second'"},
                           [binary, exit_status])),
    io:format("list=~p~nbuiltin=~p~nnested=~p~n", [List, element(1, Builtin), Nested]),
    halt(0).
run(P) -> collect(P, <<>>).
collect(P, Acc) ->
    receive
        {P, {data, D}} -> collect(P, <<Acc/binary, D/binary>>);
        {P, {exit_status, S}} -> {S, Acc}
    after 5000 -> {timeout, Acc}
    end.
"#,
    );
}

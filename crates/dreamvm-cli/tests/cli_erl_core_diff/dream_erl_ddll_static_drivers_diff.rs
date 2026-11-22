//! `erl_ddll` over a driver list of only statically linked drivers
//! (`erl_bif_ddll.c`), DREAM vs pinned OTP.
//!
//! Both engines list the same static drivers and answer every `erl_ddll` BIF
//! for them, and for absent drivers, alike: `info/2` items, `try_load/3` and
//! `try_unload/2` soft errors and option errors, a load from a missing file
//! with `dlopen`'s `{open_error, Code}`, the immediate `'UP'`/`'DOWN'` monitor
//! messages, `demonitor/1`, every `format_error_int/1` text, and the
//! `erl_ddll.erl` wrappers above them. Loading a shared object that exists is
//! out of DREAM's domain and is not probed.

#[allow(unused_imports)]
use crate::support;

use support::{
    assert_result_lines_match, otp_root, result_lines, run_dream_escript, run_otp_escript,
};

const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Missing = "/nonexistent-dream-ddll-dir",
    t(loaded, fun() -> erl_ddll:loaded_drivers() end),
    t(info_all, fun() -> erl_ddll:info() end),
    [t(list_to_atom("info_tcp_" ++ atom_to_list(I)), fun() -> erl_ddll:info(tcp_inet, I) end)
     || I <- [processes, driver_options, port_count, linked_in_driver, permanent,
              awaiting_load, awaiting_unload, bogus]],
    t(info_string_name, fun() -> erl_ddll:info("ram_file_drv", port_count) end),
    t(info_iolist_name, fun() -> erl_ddll:info([<<"udp_">>, "inet"], linked_in_driver) end),
    t(info_unknown, fun() -> erl_ddll:info(nosuch, port_count) end),
    t(info_string_item, fun() -> erl_ddll:info(tcp_inet, "port_count") end),
    t(info_spawn, fun() -> erl_ddll:info(spawn, linked_in_driver) end),
    t(info1_static, fun() -> erl_ddll:info(udp_inet) end),
    t(load_static, fun() -> erl_ddll:try_load(Missing, tcp_inet, []) end),
    t(load_missing, fun() -> erl_ddll:try_load(Missing, nosuch_drv, []) end),
    t(load_missing_slash, fun() -> erl_ddll:try_load(Missing ++ "//", "other_drv", []) end),
    t(load_missing_binary, fun() -> erl_ddll:try_load(list_to_binary(Missing), nosuch_drv, []) end),
    t(load_reload_absent, fun() -> erl_ddll:try_load(Missing, nosuch_drv, [{reload, pending}]) end),
    t(load_all_options, fun() ->
        erl_ddll:try_load(Missing, nosuch_drv,
                          [{monitor, pending}, {driver_options, [kill_ports]}])
    end),
    t(load_static_options, fun() ->
        erl_ddll:try_load(Missing, udp_inet, [{monitor, pending_driver}, {reload, pending_driver}])
    end),
    t(load_bad_option, fun() -> erl_ddll:try_load(Missing, nosuch_drv, [bogus]) end),
    t(load_bad_driver_option, fun() ->
        erl_ddll:try_load(Missing, nosuch_drv, [{driver_options, [bogus]}])
    end),
    t(load_bad_monitor, fun() -> erl_ddll:try_load(Missing, nosuch_drv, [{monitor, x}]) end),
    t(load_improper_options, fun() -> erl_ddll:try_load(Missing, nosuch_drv, [{monitor, pending} | x]) end),
    t(load_empty_atom_name, fun() -> erl_ddll:try_load(Missing, '', []) end),
    t(load_integer_name, fun() -> erl_ddll:try_load(Missing, 42, []) end),
    t(load_integer_path, fun() -> erl_ddll:try_load(42, nosuch_drv, []) end),
    t(unload_static, fun() -> erl_ddll:try_unload(tcp_inet, []) end),
    t(unload_absent, fun() -> erl_ddll:try_unload(nosuch, [kill_ports, {monitor, pending}]) end),
    t(unload_bad_option, fun() -> erl_ddll:try_unload(nosuch, [bogus]) end),
    t(unload_bad_monitor, fun() -> erl_ddll:try_unload(nosuch, [{monitor, x}]) end),
    t(unload_bad_name, fun() -> erl_ddll:try_unload(1.0, []) end),
    t(load_driver_static, fun() -> erl_ddll:load_driver(Missing, tcp_inet) end),
    t(load_static_wrapper, fun() -> erl_ddll:load(Missing, ram_file_drv) end),
    t(load_driver_missing, fun() -> erl_ddll:load_driver(Missing, nosuch) end),
    t(unload_driver_static, fun() -> erl_ddll:unload_driver(tcp_inet) end),
    t(unload_absent_wrapper, fun() -> erl_ddll:unload(nosuch) end),
    t(reload_static, fun() -> erl_ddll:reload(Missing, tcp_inet) end),
    {error, OpenError} = erl_ddll:try_load(Missing, nosuch_drv, []),
    t(format_open_error, fun() -> erl_ddll:format_error(OpenError) end),
    t(format_static, fun() -> erl_ddll:format_error(linked_in_driver) end),
    t(format_unknown, fun() -> erl_ddll:format_error(bogus) end),
    Errors = [inconsistent, linked_in_driver, permanent, not_loaded, not_loaded_by_this_process,
              not_pending, already_loaded, pending_reload, pending_process, no_error,
              no_driver_init, driver_init_failed, bad_driver_name, driver_name_to_long,
              driver_incorrect_version, no_ddll_available, unspecified_error, symbol_not_found,
              {open_error, -11}, {open_error, -99}, {open_error, -9}, {open_error, -1},
              {open_error, 0}, {open_error, 5}, {open_error, 1 bsl 64}, {open_error, a},
              {other, 1}, {open_error, 1, 2}, bogus, "linked_in_driver"],
    [t(list_to_atom("format_int_" ++ integer_to_list(I)),
       fun() -> erl_ddll:format_error_int(E) end)
     || {I, E} <- lists:zip(lists:seq(1, length(Errors)), Errors)],
    t(monitor_static_loaded, fun() -> monitor_once({tcp_inet, loaded}) end),
    t(monitor_static_unloaded, fun() -> monitor_once({"tcp_inet", unloaded}) end),
    t(monitor_static_unloaded_only, fun() -> monitor_once({ram_file_drv, unloaded_only}) end),
    t(monitor_absent_loaded, fun() -> monitor_once({nosuch, loaded}) end),
    t(monitor_absent_unloaded, fun() -> monitor_once({[<<"no">>, "such"], unloaded}) end),
    t(monitor_bad_tag, fun() -> erl_ddll:monitor(process, {tcp_inet, loaded}) end),
    t(monitor_bad_when, fun() -> erl_ddll:monitor(driver, {tcp_inet, bogus}) end),
    t(monitor_bad_item, fun() -> erl_ddll:monitor(driver, tcp_inet) end),
    t(monitor_empty_name, fun() -> erl_ddll:monitor(driver, {'', loaded}) end),
    t(demonitor_ref, fun() -> erl_ddll:demonitor(make_ref()) end),
    t(demonitor_pid, fun() -> erl_ddll:demonitor(self()) end),
    t(demonitor_resource_ref, fun() -> erl_ddll:demonitor(atomics:new(1, [])) end),
    t(demonitor_after_message, fun() ->
        Ref = erl_ddll:monitor(driver, {tcp_inet, loaded}),
        R = erl_ddll:demonitor(Ref),
        receive {'UP', Ref, driver, tcp_inet, permanent} -> {R, delivered} after 1000 -> {R, none} end
    end),
    t(mailbox_after, fun() -> receive M -> M after 0 -> empty end end).

monitor_once(Item) ->
    Ref = erl_ddll:monitor(driver, Item),
    receive
        {Kind, Ref, driver, Name, Tag} -> {is_reference(Ref), Kind, Name, Tag}
    after 1000 -> {is_reference(Ref), none}
    end.

t(Label, F) ->
    R = try F() of
            V -> {ok, V}
        catch
            Class:Reason:Stack ->
                [{M, Fn, Args, _} | _] = Stack,
                {Class, Reason, {M, Fn, if is_list(Args) -> length(Args); true -> Args end}}
        end,
    io:format("~s|~0p~n", [Label, R]).
"#;

#[test]
fn erl_ddll_answers_for_static_and_absent_drivers_like_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        eprintln!("skip: requires the mise-pinned OTP");
        return;
    };
    let script = support::executable_tempfile("erl-ddll-static", ".escript", PROBE);
    let otp_out = run_otp_escript(&otp_root, &script, &[]);
    let otp = result_lines(&otp_out);
    for expected in [
        r#"loaded|{ok,{ok,["tcp_inet","udp_inet","ram_file_drv"]}}"#,
        "load_missing|{ok,{error,{open_error,-10}}}",
        "load_static|{ok,{error,linked_in_driver}}",
        "monitor_static_loaded|{ok,{true,'UP',tcp_inet,permanent}}",
        "mailbox_after|{ok,empty}",
    ] {
        assert!(
            otp.iter().any(|line| line == expected),
            "pinned OTP baseline changed, missing {expected}: {otp_out}"
        );
    }
    let dream_out = run_dream_escript(&otp_root, &script, &[]);
    assert_result_lines_match(&result_lines(&dream_out), &otp, &dream_out, "erl_ddll");
}

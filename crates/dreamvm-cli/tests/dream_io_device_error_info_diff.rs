//! Differential: `io_SUITE:error_info/1`'s own 127 calls, DREAM vs the pinned
//! OTP 29, plus the two device-lifetime invariants that made them measurable.
//!
//! ## Why this suite needed a probe of its own
//!
//! `io_SUITE:error_info/1` is the largest single `error_info` case upstream
//! defines, and none of its calls could be compared: the seventh entry,
//! `io:put_chars(a)`, killed DREAM's io server outright. `write_chars/3`
//! handed the atom to `unicode:characters_to_binary(a, unicode, utf8)`, which
//! raises; nothing caught it; the exception took down `dreamvm_user_io`'s
//! loop, then `user_sup`, then kernel's `user` child. Every later `io:*` call
//! in the run then waited for a reply from a device that no longer existed.
//!
//! A hang is the worst shape a divergence can take, because the calls behind
//! it are unevaluated in BOTH directions -- nobody could say whether the other
//! 120 agreed with OTP or not. So the probe runs every case in its own
//! process under a deadline: a wedged device reports `TIMEOUT` on that one
//! line and the remaining cases still run.
//!
//! ## What the enumeration proved
//!
//! Three defects, each measured rather than inferred:
//!
//! 1. **The io server died on a bad payload.** OTP's io servers answer invalid
//!    character data with `{error, Reason}` (`group:putc_request/3`,
//!    `standard_error:io_request/2`); the caller's `io.erl::o_request/2` turns
//!    that into `badarg` and the device stays up. DREAM raised inside the
//!    server loop instead. Beyond parity this is the resilience contract: one
//!    bad write must not remove the VM's output device.
//! 2. **A device that died mid-request wedged its caller forever.**
//!    `send_io_request_to_pid` monitors the io server with the request's own
//!    ref, exactly as OTP does, but DREAM's caller parks `TrapWaiting` on a
//!    reply slot and a trap-parked process is deliberately not woken by an
//!    arriving signal -- so the `Signal::Down` sat in a queue nobody drained.
//!    This is the general form of defect 1: ANY io server that dies with a
//!    request in flight had the same effect, not just DREAM's own.
//! 3. **An unregistered atom device wrote to stdout and answered `ok`.**
//!    OTP's `request/3` answers `{error, arguments}` when `whereis(Name)` is
//!    undefined. DREAM's device classifier treated an unrecognised atom as
//!    "not a special name" and fell through to the host fast path, so
//!    `io:put_chars(some_module, "text")` printed the text and reported
//!    success. A caller that receives an error knows it hit a limit; a caller
//!    whose output silently went somewhere else does not.
//!
//! The remaining divergences this probe still records are listed in the
//! `io_SUITE` corpus baseline rather than asserted here.

mod support;

use support::{otp_root, tempdir};

use std::path::{Path, PathBuf};
use std::process::Command;

/// `io_SUITE:error_info/1`'s list, verbatim, with three mechanical changes:
///
/// - each call runs in a fresh process under a 5s deadline, so a wedged device
///   reports `TIMEOUT` instead of stalling the run;
/// - `self()` becomes the `'$SELF'` marker, resolved inside that process --
///   the suite means the CALLING process, and the call now runs one process
///   down from the list that names it;
/// - verdicts print through `erlang:display_string/2`, which reaches the host
///   fd without passing an io server. A verdict line written with `io:format`
///   would be the first casualty of the very failure being measured.
const PROBE_SRC: &str = r##"-module(dream_io_device_probe).
-export([main/0]).

main() ->
    Dir = case os:getenv("DREAM_IO_PROBE_DIR") of false -> "."; Env -> Env end,
    TmpFile = filename:join(Dir, "dream_io_device_probe.tmp"),

    FullDev =
        fun() ->
                case file:read_file_info("/dev/full") of
                    {ok, _} ->
                        {ok, Dev} = file:open("/dev/full", [write]),
                        Dev;
                    _ ->
                        dummy_full_device()
                end
        end,
    UnknownDev = fun dummy_unknown_error_device/0,
    Latin1Dev = fun() ->
                        {ok, Dev} = file:open(TmpFile, [read, write, {encoding, latin1}]),
                        Dev
                end,
    UnicodeDev = fun() ->
                        {ok, Dev} = file:open(TmpFile, [read, write, {encoding, unicode}]),
                        Dev
                end,
    DeadDev = spawn(fun() -> ok end),
    UserDev = fun() -> whereis(user) end,
    FileDev = FullDev,
    TestServerDev = fun() -> group_leader() end,
    ApplicationMasterDev =
        fun() ->
                {_, GL} = process_info(whereis(kernel_sup), group_leader),
                GL
        end,
    GroupDev = TestServerDev,
    StandardError = fun() -> whereis(standard_error) end,

    L = [
         {put_chars,[DeadDev,"test"],[{1,"terminated"}]},
         {put_chars,["test"],[{gl,DeadDev},{general,"terminated"}]},
         {put_chars,[?MODULE,"test"],[{1,"does not exist"}]},
         {put_chars,[FullDev(),"test"], [{1,"no space left on device"}]},
         {put_chars,["test"], [{gl,FullDev()},{general,"no space left on device"}]},
         {put_chars,[Latin1Dev(),"Спутник-1"], [{1,"transcode"}]},
         {put_chars,[a], [{1,"not valid character data"}]},
         {put_chars,[UnicodeDev(), <<222>>], [{1,"transcode"}]},
         {put_chars,[<<1:1>>], [{1,"not valid character data"}]},
         {put_chars,[UnknownDev(),"test"], [{general,"unknown error: 'Спутник-1'"}]},
         {put_chars,["test"], [{gl,UnknownDev()},{general,"unknown error: 'Спутник-1'"}]},
         {put_chars,['$SELF',"test"],[{1,"the device is not allowed to be the current process"}]},
         {put_chars,["test"],[{gl,'$SELF'},{general,"the device is not allowed to be the current process"}]},

         {write,[DeadDev,"test"],[{1,"terminated"}]},
         {write,["test"],[{gl,DeadDev},{general,"terminated"}]},
         {write,[?MODULE,"test"],[{1,"does not exist"}]},
         {write,[FullDev(),"test"], [{1,"no space left on device"}]},
         {write,["test"], [{gl,FullDev()},{general,"no space left on device"}]},
         {write,[UnknownDev(),"test"], [{general,"unknown error: 'Спутник-1'"}]},
         {write,["test"], [{gl,UnknownDev()},{general,"unknown error: 'Спутник-1'"}]},

         {nl,[DeadDev],[{1,"terminated"}]},
         {nl,[?MODULE],[{1,"does not exist"}]},
         {nl,[],[{gl,DeadDev},{general,"terminated"}]},
         {nl,[FullDev()], [{1,"no space left on device"}]},
         {nl,[], [{gl,FullDev()},{general,"no space left on device"}]},
         {nl,[UnknownDev()], [{general,"unknown error: 'Спутник-1'"}]},
         {nl,[], [{gl,UnknownDev()},{general,"unknown error: 'Спутник-1'"}]},

         [[{Format,[DeadDev,"test",[]],   [{1,"terminated"}]},
           {Format,["test",[{gl,DeadDev},  {general,"terminated"}]]},
           {Format,[?MODULE,"test",[]],   [{1,"does not exist"}]},
           {Format,[FullDev(),"test",[]], [{1,"no space left on device"}]},
           {Format,["test"], [{gl,FullDev()},{general,"no space left on device"}]},
           {Format,[standard_io,"test"],  [{1,"wrong number of arguments"},
                                           {general,"possibly missing argument list"}]},
           {Format,[UnknownDev(),"test",[]], [{general,"unknown error: 'Спутник-1'"}]},

           {Format,[Latin1Dev(), "~ts", [<<"Спутник-1"/utf8>>]],[{1,"transcode"}]},
           {Format,["~ts", [<<"Спутник-1"/utf8>>]],[{gl,Latin1Dev()},{general,"transcode"}]},

           %% The six group leaders the suite walks. The device NAME is carried
           %% into the verdict line: after `#Pid` scrubbing these six rows are
           %% textually identical, and a divergence that belongs to exactly one
           %% of them cannot be attributed without it.
           [ [{Format,[Device(),make_ref(),[]],    [{dev,Name},{2,"format string"}]},
              {Format,[Device(),"~p",make_ref()],  [{dev,Name},{3, "not a list"}]},
              {Format,[make_ref(),[]],[{dev,Name},{gl,Device()},{1,"format string"}]},
              {Format,["~p",make_ref()],[{dev,Name},{gl,Device()},{2, "not a list"}]}]
             || {Name, Device} <- [{user, UserDev}, {file, FileDev},
                                   {test_server, TestServerDev},
                                   {standard_error, StandardError},
                                   {group, GroupDev},
                                   {application_master, ApplicationMasterDev}]],

           {Format,["~p",["Sputnik-1","Laika"]],[{1,"wrong number of arguments"}]},
           {Format,[standard_io, "~p",["Sputnik-1","Laika"]],[{2,"wrong number of arguments"}]},

           {Format,["~B",["Sputnik-1"]],[{2,"1 must be of type integer"}]},
           {Format,[standard_io, "~B",["Sputnik-1"]],[{3,"1 must be of type integer"}]},
           {Format,["~b",["Sputnik-1"]],[{2,"1 must be of type integer"}]},
           {Format,["~*b",["Sputnik-1",16]],[{2,"1 must be of type integer"}]},
           {Format,["~*f",[1.0,1]],[{2,"1 must be of type integer"}]},
           {Format,["~1.*f",[1.0,1]],[{2,"1 must be of type integer"}]},
           {Format,["~*.*f",[a,b,c]],[{2,"1 must be of type integer"}]},
           {Format,["~s",["Спутник-1"]],[{1,"failed to format string"}]},
           {Format,["~s",[1]],[{2,"1 must be of type string"}]},
           {Format,["~s~s",[a,1]],[{2,"2 must be of type string"}]},
           {Format,["~s",[[a]]],[{2,"1 must be of type string"}]},

           {Format, ["~ltkKltkKp", []], [{1,"wrong number of arguments"}]},
           {Format, ["~ltkKltkKm", [undefined, ordered, a]], [{1,"format string"}]},
           {Format, ["~ltkKltkKb", [undefined, ordered, a]], [{2,"3 must be of type integer"}]},
           {Format, ["~ltkKp", [foo, #{a => b}]], [{2,"1 must be 'undefined'"}]}
          ]
          || Format <- [format,fwrite]]
        ],

    Cases = lists:flatten(L),
    say(["cases ", integer_to_list(length(Cases))]),
    lists:foreach(fun(C) -> render(C) end, Cases),

    %% Device-lifetime invariants the enumeration above cannot state, because
    %% each is about what happens to the NEXT caller.
    say(["device_alive => ", atom_to_list(is_pid(whereis(user)))]),
    say(["after_bad_payload => ", verdict(fun() -> io:put_chars(user, "x") end)]),
    say(["dies_midflight => ",
         verdict(fun() ->
             D = spawn(fun() -> receive {io_request,_,_,_} -> exit(boom) end end),
             io:put_chars(D, "x")
         end)]),
    say(["never_replies_then_killed => ",
         verdict(fun() ->
             D = spawn(fun() -> receive {io_request,_,_,_} -> receive after 60000 -> ok end end end),
             spawn(fun() -> receive after 300 -> exit(D, kill) end end),
             io:put_chars(D, "y")
         end)]),
    say("done"),
    halt(0).

%% error_info_lib's own normalisation: `{F,Args}` carries no options.
normalize({F, Args}) -> {F, Args, []};
normalize({F, Args, Opts}) -> {F, Args, Opts}.

render(Case) ->
    {F, Args, Opts} = normalize(Case),
    Gl = proplists:get_value(gl, Opts, undefined),
    say([atom_to_list(F), "/", integer_to_list(length(Args)),
         " ", io_lib:format("~P", [Args, 6]),
         dev_tag(proplists:get_value(dev, Opts, undefined)), gl_tag(Gl), " => ",
         bounded(fun() -> attempt(Gl, F, Args) end)]).

dev_tag(undefined) -> "";
dev_tag(Name) -> [" {dev=", atom_to_list(Name), "}"].

gl_tag(undefined) -> "";
gl_tag('$SELF') -> " {gl=self}";
gl_tag(_) -> " {gl}".

%% One bounded verdict: `{C,R}` or `ok`, without the rendered explanation.
verdict(F) ->
    bounded(fun() -> try F() of V -> io_lib:format("ok ~P", [V, 4])
                     catch C:R -> io_lib:format("~p:~P", [C, R, 4]) end end).

%% Run `F` in a fresh process under a deadline. A device that never answers
%% reports TIMEOUT on this line only; the run continues.
bounded(F) ->
    Self = self(),
    {Pid, Mon} = spawn_monitor(fun() -> Self ! {self(), F()} end),
    receive
        {Pid, V} -> erlang:demonitor(Mon, [flush]), V;
        {'DOWN', Mon, process, Pid, Reason} -> ["down ", io_lib:format("~P", [Reason, 6])]
    after 5000 ->
        erlang:demonitor(Mon, [flush]),
        exit(Pid, kill),
        "TIMEOUT"
    end.

attempt(Gl, F, Args0) ->
    case Gl of
        undefined -> ok;
        '$SELF' -> group_leader(self(), self());
        _ -> group_leader(Gl, self())
    end,
    Args = [case A of '$SELF' -> self(); _ -> A end || A <- Args0],
    try apply(io, F, Args) of
        V -> ["ok ", io_lib:format("~P", [V, 4])]
    catch
        error:Reason:Stk ->
            erl_error:format_exception(error, Reason, prune(Stk), #{})
    end.

%% Keep the faulting `io` frame only: everything under it is this probe's own.
prune([{io,_,_,_} = Top | _]) -> [Top];
prune(Stk) -> Stk.

say(Chars) ->
    erlang:display_string(stdout, collapse(Chars) ++ "\n").

%% One verdict per line: `~p` inside a rendered exception wraps at a width that
%% shifts with the printed length of an opaque identity.
collapse(Chars) ->
    Bin = unicode:characters_to_binary(Chars),
    One = re:replace(re:replace(Bin, ",\\s*\n\\s*", ",", [global, unicode, {return, binary}]),
                     "\\s*\n\\s*", " | ", [global, unicode, {return, binary}]),
    unicode:characters_to_list(scrub(One)).

%% An opaque identity prints differently on every run of ONE engine, so it
%% cannot take part in a cross-engine diff.
scrub(Bin) ->
    B1 = re:replace(Bin, "#Ref<[0-9.]+>", "#Ref", [global, unicode, {return, binary}]),
    B2 = re:replace(B1, "<[0-9]+[.][0-9]+[.][0-9]+>", "#Pid", [global, unicode, {return, binary}]),
    re:replace(B2, "#Port<[0-9.]+>", "#Port", [global, unicode, {return, binary}]).

dummy_full_device() ->
    dummy_device(enospc).
dummy_unknown_error_device() ->
    dummy_device('Спутник-1').

dummy_device(Error) ->
    spawn(
      fun() ->
              receive
                  {io_request, From, ReplyAs, {put_chars, _Encoding, _Chars}} ->
                      From ! {io_reply, ReplyAs, {error, Error}};
                  {io_request, From, ReplyAs, {put_chars, _Encoding, M, F, As}} ->
                      try apply(M, F, As) of
                          _ ->
                              From ! {io_reply, ReplyAs, {error, Error}}
                      catch _:_ ->
                              From ! {io_reply, ReplyAs, {error, format}}
                      end
              end
      end).
"##;

/// The verdict lines DREAM is not yet expected to match, keyed by the tag the
/// probe stamps on them. Both are recorded in `docs/process/backlog.md` with
/// their mechanism; naming them here keeps the rest of the enumeration a hard
/// equality rather than a partial one.
///
/// - `ApplicationMasterDev` is the group leader of a started application.
///   OTP's `application_master:init/3` stores the ATOM `init` as its relay
///   target when its group leader is the `init` process, and
///   `relay_to_group_leader/2` then resolves `whereis(user)` per request.
///   DREAM registers its `init` stub AFTER `run_start_apps`, so every
///   application master froze a boot pid that is dead by the time anyone
///   writes through it, and the relay goes nowhere. Fixing that is a boot
///   ORDERING change, not an io-device one.
/// - A process that made ITSELF its own group leader and then writes through
///   it: OTP's `execute_request/3` refuses with `calling_self`, DREAM's
///   `resolve_gl_device` fast-paths a self group leader to host stdout.
const KNOWN_DIVERGENT_MARKERS: [&str; 2] = ["{dev=application_master}", "{gl=self}"];

fn compile(erlc: &Path, dir: &Path, name: &str, source: &str) {
    let path = dir.join(format!("{name}.erl"));
    std::fs::write(&path, source).expect("write probe source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&path)
        .status()
        .expect("run erlc");
    assert!(status.success(), "the pinned erlc must compile {name}.erl");
}

fn run(binary: PathBuf, dream: bool, otp_root: &Path, dir: &Path) -> String {
    let mut command = Command::new(binary);
    if dream {
        command.arg("erl");
    }
    let out = command
        .args(["-noshell", "-pa"])
        .arg(dir)
        .args(["-eval", "dream_io_device_probe:main()."])
        .env("DREAM_OTP_ROOT", otp_root)
        .env("DREAM_IO_PROBE_DIR", dir)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off")
        .output()
        .expect("run probe");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Keep the probe's own verdict lines, each identified by its ` => ` marker.
///
/// A wrong-device write lands ON a verdict line -- that is exactly how the
/// unregistered-atom bug first showed up, with the misrouted payload glued to
/// the front of the next line -- so the leading text is deliberately KEPT.
/// Stripping it would hide the very divergence the line is evidence of.
fn verdicts(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.contains(" => "))
        .map(|line| line.trim().to_owned())
        .collect()
}

fn comparable(lines: &[String]) -> Vec<&String> {
    lines
        .iter()
        .filter(|line| {
            !KNOWN_DIVERGENT_MARKERS
                .iter()
                .any(|marker| line.contains(marker))
        })
        .collect()
}

#[test]
fn dream_io_device_error_info_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let dir = tempdir("io-device-error-info");
    let erlc = otp_root.join("bin").join("erlc");
    compile(&erlc, &dir, "dream_io_device_probe", PROBE_SRC);

    let oracle = run(otp_root.join("bin").join("erl"), false, &otp_root, &dir);
    let oracle_verdicts = verdicts(&oracle);

    // State the oracle's own claims, so a future OTP that stopped raising here
    // fails on this line rather than quietly turning the comparison into a
    // tautology. One per defect the enumeration closed.
    for expected in [
        // The payload that killed the device. OTP raises and keeps serving.
        "put_chars/1 [a] => exception error: bad argument",
        // The unregistered atom device.
        "*** argument 1: the device does not exist",
        // The dead device, attributed to the device ARGUMENT rather than
        // rendered as an unexplained device error.
        "*** argument 1: the device has terminated",
        // The device must still be alive after the whole enumeration.
        "device_alive => true",
        "after_bad_payload => ok ok",
        // A device that dies with a request in flight resolves its caller.
        "dies_midflight => error:terminated",
        "never_replies_then_killed => error:terminated",
    ] {
        assert!(
            oracle_verdicts.iter().any(|line| line.contains(expected)),
            "the pinned OTP oracle must report {expected:?}; it said:\n{}",
            oracle_verdicts.join("\n")
        );
    }
    assert!(
        oracle_verdicts.iter().all(|line| !line.contains("TIMEOUT")),
        "the oracle must not wedge on any case; it said:\n{}",
        oracle_verdicts.join("\n")
    );

    let dream = run(support::dream_bin(), true, &otp_root, &dir);
    let dream_verdicts = verdicts(&dream);

    // The device must survive the enumeration. Asserted separately from the
    // line-by-line comparison because a dead device makes every LATER line
    // meaningless, and reporting 60 mismatches hides the one that caused them.
    assert!(
        dream_verdicts
            .iter()
            .any(|line| line.contains("device_alive => true")),
        "DREAM's `user` device must still be registered after the enumeration \
         -- a device that dies wedges every later write.\nDREAM raw output:\n{dream}"
    );

    assert_eq!(
        comparable(&dream_verdicts)
            .iter()
            .map(|line| line.as_str())
            .collect::<Vec<_>>(),
        comparable(&oracle_verdicts)
            .iter()
            .map(|line| line.as_str())
            .collect::<Vec<_>>(),
        "DREAM's `io` device error_info must match OTP.\nDREAM raw output:\n{dream}"
    );
}

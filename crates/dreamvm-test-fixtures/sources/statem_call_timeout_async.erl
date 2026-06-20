%% gen_statem composed stress probe: call-timeout-mid-processing + the async
%% request/response surface (send_request / receive_response / check_response).
%%
%% Driven sequence:
%%   1. cast {busy,100} parks the server in a 100ms sleep, then a
%%      gen_statem:call(_, ping, 20) is issued. The 20ms caller timeout expires
%%      while the server is still busy -> the caller gets an exit:{timeout,_}.
%%      OTP's call uses an alias-ref deactivated on timeout, so the server's
%%      LATE reply (sent after the busy work clears) is DROPPED, not delivered:
%%      the caller mailbox must read `clean`. This is the path most likely to
%%      expose a DREAM monitor / alias / selective-receive bug.
%%   2. send_request / receive_response happy path -> {reply,{echoed,hello}}.
%%   3. check_response against an UNRELATED message returns no_reply (the async
%%      req-resp must not mis-claim a foreign message).
%%
%% gen_statem runs as OTP stdlib bytecode, so a divergence routes into DREAM's
%% monitor / alias / timer / selective-receive BIFs. Self-asserts the
%% OTP-29.0.1 trace and returns `pass`.
%%
%% OTP 29.0.1 ground truth (escript oracle, trace/0):
%%   [{call_timeout,{caught_exit,timeout}},
%%    {mailbox,clean},
%%    {async_resp,{reply,{echoed,hello}}},
%%    {check_nomatch,consumed_unrelated},
%%    {async_resp2,{reply,{echoed,world}}}]
%%
%% OTP citations (lib/stdlib/src/gen_statem.erl + gen.erl):
%%   call timeout via alias monitor  -- gen.erl do_call/4 (alias|reply demonitor)
%%   send_request / receive_response -- gen_statem.erl send_request/2,
%%                                      receive_response/2
%%   check_response                  -- gen_statem.erl check_response/2
-module(statem_call_timeout_async).
-behaviour(gen_statem).

-export([run/0, trace/0]).
-export([init/1, callback_mode/0, terminate/3, s/3]).

run() ->
    case trace() =:= expected() of
        true -> pass;
        false -> {fail, trace(), expected()}
    end.

expected() ->
    [{call_timeout, {caught_exit, timeout}},
     {mailbox, clean},
     {async_resp, {reply, {echoed, hello}}},
     {check_nomatch, consumed_unrelated},
     {async_resp2, {reply, {echoed, world}}}].

trace() ->
    {ok, Pid} = gen_statem:start_link(?MODULE, no_observer, []),
    gen_statem:cast(Pid, {busy, 100}),
    CallRes =
        try gen_statem:call(Pid, ping, 20)
        catch exit:Reason -> {caught_exit, element(1, Reason)} end,
    sleep(150),
    Mailbox = receive Any -> {leftover, Any} after 0 -> clean end,
    ReqId = gen_statem:send_request(Pid, {echo, hello}),
    Resp = gen_statem:receive_response(ReqId, 1000),
    ReqId2 = gen_statem:send_request(Pid, {echo, world}),
    self() ! unrelated,
    CheckRes =
        receive
            Msg ->
                case gen_statem:check_response(Msg, ReqId2) of
                    no_reply -> consumed_unrelated;
                    Other -> {unexpected, Other}
                end
        after 100 -> never_got_unrelated
        end,
    Resp2 = gen_statem:receive_response(ReqId2, 1000),
    ok = gen_statem:stop(Pid),
    [{call_timeout, CallRes},
     {mailbox, Mailbox},
     {async_resp, Resp},
     {check_nomatch, CheckRes},
     {async_resp2, Resp2}].

sleep(Ms) -> receive after Ms -> ok end.

init(_) -> {ok, s, none}.
callback_mode() -> state_functions.
terminate(_R, _S, _D) -> ok.

s(cast, {busy, Ms}, D) -> sleep(Ms), {keep_state, D};
s({call, From}, ping, D) -> {keep_state, D, [{reply, From, pong}]};
s({call, From}, {echo, X}, D) -> {keep_state, D, [{reply, From, {echoed, X}}]};
s(_T, _C, D) -> {keep_state, D}.

%% gen_server_callbacks.erl -- stripped-down gen_server behaviour surface.
%%
%% This file declares the same -callback attributes and -optional_callbacks
%% as OTP 28 gen_server.erl (for use as a fixture in rizer-behaviours tests)
%% without the complex internal implementation that uses constructs not yet
%% handled by the rizer-erl-ast parser (fun Var:F/A with variable module).
%%
%% Callback surface sourced from:
%%   ~/github/erlang/otp/lib/stdlib/src/gen_server.erl
%% OTP 28 gen_server declares 9 callbacks; optional set: handle_info/2,
%% handle_continue/2, terminate/2, code_change/3, format_status/1, format_status/2.
-module(gen_server_callbacks).

-callback init(Args :: term()) ->
    {ok, State :: term()} |
    {ok, State :: term(), Action :: term()} |
    ignore |
    {stop, Reason :: term()}.

-callback handle_call(Request :: term(), From :: term(), State :: term()) ->
    {reply, Reply :: term(), NewState :: term()} |
    {reply, Reply :: term(), NewState :: term(), Action :: term()} |
    {noreply, NewState :: term()} |
    {noreply, NewState :: term(), Action :: term()} |
    {stop, Reason :: term(), Reply :: term(), NewState :: term()} |
    {stop, Reason :: term(), NewState :: term()}.

-callback handle_cast(Request :: term(), State :: term()) ->
    {noreply, NewState :: term()} |
    {noreply, NewState :: term(), Action :: term()} |
    {stop, Reason :: term(), NewState :: term()}.

-callback handle_info(Info :: timeout | term(), State :: term()) ->
    {noreply, NewState :: term()} |
    {noreply, NewState :: term(), Action :: term()} |
    {stop, Reason :: term(), NewState :: term()}.

-callback handle_continue(Info :: term(), State :: term()) ->
    {noreply, NewState :: term()} |
    {noreply, NewState :: term(), Action :: term()} |
    {stop, Reason :: term(), NewState :: term()}.

-callback terminate(Reason :: term(), State :: term()) ->
    term().

-callback code_change(OldVsn :: term() | {down, Vsn :: term()},
                      State :: term(),
                      Extra :: term()) ->
    {ok, NewState :: term()} | {error, Reason :: term()}.

-callback format_status(Opt :: normal | terminate,
                        PDict_State :: list()) ->
    Status :: term().

-callback format_status(Status :: term()) ->
    NewStatus :: term().

-optional_callbacks(
    [handle_info/2,
     handle_continue/2,
     terminate/2,
     code_change/3,
     format_status/1,
     format_status/2]).

%% Minimal stub so erlc doesn't complain about empty module.
hello() -> ok.

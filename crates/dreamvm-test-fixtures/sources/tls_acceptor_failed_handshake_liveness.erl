%% tls_acceptor_failed_handshake_liveness.erl
%%
%% Regression fixture for the persistent-TLS-acceptor liveness bug
%% (docs/process/backlog.md: "Persistent TLS acceptor wedges after a client
%% aborts the handshake"). A server that loops
%% `ssl:transport_accept/2` -> `ssl:handshake/2` must keep accepting NEW
%% connections after one client FAILS the handshake. The diagnosed defect: the
%% failed-handshake trap completes but does not re-drive the parked acceptor, so
%% the acceptor's next `transport_accept` never resumes and the listener goes
%% deaf -- a concurrent `ssl:connect` parked behind it never resumes either.
%%
%% Repro shape (single VM, loopback), mirroring the OTP differential
%% (VERDICT listener_stayed_live under OTP 29.0.1):
%%   - listen with `{verify, verify_peer}, {fail_if_no_peer_cert, true}` so a
%%     client that presents NO client cert is rejected at handshake time;
%%   - a PERSISTENT acceptor loop reports each accept/handshake outcome;
%%   - two clients connect in turn with no client cert; both fail the server's
%%     handshake. The observable that matters is that the acceptor processes
%%     BOTH connections -- i.e. its second `transport_accept` resumed.
%%
%% Args: [CertFile, KeyFile] -- PEM paths (binaries) for the server cert/key.
%% The same cert doubles as the CA the client is required to present against,
%% so a no-client-cert connect is rejected. Returns `ok` when the acceptor saw
%% two accept outcomes (listener stayed live), else `error({listener_deaf, N})`.
%%
%% ssl/inet semantics must match C BEAM (ADR 0008): verified against OTP 29.0.1.
-module(tls_acceptor_failed_handshake_liveness).
-export([run/2]).

run(CertFileBin, KeyFileBin) ->
    %% ssl's BIF surface is native in DREAM (no application start needed); the
    %% acceptor-model harness drives it directly, exactly like the gen_tcp
    %% ranch fixture.
    Cert = to_path(CertFileBin),
    Key = to_path(KeyFileBin),
    ListenOpts = [binary, {active, false}, {reuseaddr, true},
                  {certfile, Cert}, {keyfile, Key},
                  {verify, verify_peer}, {cacertfile, Cert},
                  {fail_if_no_peer_cert, true}],
    {ok, LSock} = ssl:listen(0, ListenOpts),
    {ok, {_Addr, Port}} = ssl:sockname(LSock),
    Self = self(),

    %% Persistent acceptor: transport_accept -> handshake, report each outcome,
    %% then loop. This is the ranch/ssl acceptor model that wedges.
    spawn(fun() -> acc_loop(LSock, Self, 1) end),

    %% Client connects with NO client cert; the server rejects it. Each connect
    %% drives one round through the acceptor loop.
    Connect = fun(N) ->
        spawn(fun() ->
            R = ssl:connect("localhost", Port,
                            [binary, {active, false}, {verify, verify_none}],
                            4000),
            Self ! {client, N, classify(R)}
        end)
    end,
    Connect(1),
    %% Let the first failed handshake settle so the acceptor loops back to its
    %% NEXT transport_accept before the second client arrives. `receive after`
    %% is the dependency-free sleep (no `timer` module in this fixture harness).
    %% Sized for full-workspace parallel load: under host CPU contention the
    %% scheduler needs more wall-clock to loop the acceptor back around.
    receive after 2000 -> ok end,
    Connect(2),

    %% Collect outcomes. The liveness assertion is purely on the acceptor: did
    %% it see TWO accept outcomes (its second transport_accept resumed)? The
    %% per-message timeout is sized for parallel load (each accept/handshake
    %% cycle can take up to the transport_accept/handshake caps above).
    Got = collect(4, []),
    ssl:close(LSock),
    Accepts = [X || {acceptor, _, _} = X <- Got],
    case length(Accepts) >= 2 of
        true -> ok;
        false -> error({listener_deaf, length(Accepts), lists:reverse(Got)})
    end.

to_path(B) when is_binary(B) -> binary_to_list(B);
to_path(L) when is_list(L) -> L.

classify({ok, _}) -> ok;
classify({error, R}) -> {error, R}.

acc_loop(LSock, Reply, N) ->
    %% The transport_accept/handshake timeouts are wall-clock bounds sized for
    %% full-workspace parallel load: under host CPU contention DREAM's
    %% scheduler gets a fraction of the wall-clock, so a 3s OTP-sized budget
    %% can fire before the trap-completion path resumes the acceptor. 15s
    %% gives comfortable headroom (~5x the isolation time) without masking the
    %% regression this test pins (a wedged acceptor never resumes regardless
    %% of the budget).
    case ssl:transport_accept(LSock, 15000) of
        {ok, TSock} ->
            HR = ssl:handshake(TSock, 15000),
            Reply ! {acceptor, N, classify(HR)},
            acc_loop(LSock, Reply, N + 1);
        {error, Reason} ->
            Reply ! {acceptor, N, {accept_error, Reason}},
            acc_loop(LSock, Reply, N + 1)
    end.

collect(0, Acc) -> Acc;
collect(K, Acc) ->
    receive
        M -> collect(K - 1, [M | Acc])
    after 30000 ->
        Acc
    end.

-module(receive_self_signal_driver).
-export([run/0]).

%% The pinned assembly retains LoopRec's candidate across both selected BIFs.
run() ->
    self() ! first,
    self() ! second,
    Self = self(),
    Exit = {'EXIT', Self, self_signal_reason},
    {matched, {messages, [first, second, Exit]},
              {messages, [second, Exit]}} = receive_self_exit_probe:run(),
    {messages, [second, Exit]} = process_info(self(), messages),
    ok.

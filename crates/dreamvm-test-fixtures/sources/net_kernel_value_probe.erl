-module(net_kernel_value_probe).
-export([run/0]).

run() ->
    {net_kernel:longnames(), net_kernel:dflag_unicode_io(self())}.

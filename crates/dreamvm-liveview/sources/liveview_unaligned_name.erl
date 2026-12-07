%% Looks a view up by a name that is whole bytes but starts three bits into its
%% backing binary. Rust cannot encode such an argument.
-module(liveview_unaligned_name).
-export([template/1]).

template(View) ->
    <<_:3, Name/binary>> = <<0:3, View/binary>>,
    dreamvm_liveview:template(Name).

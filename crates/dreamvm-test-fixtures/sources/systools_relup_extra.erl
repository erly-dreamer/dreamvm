%% Second module for the systools:make_relup probe's richer appup: it is
%% ADDED in the v2 upgrade ({add_module, systools_relup_extra}) and DELETED in
%% the downgrade, so the relup exercises systools_rc's add/remove/purge
%% instruction expansion alongside the gen_server-style {update, M, {advanced,
%% Extra}} suspend/code_change/resume sequence on systools_relup_mod.
-module(systools_relup_extra).
-vsn("1").
-export([x/0]).
x() -> ok.

%% v1 module for the systools:make_relup BUILD-side probe. A trivial module
%% with an explicit -vsn so the appup version matching has a concrete module
%% version to load. The v2 counterpart (systools_relup_mod_v2.erl) shares the
%% module name `systools_relup_mod` and bumps -vsn + the return value; the probe
%% writes the v2 .beam under a relapp-2 ebin so make_relup sees a changed module.
-module(systools_relup_mod).
-vsn("1").
-export([v/0]).
v() -> 1.

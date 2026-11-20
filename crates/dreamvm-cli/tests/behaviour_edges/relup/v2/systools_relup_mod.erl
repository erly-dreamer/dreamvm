%% v2 counterpart of systools_relup_mod (same module name, bumped -vsn + value).
%% Compiled to a distinct fixture stem (systools_relup_mod_v2) so both versions
%% can be committed; the probe writes this one's bytes as systools_relup_mod.beam
%% under the relapp-2 ebin. See systools_make_relup_probe.rs.
-module(systools_relup_mod).
-vsn("2").
-export([v/0]).
v() -> 2.

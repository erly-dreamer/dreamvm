#!/usr/bin/env escript
%%% Regenerates iso_probe_a.beam and iso_probe_b.beam: module iso_probe with
%%% val/0 returning 101 and 202. Both are one module name, which a plain
%%% sources/ entry cannot hold twice.
%%%
%%% Regenerate with the mise-pinned OTP, from this directory:
%%%   mise exec -- escript gen.escript
%%%   cp iso_probe_a.beam iso_probe_b.beam ../
%%%   cargo xtask refresh-fixture-provenance
main(_) ->
    lists:foreach(
      fun({Stem, Val}) ->
              {ok, iso_probe, Bin} =
                  compile:file("iso_probe",
                               [{d, 'VAL', Val}, binary, deterministic, report_errors]),
              ok = file:write_file(Stem ++ ".beam", Bin),
              io:format("wrote ~s.beam (~p bytes)~n", [Stem, byte_size(Bin)])
      end, [{"iso_probe_a", 101}, {"iso_probe_b", 202}]).

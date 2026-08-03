%% Real high-X register pressure for the RA-6 shadow storage tournament.
%%
%% over8/9 crosses the small process-inline bank. over16/17 also crosses the
%% dirty scheduler cache. Returning every argument keeps each input observable
%% and prevents the compiler from deleting the high register operands.
-module(register_storage_pressure).
-export([over8/9, over16/17]).

over8(A0, A1, A2, A3, A4, A5, A6, A7, A8) ->
    {A0, A1, A2, A3, A4, A5, A6, A7, A8}.

over16(A0, A1, A2, A3, A4, A5, A6, A7, A8,
       A9, A10, A11, A12, A13, A14, A15, A16) ->
    {A0, A1, A2, A3, A4, A5, A6, A7, A8,
     A9, A10, A11, A12, A13, A14, A15, A16}.

%% Native records (OTP 29 typed records) -- DREAM interp-path fixture.
%%
%% Exercises every native-record opcode DREAM implements:
%%   put_record (create local, create external, update),
%%   get_record_field / get_record_elements (field read + pattern match),
%%   is_any_native_record / is_native_record (matching),
%%   is_record_accessible (external field access), and the
%%   erlang:is_record/1,2,3 BIFs.
%%
%% Every export returns a plain term (atom / int / tuple / boolean) so the
%% result byte-matches an OTP 29 oracle across the VM boundary. Compiled with
%% the mise-pinned OTP 29 erlc.
-module(native_records).
-export([mk_get/2, defaults/0, update/2, rname/1,
         isrec1/1, isrec2/2, isrec3/3,
         is_record_small_boundaries/0,
         ext_mk_get/2, accessible/1,
         err_novalue/0, err_badfield_create/0, err_badfield_update/1,
         err_badfield_read/0, err_badrecord_read/1, err_badrecord_update/1,
         gc_stress/1,
         update_register_fixed/1, update_literal_fixed/1, create_fixed/1,
         canonical_empty_tuple_probe/1, canonical_empty_tuple_receiver/1,
         canonical_empty_tuple_pterm_info/1, canonical_empty_tuple_receive/1]).

%% Local (unexported) records.
-record #point{x=0, y=0}.
-record #withdef{a=1, b=[x,y,z], c={tag,1}, d=#{k => v}}.

%% Exported records (accessible from other modules; the external `#Mod:Name{}`
%% form defers field-presence checks to runtime, which is how the badfield /
%% novalue runtime errors are reachable).
-export_record([pt3, mand]).
-record #pt3{x=0, y=0, z=0}.
-record #mand{req, opt=42}.         % req is mandatory (no default)

id(X) -> X.

%% --- create local + field read -----------------------------------------
mk_get(X, Y) ->
    P = #point{x=X, y=Y},
    {P#point.x, P#point.y}.

%% --- create with defaults ----------------------------------------------
defaults() ->
    R = #withdef{},
    {R#withdef.a, R#withdef.b, R#withdef.c, R#withdef.d}.

%% --- update-copy (unchanged fields preserved) --------------------------
update(X, NewX) ->
    P0 = #point{x=X, y=99},
    P1 = P0#point{x=NewX},
    {P1#point.x, P1#point.y}.

%% --- bounded repeated native-record updates for the owning Interp bench --
%% The two update loops keep a live record in the recursive loop state. The
%% register case supplies a changing X-register value; the literal case
%% repeatedly supplies one compound module literal. The create loop is the
%% neighboring opcode-shape control and does not update an existing record.
update_register_fixed(N) when is_integer(N), N >= 0 ->
    update_register_fixed(N, #point{x=0, y=99}, 0).

update_register_fixed(0, P, Sum) ->
    {0, Sum, P#point.x, P#point.y};
update_register_fixed(N, P, Sum) ->
    P1 = P#point{x=N},
    update_register_fixed(N - 1, P1, Sum + N).

update_literal_fixed(N) when is_integer(N), N >= 0 ->
    update_literal_fixed(N, #point{x=0, y=99}, 0).

update_literal_fixed(0, P, Count) ->
    {0, Count, P#point.x, P#point.y};
update_literal_fixed(N, P, Count) ->
    P1 = P#point{x={f17_literal, [17, {nested, 29}]}},
    update_literal_fixed(N - 1, P1, Count + 1).

create_fixed(N) when is_integer(N), N >= 0 ->
    create_fixed(N, 0).

create_fixed(0, Sum) ->
    {0, Sum};
create_fixed(N, Sum) ->
    P = #point{x=N, y=99},
    create_fixed(N - 1, Sum + P#point.x).

%% --- pattern match on record name (is_native_record) -------------------
rname(a) -> nm(#point{x=1, y=2});
rname(b) -> nm(#pt3{});
rname(other) -> nm({not_a, record}).

nm(#point{}) -> point;
nm(#pt3{}) -> pt3;
nm(_) -> other.

%% --- is_record/1,2,3 (dynamic, real BIF) -------------------------------
isrec1(Sel) -> is_record(pick(Sel)).
isrec2(Sel, Name) -> is_record(pick(Sel), id(Name)).
isrec3(Sel, Mod, Name) -> is_record(pick(Sel), id(Mod), id(Name)).

%% OTP's `is_record/3` accepts only an OTP small integer as the tuple arity.
%% Keep these values dynamic so the real CallExt3 survives compilation. The
%% last two values fit DREAM's physical i61 immediate but are OTP bignums.
is_record_small_boundaries() ->
    [capture_is_record_size((1 bsl 59) - 1),
     capture_is_record_size(-(1 bsl 59)),
     capture_is_record_size(1 bsl 59),
     capture_is_record_size(-(1 bsl 59) - 1)].

capture_is_record_size(Size) ->
    Term = {selected_record},
    Tag = selected_record,
    try erlang:is_record(Term, Tag, id(Size)) of
        Value -> {ok, Value}
    catch
        Class:Reason:Stacktrace ->
            [{Module, Function, Arguments,
              [{error_info, #{module := ErrorModule}}]} | _] = Stacktrace,
            {Class, Reason,
             {Module, Function, Arguments, ErrorModule}}
    end.

pick(point) -> #point{x=1, y=2};
pick(pt3) -> #pt3{};
pick(notrec) -> {a, b, c}.

%% --- external (exported) record create + read --------------------------
ext_mk_get(X, Y) ->
    P = #?MODULE:pt3{x=X, y=Y, z=id(0)},
    {P#?MODULE:pt3.x, P#?MODULE:pt3.y, P#?MODULE:pt3.z}.

%% --- accessibility (external field access on exported vs local) --------
accessible(exported) ->
    R = #pt3{x=7},
    try R#?MODULE:pt3.x of V -> {ok, V} catch error:E -> {error, E} end;
accessible(wrong) ->
    %% A #point{} is local (not exported); accessing it as #?MODULE:pt3 must fail.
    R = #point{x=1, y=2},
    try R#?MODULE:pt3.x of V -> {ok, V} catch error:E -> {error, E} end.

%% --- error cases (returned as reasons for differential match) ----------
%% novalue: external create of mand{} without its mandatory 'req' field.
err_novalue() ->
    try id(#?MODULE:mand{opt=id(9)}) of _ -> ok catch error:E -> E end.

%% badfield: external create naming a field pt3 does not have.
err_badfield_create() ->
    try id(#?MODULE:pt3{bad=id(1)}) of _ -> ok catch error:E -> E end.

%% badfield: external update naming a field pt3 does not have.
err_badfield_update(X) ->
    P = #pt3{x=X},
    try P#?MODULE:pt3{bad=id(9)} of _ -> ok catch error:E -> E end.

%% badfield: external read naming a field pt3 does not have.
err_badfield_read() ->
    P = #pt3{x=1},
    try P#?MODULE:pt3.bad of V -> {ok, V} catch error:E -> E end.

%% badrecord: read a #point.x field from a term that is not a #point.
err_badrecord_read(Sel) ->
    R = pick(Sel),
    try R#point.x of V -> {ok, V} catch error:E -> E end.

%% badrecord: update a #point from a term that is not a #point.
err_badrecord_update(Sel) ->
    R = pick(Sel),
    try R#point{x=id(5)} of _ -> ok catch error:E -> E end.

%% --- GC stress: build many records under heap pressure, then verify every
%% field survived intact. The allocation of N records plus the intermediate
%% lists drives the production moving collector, which must trace
%% each record's field values; a mistraced field shows up as a mismatch here.
gc_stress(N) ->
    L = [#point{x=I, y=I * I} || I <- lists:seq(1, N)],
    %% Extra allocation churn to provoke a collection while L (and its records)
    %% are live roots.
    _Churn = lists:sum([X * X || X <- lists:seq(1, N)]),
    Bad = [I || {I, P} <- lists:zip(lists:seq(1, N), L),
                (P#point.x =/= I) orelse (P#point.y =/= I * I)],
    length(Bad).

%% Compare actual runtime producers with the module literal inside the receiver.
canonical_empty_tuple_probe(N) ->
    Empty = erlang:make_tuple(N - N, unused),
    Decoded = erlang:binary_to_term(<<131,104,0>>),
    Literal = id({}),
    #{Empty := value} = #{Decoded => value},
    {tuple_size(Empty), Empty =:= Literal, Empty < {one}, Empty =/= [],
     erlang:phash2(Empty) =:= erlang:phash2(Literal),
     term_to_binary(Empty), erts_debug:flat_size(Empty),
     erts_debug:same(Empty, Decoded)}.

canonical_empty_tuple_receiver(N) ->
    Parent = self(),
    Receiver = spawn(?MODULE, canonical_empty_tuple_receive, [Parent]),
    Receiver ! {erlang:make_tuple(N - N, unused), {}},
    receive Result -> Result end.

canonical_empty_tuple_receive(Parent) ->
    receive {First, Second} ->
        Parent ! {erts_debug:same(First, Second),
                  erts_debug:same(First, {}),
                  First =:= {}, term_to_binary(First)}
    end.

canonical_empty_tuple_pterm_info(_N) ->
    [begin
         persistent_term:erase(Key),
         Before = maps:get(memory, persistent_term:info()),
         persistent_term:put(Key, Value),
         After = maps:get(memory, persistent_term:info()),
         persistent_term:erase(Key),
         After - Before
     end || {Key, Value} <- [{ {}, {} }, {7, {}}, { {}, {{}} }, { {{}}, {} }]].

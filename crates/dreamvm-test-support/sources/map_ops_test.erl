%% Exercises: get_map_elements, put_map_assoc, put_map_exact, is_map.
%%
%% OTP source: erts/emulator/beam/jit/x86/instr_map.cpp
%%   emit_i_get_map_elements (line 422): binary-search key lookup
%%   put_map_assoc / put_map_exact: erts_maps_put / badkey error
-module(map_ops_test).
-compile([{nowarn_possibly_unsafe_function, {erlang, list_to_atom, 1}}]).
-compile({no_inline, [literal_tuple/0, literal_child_map/0,
                      tail_map_put/3, tail_map_update/3]}).
-export([tail_map_put/3, tail_map_update/3, tail_map_bif_replay/2]).
-export([term_control/2, term_control_replay/2]).
-export([
    literal_identity_across_gc/0,
    literal_identity_after_self_send/0,
    literal_hamt_child_identity_across_gc/0,
    get_key/2,
    assoc_key/3,
    assoc_guarded/3,
    flat_update_matrix/0,
    literal_compound_update/0,
    literal_compound_update/1,
    map_update_effective_operands_fixed_work/1,
    flat_promote/3,
    flat_gc_replace/2,
    early_service_gc_replace/2,
    gc_overlay/2,
    gc_requester/1,
    hd_result/1,
    hd_guard/2,
    tl_result/1,
    tl_guard/2,
    tuple_size_result/1,
    tuple_size_guard/2,
    map_size_result/1,
    map_size_guard/1,
    element_result/2,
    element_guard/2,
    byte_size_result/1,
    byte_size_sub_binary/1,
    byte_size_tail_3/1,
    byte_size_tail_9/1,
    byte_size_guard/1,
    bit_size_result/1,
    bit_size_sub_binary/1,
    bit_size_tail_3/1,
    bit_size_tail_9/1,
    bit_size_guard/1,
    erlang_binary_part_2_result/2,
    erlang_binary_part_3_result/3,
    erlang_binary_part_2_guard/3,
    erlang_binary_part_3_guard/4,
    binary_part_2_result/2,
    binary_part_3_result/3,
    binary_part_unaligned_thresholds/1,
    is_binary_result/1,
    is_binary_zero_sub_binary/1,
    is_binary_unaligned_sub_binary/1,
    is_binary_bitstring_result/1,
    is_binary_guard/1,
    not_result/1,
    not_guard/2,
    and_result/2,
    and_guard/3,
    or_result/2,
    or_guard/3,
    is_list_result/1,
    is_list_guard/1,
    is_record_cases/0,
    is_record_2_result/2,
    is_record_3_result/3,
    is_integer_result/1,
    is_integer_guard/1,
    is_number_result/1,
    is_number_guard/1,
    is_tuple_result/1,
    is_tuple_guard/1,
    is_tuple_native_record_result/0,
    is_tuple_fun_result/0,
    is_tuple_pid_result/0,
    list_to_atom_result/1,
    list_to_atom_gc_bif/1,
    list_to_atom_repeat/1,
    is_function_arity_result/2,
    is_function_arity_guard/2,
    is_function_arity_fixed_guard/1,
    is_function_arity_guard_probe/2,
    is_function_local_result/1,
    is_function_external_result/1,
    is_function_local_guard/1,
    is_function_external_guard/1,
    is_function_local_fixed_guard/0,
    is_integer_range_result/3,
    is_integer_range_guard/3,
    is_atom_result/1,
    is_atom_guard/1,
    is_boolean_result/1,
    is_boolean_guard/1,
    abs_result/1,
    abs_guard/2,
    float_result/1,
    float_guard/2,
    floor_result/1,
    floor_guard/2,
    trunc_result/1,
    trunc_guard/2,
    round_result/1,
    round_guard/2,
    neg_result/1,
    neg_guard/2,
    bnot_result/1,
    bnot_max_result/1,
    bnot_guard/2,
    band_result/2,
    band_guard/3,
    band_cost_run/3,
    bor_result/2,
    bor_guard/3,
    bsl_result/2,
    bsl_max_result/2,
    bsl_guard/3,
    bsr_result/2,
    bsr_max_result/2,
    bsr_guard/3,
    bxor_result/2,
    bxor_max_result/2,
    bxor_guard/3,
    div_result/2,
    div_max_result/2,
    div_guard/3,
    rem_result/2,
    rem_max_result/2,
    rem_guard/3,
    is_map_key_result/2,
    is_map_key_guard/2,
    map_get_result/2,
    maps_find_result/2,
    maps_take_result/2,
    maps_find_error/2,
    map_get_guard/3,
    exact_key/3,
    check_map/1,
    call_assoc_key/3,
    get_pair/3,
    get_dynamic_literal/2,
    get_from_literal/1,
    get_pair_guarded/4,
    has_keys/3,
    has_literal/1,
    preserve_on_miss/4
]).

%% One local OTP 29 native record keeps both native arms observable without
%% asking ETF to represent a VM-private native-record value.
-record #selected_native{value=selected}.

%% get_map_elements: destructure a map by key
get_key(Map, Key) ->
    #{Key := Value} = Map,
    Value.

%% The identity call makes the first value cross a call while the second stays
%% live, giving the lowered map operations both X and Y destination shapes.
get_pair(Map, First, Second) ->
    #{First := One, Second := Two} = Map,
    {id(One), Two}.

%% One dynamic key and one activated literal key share one source pattern.
get_dynamic_literal(Map, Key) ->
    #{Key := Dynamic, activated_key := Literal} = Map,
    {Dynamic, Literal}.

%% The map itself may be an activated module literal while its key is dynamic.
get_from_literal(Key) ->
    #{Key := Value} = #{1 => {literal, value}, 2 => other},
    Value.

%% A miss preserves the unrelated live sentinel used by the fallback clause.
get_pair_guarded(Map, First, Second, Sentinel) ->
    case Map of
        #{First := One, Second := Two} -> {One, Two, Sentinel};
        _ -> {absent, Sentinel}
    end.

id(Value) -> Value.

%% Keep each update on a separate opcode across an identity call. The first
%% update imports an activated Flat source, the next two operate on the
%% resident Flat result, and the final missing key is later in the loader atom
%% table but earlier in lexical atom order than the first source key.
flat_update_matrix() ->
    Base = id(#{
        zz_map_loader_first => before,
        aa_map_loader_second => 2,
        mm_map_loader_third => 3
    }),
    Replaced = id(Base#{zz_map_loader_first := updated}),
    Existing = maps:get(zz_map_loader_first, Replaced),
    Same = id(Replaced#{zz_map_loader_first := Existing}),
    Inserted = id(Same#{bb_map_loader_inserted => 4}),
    {
        4,
        maps:get(zz_map_loader_first, Inserted),
        maps:get(aa_map_loader_second, Inserted),
        maps:get(mm_map_loader_third, Inserted),
        maps:get(bb_map_loader_inserted, Inserted)
    }.

%% The input is a resident 32-pair Flat map. The first missing assoc promotes
%% it to a HAMT, and the second point update must find the independently
%% allocated exact-equal compound key in that promoted result.
flat_promote(Map, FirstKey, EqualKey) ->
    Promoted = id(Map#{FirstKey => first}),
    Updated = id(Promoted#{EqualKey => second}),
    #{EqualKey := Value} = Updated,
    {Value, 33}.

%% A resident Flat map containing a compound Hybrid key forces bounded exact
%% membership and ordering work. The selected scheduler oracle interrupts that
%% work with major collections before the update may settle.
early_service_gc_replace(Map, EqualKey) ->
    Ready = id(Map),
    flat_gc_replace(Ready, EqualKey).

flat_gc_replace(Map, EqualKey) ->
    Updated = id(Map#{EqualKey => second}),
    #{EqualKey := Value} = Updated,
    {Value, 1}.

%% The identity call keeps the large literal as an activated HAMT source. The
%% first update creates a resident overlay entry, and the second update must
%% find the exact-equal independently allocated key through that overlay.
gc_overlay(FirstKey, EqualKey) ->
    Base = id(#{
        0 => 0, 1 => 1, 2 => 2, 3 => 3, 4 => 4, 5 => 5,
        6 => 6, 7 => 7, 8 => 8, 9 => 9, 10 => 10, 11 => 11,
        12 => 12, 13 => 13, 14 => 14, 15 => 15, 16 => 16,
        17 => 17, 18 => 18, 19 => 19, 20 => 20, 21 => 21,
        22 => 22, 23 => 23, 24 => 24, 25 => 25, 26 => 26,
        27 => 27, 28 => 28, 29 => 29, 30 => 30, 31 => 31,
        32 => 32
    }),
    First = Base#{FirstKey => first},
    Second = First#{EqualKey => second},
    Observed = id(Second),
    #{EqualKey := Value} = Observed,
    {Value, 34}.

%% Request one real system-task collection and consume its exact reply so the
%% scheduler oracle can prove completion before map settlement.
gc_requester(Target) ->
    ok = erts_internal:request_system_task(
        Target,
        normal,
        {garbage_collect, 93103, major}
    ),
    receive
        {garbage_collect, 93103, true} -> ok
    end.

%% Keep hd/1's proper-list, improper-list, and badarg semantics observable
%% through a real fixed Bif1. The exceptional path preserves the original
%% argument and exact public BIF frame.
hd_result(Value) ->
    try erlang:hd(Value) of
        Head -> {ok, Head}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% An empty list or nonlist in guard position follows the fail label without
%% materializing the expression form's badarg terminal.
hd_guard(Value, Expected) when hd(Value) =:= Expected -> Expected;
hd_guard(_, _) -> not_hd.

%% Keep tl/1's exact proper and improper list tails observable through a real
%% fixed Bif1. Wrapping the returned tail proves the provider's child term is
%% usable by the calling BEAM function after destination settlement.
tl_result(Value) ->
    try erlang:tl(Value) of
        Tail -> {ok, Tail}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% Empty lists and noncons terms follow the fail label without materializing
%% the expression form's badarg terminal.
tl_guard(Value, Expected) when tl(Value) =:= Expected -> Expected;
tl_guard(_, _) -> not_tl.

%% Keep tuple_size/1's direct tuple-header semantics observable through a real
%% fixed non-GC Bif1. The exceptional path preserves the original argument and
%% exact public BIF frame.
tuple_size_result(Value) ->
    try erlang:tuple_size(Value) of
        Size -> {ok, Size}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% A non-tuple guard operand follows the Bif1 fail label without materializing
%% the expression form's badarg terminal.
tuple_size_guard(Value, Expected)
  when tuple_size(Value) =:= Expected -> Expected;
tuple_size_guard(_, _) -> not_tuple.

%% Keep both the successful and exceptional map_size/1 paths observable from
%% real bytecode. The selected scheduler differential supplies empty, Flat,
%% and HAMT maps. Its exception row also requires OTP's exact BIF top frame,
%% including the original argument and erl_erts_errors metadata.
map_size_result(Value) ->
    try map_size(Value) of
        Size -> {ok, Size}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% A non-map in guard position selects the fail label. It must not materialize
%% the badmap exception used by the expression form above.
map_size_guard(Value) when map_size(Value) > 0 -> nonempty;
map_size_guard(_) -> not_map.

%% Keep element/2's selected provider observable through real bytecode. The
%% error row preserves both original arguments and the exact public BIF frame.
element_result(Index, Tuple) ->
    try erlang:element(Index, Tuple) of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenIndex, SeenTuple], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenIndex,
                        SeenTuple,
                        erl_erts_errors
                    }}
            end
    end.

%% A rejected element/2 guard follows its fail label without materializing the
%% expression form's badarg terminal.
element_guard(Index, Tuple) when element(Index, Tuple) =:= selected -> selected;
element_guard(_, _) -> not_element.

%% Keep byte_size/1's selected provider observable through real bytecode. The
%% error row preserves the original argument and exact public BIF frame.
byte_size_result(Value) ->
    try erlang:byte_size(Value) of
        Size -> {ok, Size}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% Produce a nonempty byte-aligned sub-binary before invoking byte_size/1.
byte_size_sub_binary(<<_:8, Tail/binary>>) -> erlang:byte_size(Tail).

%% Produce partial-byte sub-binaries through the match path. byte_size/1 uses
%% ceiling division, so these 3-bit and 9-bit values occupy one and two bytes.
byte_size_tail_3(<<_:5, Tail/bitstring>>) -> erlang:byte_size(Tail).
byte_size_tail_9(<<_:7, Tail/bitstring>>) -> erlang:byte_size(Tail).

%% A rejected byte_size/1 guard follows its fail label without materializing
%% the expression form's badarg terminal.
byte_size_guard(Value) when byte_size(Value) =:= 2 -> two_bytes;
byte_size_guard(_) -> not_bitstring.

%% Keep binary:encode_hex1/2's bit_size/1 route observable through a real
%% fixed GcBif1. The error row preserves the original argument and exact
%% public BIF frame.
bit_size_result(Value) ->
    try erlang:bit_size(Value) of
        Size -> {ok, Size}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% Invoke bit_size/1 directly on advanced live match contexts. These windows
%% prove that the BIF observes the remaining bits, not the backing extent.
bit_size_sub_binary(<<_:8, Tail/binary>>) -> erlang:bit_size(Tail).
bit_size_tail_3(<<_:5, Tail/bitstring>>) -> erlang:bit_size(Tail).
bit_size_tail_9(<<_:7, Tail/bitstring>>) -> erlang:bit_size(Tail).

%% A rejected bit_size/1 guard follows its GcBif1 fail label without
%% materializing the expression form's badarg terminal.
bit_size_guard(Value) when bit_size(Value) =:= 9 -> nine_bits;
bit_size_guard(_) -> not_bitstring.

%% Keep all four public binary-part MFAs distinct. erlang:binary_part/{2,3}
%% lower as fixed GcBif instructions and are guard-safe, while binary:part/{2,3}
%% remain CallExt instructions. The normalized exception retains the exact
%% original argument list and OTP error-info module for each public route.
erlang_binary_part_2_result(Subject, PosLen) ->
    try erlang:binary_part(Subject, PosLen) of
        Part -> {ok, Part}
    catch
        error:Reason:Stack -> binary_part_error(Reason, Stack)
    end.

erlang_binary_part_3_result(Subject, Start, Length) ->
    try erlang:binary_part(Subject, Start, Length) of
        Part -> {ok, Part}
    catch
        error:Reason:Stack -> binary_part_error(Reason, Stack)
    end.

binary_part_2_result(Subject, PosLen) ->
    try binary:part(Subject, PosLen) of
        Part -> {ok, Part}
    catch
        error:Reason:Stack -> binary_part_error(Reason, Stack)
    end.

binary_part_3_result(Subject, Start, Length) ->
    try binary:part(Subject, Start, Length) of
        Part -> {ok, Part}
    catch
        error:Reason:Stack -> binary_part_error(Reason, Stack)
    end.

binary_part_error(Reason, [
    {Module, Function, Arguments, [{error_info, #{module := ErrorModule}}]} | _
]) ->
    {error, Reason, {Module, Function, Arguments, ErrorModule}}.

%% The guarded routes must branch through their nonzero GcBif fail labels and
%% never materialize the expression form's badarg exception.
erlang_binary_part_2_guard(Subject, PosLen, Expected)
  when erlang:binary_part(Subject, PosLen) =:= Expected -> selected;
erlang_binary_part_2_guard(_, _, _) -> not_part.

erlang_binary_part_3_guard(Subject, Start, Length, Expected)
  when erlang:binary_part(Subject, Start, Length) =:= Expected -> selected;
erlang_binary_part_3_guard(_, _, _, _) -> not_part.

%% The source window begins five bits into a larger root. All four results are
%% whole-byte values, but the 64-byte rows copy and the 65-byte rows retain the
%% original root under OTP's 512-bit ownership boundary. The selected term
%% evidence proves that hidden ownership contract without adding a public
%% referenced_byte_size shim to this runtime composition test.
binary_part_unaligned_thresholds(<<_:5, Tail/binary>>) ->
    {
        erlang:binary_part(Tail, 0, 64),
        erlang:binary_part(Tail, {1, 64}),
        binary:part(Tail, 0, 65),
        binary:part(Tail, {1, 65})
    }.

%% Keep argparse's value-producing is_binary/1 route as a real fixed Bif1.
%% A binary is any bitstring whose exact length is divisible by eight; the
%% backing bit offset is not observable and the zero-length value qualifies.
is_binary_result(Value) ->
    erlang:is_binary(Value).

is_binary_zero_sub_binary(<<_:3, Tail:0/bitstring, _/bitstring>>) ->
    erlang:is_binary(Tail).

is_binary_unaligned_sub_binary(<<_:3, Tail:8/bitstring, _/bitstring>>) ->
    erlang:is_binary(Tail).

%% The guard proves the partial value remains a bitstring while the result
%% distinguishes it from a byte-aligned binary.
is_binary_bitstring_result(Value) when is_bitstring(Value) ->
    {erlang:is_binary(Value), bitstring}.

%% The separate guard route must remain an IsBinary test with a nonzero fail
%% label rather than calling the value-producing BIF.
is_binary_guard(Value) when is_binary(Value) -> binary;
is_binary_guard(_) -> not_binary.

%% Keep not/1's exact boolean-atom contract observable through a real fixed
%% Bif1. The exceptional path preserves the original argument and public BIF
%% frame.
not_result(Value) ->
    try not Value of
        Result -> {ok, Result}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Seen], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Seen,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid values in guard position follow the fail label without materializing
%% the expression form's badarg terminal.
not_guard(Value, Expected) when (not Value) =:= Expected -> Expected;
not_guard(_, _) -> not_boolean.

%% Keep strict and/2 observable through a real fixed Bif2. Both operands must
%% be exact booleans, so false on either side does not skip validation of the
%% other operand. The exceptional path preserves both original arguments.
and_result(Left, Right) ->
    try Left and Right of
        Result -> {ok, Result}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenLeft,
                        SeenRight,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid values in guard position follow the fail label, including the
%% strict false-and-invalid and invalid-and-false cases.
and_guard(Left, Right, Expected)
  when (Left and Right) =:= Expected -> Expected;
and_guard(_, _, _) -> not_boolean.

%% Keep strict or/2 observable through the same real non-GC Bif2 used by
%% inet6_udp. Both operands must be exact booleans, so true on either side
%% does not skip validation of the other operand. The exceptional path
%% preserves both original arguments.
or_result(Left, Right) ->
    try Left or Right of
        Result -> {ok, Result}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenLeft,
                        SeenRight,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid values in guard position follow the fail label, including the
%% strict true-or-invalid and invalid-or-true cases.
or_guard(Left, Right, Expected)
  when (Left or Right) =:= Expected -> Expected;
or_guard(_, _, _) -> not_boolean.

%% OTP's is_list/1 test is deliberately shallow: nil and every cons cell pass,
%% including improper lists whose tail is not another list. Keep the value form
%% as the real fixed Bif1 used by erl_anno:is_string/1.
is_list_result(Value) ->
    erlang:is_list(Value).

%% The guarded form must remain the dedicated IsList test with a nonzero fail
%% label, while preserving the same nil-or-cons rule as the value-producing BIF.
is_list_guard(Value) when is_list(Value) -> list;
is_list_guard(_) -> not_list.

%% Keep the weak tuple-record and native-record name routes behind a dynamic
%% tag so the compiler emits the real non-GC Bif2 used by erl_eval.
is_record_2_result(Subject, Tag) ->
    try erlang:is_record(Subject, id(Tag)) of
        Result -> {ok, Result}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenSubject, SeenTag], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenSubject,
                        SeenTag,
                        erl_erts_errors
                    }}
            end
    end.

%% A dynamic third operand keeps the tuple-size and native module/name arms on
%% the real CallExt3 route used by erl_eval. The wrapper preserves all three
%% original arguments and exact OTP error metadata on Badarg.
is_record_3_result(Subject, TagOrModule, SizeOrName) ->
    try erlang:is_record(Subject, id(TagOrModule), id(SizeOrName)) of
        Result -> {ok, Result}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenSubject, SeenTag, SeenThird],
                  [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenSubject,
                        SeenTag,
                        SeenThird,
                        erl_erts_errors
                    }}
            end
    end.

%% Return only ETF-portable observations. Native stays private to this module,
%% while its /2 name and /3 module/name identities are tested by the BIFs.
is_record_cases() ->
    WeakTuple = {selected_tuple},
    ExactTuple = {selected_tuple, {nested, 42}},
    Native = #selected_native{},
    [is_record_2_result(WeakTuple, selected_tuple),
     is_record_2_result(ExactTuple, selected_tuple),
     is_record_2_result({wrong_tuple}, selected_tuple),
     is_record_3_result(ExactTuple, selected_tuple, 2),
     is_record_3_result(ExactTuple, selected_tuple, 1),
     is_record_2_result(Native, selected_native),
     is_record_2_result(Native, other_native),
     is_record_3_result(Native, ?MODULE, selected_native),
     is_record_3_result(Native, other_module, selected_native),
     is_record_2_result(WeakTuple, {not_an_atom, 2}),
     is_record_3_result(ExactTuple, {not_an_atom, 3}, 2),
     is_record_3_result(ExactTuple, selected_tuple, {invalid_size, 3}),
     is_record_3_result(ExactTuple, {not_an_atom, 3}, {invalid_size, 3}),
     is_record_3_result(ExactTuple, selected_tuple, (1 bsl 59) - 1),
     is_record_3_result(ExactTuple, selected_tuple, -(1 bsl 59)),
     is_record_3_result(ExactTuple, selected_tuple, 1 bsl 59),
     is_record_3_result(ExactTuple, selected_tuple, -(1 bsl 59) - 1)].

%% Keep the value-producing is_integer/1 form as a real fixed Bif1. The
%% separate guarded clause must remain the IsInteger test opcode so the two
%% compiler routes share the same small-or-bignum semantics.
is_integer_result(Value) ->
    erlang:is_integer(Value).

is_integer_guard(Value) when is_integer(Value) -> integer;
is_integer_guard(_) -> not_integer.

%% Keep the value-producing is_number/1 form as the real fixed Bif1 used by
%% erl_eval:is_constant_expr/1. The guarded clause must remain the separate
%% IsNumber test opcode so integer and finite-float admission stays identical.
is_number_result(Value) ->
    erlang:is_number(Value).

is_number_guard(Value) when is_number(Value) -> number;
is_number_guard(_) -> not_number.

%% Keep qlc_pt:is_bindable/1's value-producing is_tuple/1 form as a fixed
%% Bif1. The separate guard remains the IsTuple test opcode so both routes
%% agree that OTP 29 native records are not classic tuple records.
is_tuple_result(Value) ->
    erlang:is_tuple(Value).

is_tuple_guard(Value) when is_tuple(Value) -> tuple;
is_tuple_guard(_) -> not_tuple.

%% Native records are not ETF-portable, so create one inside the real module
%% and pass it through the same value-producing helper.
is_tuple_native_record_result() ->
    is_tuple_result(#selected_native{}).

%% This differential does not transport a live PID or local fun across VMs.
%% Construct each in the fixture and return only its total-predicate result.
is_tuple_fun_result() ->
    is_tuple_result(fun() -> ok end).

is_tuple_pid_result() ->
    is_tuple_result(self()).

%% Keep list_to_atom/1 on the real CallExt1 route used by erl_scan's quoted
%% atom scanner. The exceptional path preserves the original charlist and
%% exact public BIF frame.
list_to_atom_result(Value) ->
    try erlang:list_to_atom(Value) of
        Atom -> {ok, Atom}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% Type refinement keeps the same public semantics on the fixed GcBif1 form
%% that erl_scan emits after proving its scanner accumulator is a proper list.
list_to_atom_gc_bif(Value) when is_list(Value) ->
    Chars = lists:reverse(lists:reverse(Value)),
    try list_to_atom(Chars) of
        Atom when is_atom(Atom) -> {ok, Atom}
    catch _ : _ ->
        list_to_atom_result(Chars)
    end;
list_to_atom_gc_bif(Value) ->
    list_to_atom_result(Value).

%% A dynamic name is deliberately absent from this module's atom literals.
%% Both create calls must publish and return one canonical VM-local identity.
%% The scheduler oracle observes the same table directly after this real BEAM
%% route returns, without broadening this fixture into a sibling BIF cut.
list_to_atom_repeat(Value) when is_list(Value) ->
    Chars = lists:reverse(lists:reverse(Value)),
    First = try list_to_atom(Chars) of
        FirstAtom when is_atom(FirstAtom) -> FirstAtom
    catch _ : _ ->
        invalid_atom
    end,
    Second = try list_to_atom(Chars) of
        SecondAtom when is_atom(SecondAtom) -> SecondAtom
    catch _ : _ ->
        invalid_atom
    end,
    {First, Second}.

%% Keep the value-producing is_function/2 form as a real fixed Bif2. Its arity
%% operand is validated before the candidate function, including when the
%% candidate is not callable.
is_function_arity_result(Value, Arity) ->
    try erlang:is_function(Value, Arity) of
        Result -> {ok, Result}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenValue, SeenArity], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenValue,
                        SeenArity,
                        erl_erts_errors
                    }}
            end
    end.

%% A dynamic arity remains a Bif2 behind a nonzero fail label. Invalid arities
%% take that label rather than materializing the value form's Badarg exception.
is_function_arity_guard(Value, Arity) when is_function(Value, Arity) -> callable;
is_function_arity_guard(_, _) -> not_callable.

%% A compiler-known valid arity uses the dedicated IsFunction2 test opcode.
is_function_arity_fixed_guard(Value) when is_function(Value, 1) -> callable;
is_function_arity_fixed_guard(_) -> not_callable.

%% Preserve an unexpected exception as evidence instead of letting the test
%% harness hide which dynamic guard input violated OTP's fail-label contract.
is_function_arity_guard_probe(Value, Arity) ->
    try is_function_arity_guard(Value, Arity) of
        Result -> {ok, Result}
    catch
        Class:Reason:Stack -> {unexpected_exception, Class, Reason, Stack}
    end.

%% Create real local and external fun values inside the BEAM fixture. ETF does
%% not need to synthesize opaque callable identities for the differential.
is_function_local_result(Arity) ->
    Captured = local_capture,
    is_function_arity_result(fun(Value) -> {Captured, Value} end, Arity).

is_function_external_result(Arity) ->
    is_function_arity_result(fun ?MODULE:is_integer_result/1, Arity).

is_function_local_guard(Arity) ->
    Captured = local_capture,
    is_function_arity_guard(fun(Value) -> {Captured, Value} end, Arity).

is_function_external_guard(Arity) ->
    is_function_arity_guard(fun ?MODULE:is_integer_result/1, Arity).

is_function_local_fixed_guard() ->
    Captured = local_capture,
    is_function_arity_fixed_guard(fun(Value) -> {Captured, Value} end).

%% OTP 29's range predicate is a real non-GC Bif3. Its bounds are validated
%% before Value, so a noninteger Value still raises when either bound is bad.
%% The guarded form keeps the same Bif3 behind a nonzero fail label.
is_integer_range_result(Value, Lower, Upper) ->
    try erlang:is_integer(Value, Lower, Upper) of
        InRange -> {ok, InRange}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenValue, SeenLower, SeenUpper],
                  [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenValue,
                        SeenLower,
                        SeenUpper,
                        erl_erts_errors
                    }}
            end
    end.

is_integer_range_guard(Value, Lower, Upper)
  when erlang:is_integer(Value, Lower, Upper) -> in_range;
is_integer_range_guard(_, _, _) -> out_of_range.

%% Keep the value-producing is_atom/1 form as a real fixed Bif1. The
%% separate guarded clause must remain the IsAtom test opcode. Both routes
%% accept every atom and reject every other term class without raising.
is_atom_result(Value) ->
    erlang:is_atom(Value).

is_atom_guard(Value) when is_atom(Value) -> atom;
is_atom_guard(_) -> not_atom.

%% Keep the value-producing is_boolean/1 form as the real fixed Bif1 used by
%% inet_db. The separate guarded clause must remain the IsBoolean test opcode.
%% Both routes accept only the exact atoms true and false and never raise.
is_boolean_result(Value) ->
    erlang:is_boolean(Value).

is_boolean_guard(Value) when is_boolean(Value) -> boolean;
is_boolean_guard(_) -> not_boolean.

%% Keep abs/1's integer, bignum, and float semantics observable through a
%% real fixed GcBif1. The exceptional path preserves the original argument
%% and exact public BIF frame.
abs_result(Value) ->
    try erlang:abs(Value) of
        Absolute -> {ok, Absolute}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% A rejected abs/1 guard follows its fail label without materializing the
%% expression form's badarg terminal.
abs_guard(Value, Expected) when abs(Value) =:= Expected -> Expected;
abs_guard(_, _) -> not_abs.

%% Keep eval_bits's erlang:float/1 route observable as a real fixed GcBif1.
%% Existing floats retain their exact bits, while integers expose OTP's exact
%% limb-to-binary64 rounding and overflow behavior.
float_result(Value) ->
    try erlang:float(Value) of
        Float -> {ok, Float}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% qlc_pt uses the same GcBif1 with a nonzero fail label. Invalid values and
%% overflowing integers follow that label without materializing Badarg.
float_guard(Value, Expected) when erlang:float(Value) =:= Expected -> Expected;
float_guard(_, _) -> not_number.

%% Keep the shipped inet_dns floor/1 route observable as a real fixed GcBif1.
%% Integer identity, exact float-to-integer construction, and the original
%% argument exception frame all pass through this function.
floor_result(Value) ->
    try erlang:floor(Value) of
        Floored -> {ok, Floored}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid values follow the GcBif1 fail label without materializing Badarg.
floor_guard(Value, Expected) when floor(Value) =:= Expected -> Expected;
floor_guard(_, _) -> not_number.

%% Keep the shipped beam_lib trunc/1 route observable as a real fixed GcBif1.
%% Integers retain identity while finite floats become the exact integer toward
%% zero, including values beyond the machine-integer range.
trunc_result(Value) ->
    try erlang:trunc(Value) of
        Truncated -> {ok, Truncated}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid values follow the GcBif1 fail label without materializing Badarg.
trunc_guard(Value, Expected) when trunc(Value) =:= Expected -> Expected;
trunc_guard(_, _) -> not_number.

%% Keep the shipped gen_udp_socket round/1 route observable as a real fixed
%% GcBif1. Integer identity, float-to-integer construction, and the exact
%% original-argument exception frame all pass through this function.
round_result(Value) ->
    try erlang:round(Value) of
        Rounded -> {ok, Rounded}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% qlc_pt uses the same GcBif1 with a nonzero guard fail label. Invalid values
%% follow that label without materializing the expression form's badarg.
round_guard(Value, Expected) when round(Value) =:= Expected -> Expected;
round_guard(_, _) -> not_number.

%% Keep unary -/1's integer, bignum, float, and signed-zero semantics
%% observable through a real fixed GcBif1. The exceptional path preserves the
%% original argument and exact public BIF frame.
neg_result(Value) ->
    try -Value of
        Negated -> {ok, Negated}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% A rejected unary -/1 guard follows its fail label without materializing the
%% expression form's badarith terminal.
neg_guard(Value, Expected) when -Value =:= Expected -> Expected;
neg_guard(_, _) -> not_neg.

%% Keep bnot/1's arbitrary-precision two's-complement semantics observable
%% through a real fixed GcBif1. The exceptional path preserves the original
%% argument and exact public BIF frame.
bnot_result(Value) ->
    try bnot Value of
        Complement -> {ok, Complement}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [Argument], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        Argument,
                        erl_erts_errors
                    }}
            end
    end.

%% The maximum-width overflow must retain its original half-megabyte argument
%% in the stack frame. Verify that before compacting the differential result.
bnot_max_result(Value) ->
    try bnot Value of
        Complement -> {ok, Complement}
    catch
        error:Reason:Stack ->
            case Stack of
                [{erlang, 'bnot', [Argument], [{error_info, Info}]} | _]
                  when Argument =:= Value,
                       Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        erlang,
                        'bnot',
                        arg_preserved,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid operands and overflowing results in guard position follow the fail
%% label without materializing badarith or system_limit.
bnot_guard(Value, Expected) when bnot Value =:= Expected -> Expected;
bnot_guard(_, _) -> not_bnot.

%% Keep band/2's arbitrary-precision signed semantics observable through a
%% real fixed GcBif2. The exceptional path preserves both original arguments
%% and the exact public BIF frame.
band_result(Left, Right) ->
    try Left band Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenLeft,
                        SeenRight,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid operands in guard position follow the fail label without
%% materializing the expression form's badarith terminal.
band_guard(Left, Right, Expected)
  when Left band Right =:= Expected -> Expected;
band_guard(_, _, _) -> not_band.

%% A fixed GcBif2 followed by the lexical loop test crosses an early selected
%% service boundary. Scheduler evidence uses one iteration to prove that the
%% boundary folds the open slot's base reductions before the next slot reset.
band_cost_run(Left, Right, Repeat) -> band_loop(Repeat, Left, Right).

band_loop(0, _, _) -> ok;
band_loop(Repeat, Left, Right) ->
    _ = Left band Right,
    band_loop(Repeat - 1, Left, Right).

%% Keep bor/2's arbitrary-precision signed semantics observable through a
%% real fixed GcBif2. The exceptional path preserves both original arguments
%% and the exact public BIF frame.
bor_result(Left, Right) ->
    try Left bor Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenLeft,
                        SeenRight,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid bor/2 operands in guard position follow the fail label without
%% materializing the expression form's badarith terminal.
bor_guard(Left, Right, Expected)
  when Left bor Right =:= Expected -> Expected;
bor_guard(_, _, _) -> not_bor.

%% Keep bsl/2's signed arbitrary-precision shift semantics observable through
%% a real fixed GcBif2. The exceptional path preserves both original arguments
%% and the exact public BIF frame.
bsl_result(Left, Right) ->
    try Left bsl Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenLeft,
                        SeenRight,
                        erl_erts_errors
                    }}
            end
    end.

%% Maximum-width failures must retain both original arguments in their frames.
%% Verify that before compacting the otherwise half-megabyte argument.
bsl_max_result(Left, Right) ->
    try Left bsl Right of
        _ -> unexpected_success
    catch
        error:Reason:Stack ->
            case Stack of
                [{erlang, 'bsl', [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when SeenLeft =:= Left,
                       SeenRight =:= Right,
                       Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        erlang,
                        'bsl',
                        args_preserved,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid operands and overflowing shifts in guard position follow the fail
%% label without materializing badarith or system_limit.
bsl_guard(Left, Right, Expected)
  when Left bsl Right =:= Expected -> Expected;
bsl_guard(_, _, _) -> not_bsl.

%% Keep bsr/2's signed arbitrary-precision shift semantics observable through
%% a real fixed GcBif2. The exceptional path preserves both original arguments
%% and the exact public BIF frame.
bsr_result(Left, Right) ->
    try Left bsr Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenLeft,
                        SeenRight,
                        erl_erts_errors
                    }}
            end
    end.

%% Maximum-width failures must retain both original arguments in their frames.
%% Verify that before compacting the otherwise half-megabyte argument.
bsr_max_result(Left, Right) ->
    try Left bsr Right of
        _ -> unexpected_success
    catch
        error:Reason:Stack ->
            case Stack of
                [{erlang, 'bsr', [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when SeenLeft =:= Left,
                       SeenRight =:= Right,
                       Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        erlang,
                        'bsr',
                        args_preserved,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid operands and overflowing shifts in guard position follow the fail
%% label without materializing badarith or system_limit.
bsr_guard(Left, Right, Expected)
  when Left bsr Right =:= Expected -> Expected;
bsr_guard(_, _, _) -> not_bsr.

%% Keep bxor/2's arbitrary-precision signed semantics observable through a
%% real fixed GcBif2. The exceptional path preserves both original arguments
%% and the exact public BIF frame.
bxor_result(Left, Right) ->
    try Left bxor Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenLeft,
                        SeenRight,
                        erl_erts_errors
                    }}
            end
    end.

%% The maximum-width rejection must retain both original arguments in its
%% frame. Verify that before compacting the otherwise half-megabyte frame for
%% the differential result.
bxor_max_result(Left, Right) ->
    try Left bxor Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{erlang, 'bxor', [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when SeenLeft =:= Left,
                       SeenRight =:= Right,
                       Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        erlang,
                        'bxor',
                        args_preserved,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid operands in guard position follow the fail label without
%% materializing the expression form's badarith terminal.
bxor_guard(Left, Right, Expected)
  when Left bxor Right =:= Expected -> Expected;
bxor_guard(_, _, _) -> not_bxor.

%% Keep div/2's signed arbitrary-precision and truncation semantics observable
%% through a real fixed GcBif2. The exceptional path preserves both original
%% arguments and the exact public BIF frame.
div_result(Left, Right) ->
    try Left div Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenLeft,
                        SeenRight,
                        erl_erts_errors
                    }}
            end
    end.

%% The maximum-width zero-divisor path must retain both original arguments in
%% its frame. Verify that before compacting the otherwise half-megabyte frame
%% for the differential result.
div_max_result(Left, Right) ->
    try Left div Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{erlang, 'div', [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when SeenLeft =:= Left,
                       SeenRight =:= Right,
                       Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        erlang,
                        'div',
                        args_preserved,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid operands and zero divisors in guard position follow the fail label
%% without materializing the expression form's badarith terminal.
div_guard(Left, Right, Expected)
  when Left div Right =:= Expected -> Expected;
div_guard(_, _, _) -> not_div.

%% Keep rem/2's signed arbitrary-precision semantics observable through a real
%% fixed GcBif2. The exceptional path preserves both original arguments and
%% the exact public BIF frame.
rem_result(Left, Right) ->
    try Left rem Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenLeft,
                        SeenRight,
                        erl_erts_errors
                    }}
            end
    end.

%% The maximum-width zero-divisor path must retain both original arguments in
%% its frame. Verify that before compacting the otherwise half-megabyte frame
%% for the differential result.
rem_max_result(Left, Right) ->
    try Left rem Right of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{erlang, 'rem', [SeenLeft, SeenRight], [{error_info, Info}]} | _]
                  when SeenLeft =:= Left,
                       SeenRight =:= Right,
                       Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        erlang,
                        'rem',
                        args_preserved,
                        erl_erts_errors
                    }}
            end
    end.

%% Invalid operands and zero divisors in guard position follow the fail label
%% without materializing the expression form's badarith terminal.
rem_guard(Left, Right, Expected)
  when Left rem Right =:= Expected -> Expected;
rem_guard(_, _, _) -> not_rem.

%% Keep is_map_key/2's exact key identity and badmap behavior observable
%% through the real fixed non-GC Bif2. The exceptional path preserves both
%% original arguments and the exact public BIF frame.
is_map_key_result(Key, Map) ->
    try erlang:is_map_key(Key, Map) of
        Present -> {ok, Present}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenKey, SeenMap], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenKey,
                        SeenMap,
                        erl_erts_errors
                    }}
            end
    end.

%% A missing key or nonmap source in guard position follows the fail label
%% without materializing the expression form's badmap terminal.
is_map_key_guard(Key, Map) when erlang:is_map_key(Key, Map) -> present;
is_map_key_guard(_, _) -> absent.

%% Keep map_get/2's exact returned value, badkey, and badmap behavior
%% observable through the real fixed non-GC Bif2. The exceptional paths
%% preserve both original arguments and the exact public BIF frame.
map_get_result(Key, Map) ->
    try erlang:map_get(Key, Map) of
        Value -> {ok, Value}
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenKey, SeenMap], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_erts_errors} ->
                    {error, Reason, {
                        Module,
                        Function,
                        SeenKey,
                        SeenMap,
                        erl_erts_errors
                    }}
            end
    end.

%% A missing key or nonmap source in guard position follows the fail label
%% without materializing the expression form's badkey or badmap terminal.
map_get_guard(Key, Map, Expected)
  when erlang:map_get(Key, Map) =:= Expected -> Expected;
map_get_guard(_, _, _) -> absent.

%% put_map_assoc: insert/update unconditionally
assoc_key(Map, Key, Value) ->
    Map#{Key => Value}.

%% Guarded valid-map path for generated-release AOT certification. Keeping this
%% separate preserves assoc_key/3's pinned badmap behavior.
assoc_guarded(Map, Key, Value) when is_map(Map) ->
    Map#{Key => Value}.

%% Bytecode wrapper for generated-release AOT certification. The wrapper
%% checks that the retained assoc_guarded/3 entry returns a complete updated
%% map.
call_assoc_key(Map, Key, Value) ->
    #{seed := Seed, Key := Result} = assoc_guarded(Map, Key, Value),
    {Seed, Result}.

%% put_map_exact: update only if key exists
exact_key(Map, Key, Value) ->
    Map#{Key := Value}.

%% is_map type test
check_map(M) when is_map(M) -> yes;
check_map(_) -> no.

%% has_map_fields: dynamic keys are read without projecting their values.
has_keys(Map, First, Second) ->
    case Map of
        #{First := _, Second := _} -> present;
        _ -> absent
    end.

%% Literal keys stay in the activated module owner.
has_literal(Map) ->
    case Map of
        #{activated_key := _} -> present;
        _ -> absent
    end.

%% A failed membership guard must not write an unrelated live register.
preserve_on_miss(Map, First, Second, Sentinel) ->
    Result = has_keys(Map, First, Second),
    {Result, Sentinel}.

%% Ordinary maps:find/2 resolution must reach the emulator BIF, including its
%% exact-key result and non-map badmap exception rather than maps.erl's stub.
maps_find_result(Key, Map) ->
    maps:find(Key, Map).

%% OTP maps:take/2 returns error for a missing key in a nonempty map.
maps_take_result(Key, Map) ->
    maps:take(Key, Map).

maps_find_error(Key, Map) ->
    try maps:find(Key, Map) of
        Result -> Result
    catch
        error:Reason:Stack ->
            case Stack of
                [{Module, Function, [SeenKey, SeenMap], [{error_info, Info}]} | _]
                  when Info =:= #{module => erl_stdlib_errors} ->
                    {error, Reason, {Module, Function, SeenKey, SeenMap,
                                     erl_stdlib_errors}}
            end
    end.

%% Keep each literal fetch as a separate real call in the same process.
literal_tuple() ->
    {c1_literal_identity, [17,23]}.

literal_identity_across_gc() ->
    A = literal_tuple(),
    B = literal_tuple(),
    Before = erts_debug:same(A, B),
    true = erlang:garbage_collect(),
    C = literal_tuple(),
    {Before, erts_debug:same(A, C)}.

literal_identity_after_self_send() ->
    A = literal_tuple(),
    self() ! {literal_roundtrip, A},
    receive
        {literal_roundtrip, B} ->
            true = erlang:garbage_collect(),
            C = literal_tuple(),
            {erts_debug:same(B, C),
             erts_debug:same(element(2, B), element(2, C))}
    end.

%% A literal HAMT keeps this tuple and its list child in immutable Store roots.
literal_child_map() ->
    #{1 => {literal_hamt_child, [17,23]},
      2 => 2,
      3 => 3,
      4 => 4,
      5 => 5,
      6 => 6,
      7 => 7,
      8 => 8,
      9 => 9,
      10 => 10,
      11 => 11,
      12 => 12,
      13 => 13,
      14 => 14,
      15 => 15,
      16 => 16,
      17 => 17,
      18 => 18,
      19 => 19,
      20 => 20,
      21 => 21,
      22 => 22,
      23 => 23,
      24 => 24,
      25 => 25,
      26 => 26,
      27 => 27,
      28 => 28,
      29 => 29,
      30 => 30,
      31 => 31,
      32 => 32,
      33 => 33}.

literal_hamt_child_identity_across_gc() ->
    A = maps:get(1, literal_child_map()),
    B = maps:get(1, literal_child_map()),
    TupleBefore = erts_debug:same(A, B),
    ListBefore = erts_debug:same(element(2, A), element(2, B)),
    true = erlang:garbage_collect(),
    C = maps:get(1, literal_child_map()),
    {TupleBefore, ListBefore,
     erts_debug:same(A, C),
     erts_debug:same(element(2, A), element(2, C))}.

%% Keep both compound operands in the activated literal image at the opcode.
literal_compound_update() ->
    Base = id(#{existing => 7}),
    Updated = id(Base#{{literal_key, [17, 23]} => {literal_value, [31, 47]}}),
    {Tag, [First, Second]} = maps:get({literal_key, [17, 23]}, Updated),
    {Tag, First, Second}.

%% Keep the source map unknown to the compiler and every pair value distinct.
literal_compound_update(Base0) ->
    Base = id(Base0),
    Updated = id(Base#{
        cursor_key_00 => {cursor_value_00, 0},
        cursor_key_01 => {cursor_value_01, 1},
        cursor_key_02 => {cursor_value_02, 2},
        cursor_key_03 => {cursor_value_03, 3},
        cursor_key_04 => {cursor_value_04, 4},
        cursor_key_05 => {cursor_value_05, 5},
        cursor_key_06 => {cursor_value_06, 6},
        cursor_key_07 => {cursor_value_07, 7},
        cursor_key_08 => {cursor_value_08, 8},
        cursor_key_09 => {cursor_value_09, 9},
        cursor_key_10 => {cursor_value_10, 10},
        cursor_key_11 => {cursor_value_11, 11},
        cursor_key_12 => {cursor_value_12, 12},
        cursor_key_13 => {cursor_value_13, 13},
        cursor_key_14 => {cursor_value_14, 14},
        cursor_key_15 => {cursor_value_15, 15}
    }),
    Updated.

%% Both runtimes use this fixture entry for the same checked fixed-work rows.
-define(MAP_UPDATE_EFFECTIVE_OPERANDS_ITERATIONS, 8192).

map_update_effective_operands_fixed_work(Row) ->
    {Run, Expected, BaseEntries, ResultMapSize} =
        map_update_effective_operands_workload(Row),
    Completed = map_update_effective_operands_repeat(
        ?MAP_UPDATE_EFFECTIVE_OPERANDS_ITERATIONS, Run, Expected, 0
    ),
    ?MAP_UPDATE_EFFECTIVE_OPERANDS_ITERATIONS = Completed,
    Digest = erlang:phash2({atom_to_list(Row), Completed, Expected}),
    {Completed, Digest, BaseEntries, ResultMapSize}.

map_update_effective_operands_workload('literal-control') ->
    Expected = {literal_value, 31, 47},
    {fun map_ops_test:literal_compound_update/0, Expected, not_returned,
     not_returned};
map_update_effective_operands_workload('literal-values-16') ->
    Base = map_update_effective_operands_fixed_base(),
    2 = maps:size(Base),
    Expected = Base#{
        cursor_key_00 => {cursor_value_00, 0},
        cursor_key_01 => {cursor_value_01, 1},
        cursor_key_02 => {cursor_value_02, 2},
        cursor_key_03 => {cursor_value_03, 3},
        cursor_key_04 => {cursor_value_04, 4},
        cursor_key_05 => {cursor_value_05, 5},
        cursor_key_06 => {cursor_value_06, 6},
        cursor_key_07 => {cursor_value_07, 7},
        cursor_key_08 => {cursor_value_08, 8},
        cursor_key_09 => {cursor_value_09, 9},
        cursor_key_10 => {cursor_value_10, 10},
        cursor_key_11 => {cursor_value_11, 11},
        cursor_key_12 => {cursor_value_12, 12},
        cursor_key_13 => {cursor_value_13, 13},
        cursor_key_14 => {cursor_value_14, 14},
        cursor_key_15 => {cursor_value_15, 15}
    },
    {fun() -> map_ops_test:literal_compound_update(Base) end, Expected, 2,
     maps:size(Expected)};
map_update_effective_operands_workload('runtime-smallint') ->
    Base = map_update_effective_operands_fixed_base(),
    2 = maps:size(Base),
    Key = 42,
    Value = 99,
    Expected = Base#{Key => Value},
    {fun() -> map_ops_test:assoc_key(Base, Key, Value) end, Expected, 2,
     maps:size(Expected)}.

map_update_effective_operands_repeat(0, _Run, _Expected, Completed) ->
    Completed;
map_update_effective_operands_repeat(Remaining, Run, Expected, Completed) ->
    Expected = Run(),
    map_update_effective_operands_repeat(Remaining - 1, Run, Expected,
                                         Completed + 1).

map_update_effective_operands_fixed_base() ->
    #{fixed_base_a => 11, fixed_base_b => 22}.

%% Untyped tails retain the map BIF call rather than a put_map opcode.

tail_map_put(Key, Value, Map) ->
    maps:put(Key, Value, Map).

tail_map_update(Key, Value, Map) ->
    maps:update(Key, Value, Map).

tail_map_bif_replay(Map, Key) ->
    Put = tail_map_put(Key, first, Map),
    Updated = tail_map_update(Key, second, Put),
    {get_key(Put, Key), get_key(Updated, Key), get_key(Map, Key),
     Put =/= Updated}.

%% Keep dynamic lookup, tuple dispatch and distinct map updates in one body.
term_control(Map, Key) when is_map(Map) ->
    case Map of
        #{Key := {type, Value}} -> Map#{Key := {updated, Value}};
        #{} -> Map#{Key => {inserted, none}}
    end.

term_control_replay(Map, Key) ->
    Updated = term_control(Map, Key),
    {get_key(Updated, Key), map_size(Updated), Map =/= Updated}.

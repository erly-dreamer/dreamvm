#!/usr/bin/env escript
%%! -noshell
-mode(compile).

%% A heap need beyond 16 bits: `test_heap 66001` before a 66000-element tuple,
%% assembled directly because the compiler takes minutes on such a literal tuple.
%% Each result line is `tag|value`.

main(_) ->
    N = 66000,
    Code = [{label, 1}, {line, []}, {func_info, {atom, bigheap}, {atom, f}, 1}, {label, 2},
            {test_heap, N + 1, 1},
            {put_tuple2, {x, 0}, {list, lists:duplicate(N, {x, 0})}},
            return],
    Mi = [{label, 3}, {line, []}, {func_info, {atom, bigheap}, {atom, module_info}, 0}, {label, 4},
          {move, {atom, bigheap}, {x, 0}}, {call_ext_only, 1, {extfunc, erlang, get_module_info, 1}}],
    Mi1 = [{label, 5}, {line, []}, {func_info, {atom, bigheap}, {atom, module_info}, 1}, {label, 6},
           {move, {x, 0}, {x, 1}}, {move, {atom, bigheap}, {x, 0}},
           {call_ext_only, 2, {extfunc, erlang, get_module_info, 2}}],
    Asm = {bigheap, [{f, 1}, {module_info, 0}, {module_info, 1}], [], #{},
           [{function, f, 1, 2, Code}, {function, module_info, 0, 4, Mi},
            {function, module_info, 1, 6, Mi1}], 7},
    {ok, bigheap, Bin} = compile:forms(Asm, [from_asm, binary, report]),
    {module, bigheap} = code:load_binary(bigheap, "nofile", Bin),
    [io:format("~s|~0p~n", [Tag, {tuple_size(T), element(1, T), element(N, T), erlang:phash2(T)}])
     || {Tag, K} <- [{"small", 1}, {"bignum", 1 bsl 40}, {"compound", {a, [b]}}],
        T <- [bigheap:f(K)]],
    halt(0).

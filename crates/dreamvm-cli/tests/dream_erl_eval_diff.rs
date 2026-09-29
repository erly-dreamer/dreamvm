//! Differential sweep of the runtime EVAL surface -- `erl_scan` -> `erl_parse`
//! -> `erl_eval` -- vs OTP 29.0.5.
//!
//! This is the pipeline `escript` (source mode), the `erl`/`iex` shell,
//! `file:script/1`, config evaluation, and `dbg`/match-spec parsing all sit on:
//! text -> tokens -> abstract forms -> evaluated value. It is pure-Erlang
//! stdlib (`erl_eval.beam`) running on DREAM's interpreter over its term / list
//! / binary / map BIF surface, so a divergence here is a divergence in a
//! primitive underneath -- not in the Erlang source of `erl_eval`.
//!
//! ## Two batteries
//!
//! 1. **`dream_erl_eval_values_match_otp`** -- the real use: scan -> parse ->
//!    `erl_eval:exprs/2` for a corpus of expression strings, asserting the
//!    evaluated VALUE (`~0tp` render) matches OTP exactly. Covers arithmetic,
//!    comparisons, `case`/`if`, list + binary + map comprehensions, closures
//!    (capturing + named-recursive + higher-order), `try`/`catch`/`after`,
//!    `receive after`, map create/update/match, binary construction/matching
//!    (sized, signed, endian, float, bitstring), local + remote calls, `apply`,
//!    `andalso`/`orelse` short-circuit, guards, and the exact error-class /
//!    reason tuple a `try`/`catch` observes (`unbound_var`, `badmatch`,
//!    `function_clause`, `badfun`, `case_clause`, `try_clause`, `badarith`,
//!    `badmap`, `badkey`, `badarg`).
//!
//!    NB: atom-keyed maps are deliberately excluded from the value corpus.
//!    Their `~p` / iteration order follows OTP's non-portable atom-table-index
//!    order, a documented do-not-chase divergence (see `docs/process/backlog.md`
//!    "Map iteration order ... is NOT a BEAM-compat bug"). Integer/string/binary
//!    -keyed maps -- which DO match byte-for-byte -- carry the map coverage.
//!
//! 2. **`dream_erl_eval_reason_bif_stacktrace_matches_otp`** -- the regression
//!    guard for the one divergence the 2026-06-21 eval sweep found and fixed:
//!    when `erl_eval:do_apply` applies one of the reason-raising BIFs
//!    (`error/1,2`, `exit/1`, `throw/1`), OTP does NOT put the BIF in its own
//!    stacktrace -- the top frame is the *caller* (`{erl_eval, do_apply, 7}`),
//!    and for `error/2` the caller frame's arity is replaced by the supplied
//!    arglist (`{erl_eval, do_apply, [a,b]}`). DREAM used to synthesise a
//!    spurious `{erlang, error, [Reason]}` top frame on the apply path. A
//!    genuinely-failing BIF (`1 div 0`, `hd([])`) keeps the BIF frame as the
//!    top -- both before and after -- which the same battery pins.
//!
//!    OTP source: `erts/emulator/beam/bif.c` `error_1/2/3`, `exit_1`, `throw_1`
//!    raise `EXC_ERROR` / `EXC_EXIT` / `EXC_THROWN`; `beam_common.c`
//!    `save_stacktrace` does `goto non_bif_stacktrace` for them so they never
//!    appear in their own trace. `error.h` `EXF_ARGLIST` drives the arglist
//!    substitution into the caller frame.
//!
//! Each case is an Erlang expression string spliced into a generated escript;
//! the harness scans -> parses -> evaluates it through `dreamvm escript` (the real
//! bytecode + BIF path) and through OTP-29's own `escript`, and asserts the two
//! agree. OTP runs live as a sanity gate so a baseline shift fails loudly.

mod support;

use support::{TempFile, executable_tempfile, otp_root};

use std::path::{Path, PathBuf};
use std::process::Command;

/// Returns the named executable from the discovered OTP installation.
fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Build an escript whose `main/1` evaluates every `expr` via the full scan ->
/// parse -> eval pipeline and prints one `Idx|Body` line per expr, where `Body`
/// is `{ok, V}` (the `~0tp` value render) or `{caught, Class, Reason}` if eval
/// raised. `Render` is the per-line rendering fun body spliced verbatim.
fn build_eval_escript(exprs: &[&str], render: &str) -> String {
    let mut body = String::from("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n");
    for (i, expr) in exprs.iter().enumerate() {
        // Each expr is a string literal; escape backslashes/quotes already done
        // by the caller (they write Rust raw strings reaching the escript).
        body.push_str(&format!("    run({i}, {expr:?}),\n"));
    }
    body.push_str("    halt(0).\n");
    body.push_str(&format!(
        "run(I, S) ->\n\
         \x20   R = try\n\
         \x20           {{ok,T,_}} = erl_scan:string(S),\n\
         \x20           {{ok,E}} = erl_parse:parse_exprs(T),\n\
         {render}\n\
         \x20       catch Cl:Rs:St -> render_caught(Cl, Rs, St) end,\n\
         \x20   io:format(\"~b|~0tp~n\", [I, R]).\n\
         render_caught(Cl, Rs, _St) -> {{caught, Cl, Rs}}.\n"
    ));
    body
}

fn write_escript(body: &str, tag: &str) -> TempFile {
    executable_tempfile(&format!("erl-eval-{tag}"), ".escript", body)
}

/// Run `escript script` under `bin`, returning the `Idx|Body` result lines.
/// Only leading-digit `idx|...` lines are kept (escript's own compile warnings
/// start with `%`, never a digit).
fn run_battery(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let out = cmd.output().expect("spawn escript battery");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|')
                .is_some_and(|(idx, _)| !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|l| l.to_string())
        .collect()
}

/// The scan -> parse -> `erl_eval:exprs/2` VALUE flow. Each expr's rendered
/// result (`{ok, V}` or `{caught, Class, Reason}`) must match OTP byte-for-byte.
///
/// Atom-keyed maps are excluded on purpose -- their iteration order is OTP's
/// non-portable atom-table-index order (documented do-not-chase). Every other
/// term type's value renders identically.
const VALUE_EVAL_RENDER: &str = "\x20           {value,V,_} = erl_eval:exprs(E, erl_eval:new_bindings()),\n\x20           {ok, V}";

#[rustfmt::skip]
const VALUE_CASES: &[&str] = &[
    // arithmetic + comparisons
    "1 + 2 * 3 - 4 div 2.",
    "7 rem 3.",
    "2#1010 bor 2#0101.",
    "5 / 2.",
    "1 == 1.0.",
    "1 =:= 1.0.",
    "abs(-5) + trunc(3.9).",
    "10 div 3.",
    "-7 div 2.",
    "-7 rem 2.",
    "1 bsl 100.",
    "(1 bsl 64) - 1.",
    "bnot 0.",
    // case / if / guards
    "case 3 of 1 -> a; 3 -> c; _ -> d end.",
    "if 1 > 2 -> a; true -> b end.",
    "begin X = 5, case X of N when N > 3 -> big; _ -> small end end.",
    "case 5 of N when is_integer(N), N > 0 -> pos; _ -> other end.",
    "case 5 of N when N > 0 andalso N < 10 -> mid; _ -> out end.",
    // list comprehensions
    "[X*X || X <- [1,2,3,4]].",
    "[X || X <- [1,2,3,4,5], X rem 2 == 0].",
    "[{X,Y} || X <- [1,2], Y <- [a,b]].",
    "[X+Y || X <- [1,2,3], Y <- [10,20], X+Y > 12].",
    "length([X || X <- lists:seq(1,1000), X rem 7 == 0]).",
    // binary comprehensions
    "<< <<(X*2)>> || <<X>> <= <<1,2,3>> >>.",
    "<< <<(X+Y)>> || X <- [1,2], Y <- [10,20] >>.",
    "[ X || <<X>> <= <<1,2,3,4,5>>, X rem 2 == 1 ].",
    // funs + closures
    "F = fun(X) -> X + 1 end, F(41).",
    "N = 10, F = fun(X) -> X + N end, F(5).",
    "F = fun Fac(0) -> 1; Fac(K) -> K * Fac(K-1) end, F(5).",
    "(fun() -> A = 1, B = 2, A + B end)().",
    "Fs = [fun() -> X end || X <- [1,2,3]], [F() || F <- Fs].",
    "[ (fun F(0)->1;F(K)->K*F(K-1) end)(M) || M <- [1,2,3,4] ].",
    "F = fun(X) when X > 0 -> pos; (0) -> zero; (_) -> neg end, [F(5), F(0), F(-3)].",
    "Add = fun(A) -> fun(B) -> A + B end end, (Add(3))(4).",
    "Mul = fun(A) -> fun(B) -> A*B end end, lists:map(Mul(3), [1,2,3]).",
    "X = 1, F = fun(X) -> X end, {F(99), X}.",
    // try / catch / after
    "try 1 + 1 catch _:_ -> err end.",
    "try throw(boom) catch throw:X -> {caught, X} end.",
    // OTP 29.0.5: {caught,exit,myexit}, preserving class and original reason.
    "erlang:exit(myexit).",
    "try 1 div 0 catch error:badarith -> div0 end.",
    "try error(myerr) catch error:R -> R end.",
    "try X = 1, X catch _:_ -> err after ok end.",
    "try throw(a) of V -> {val, V} catch throw:T -> {thrown, T} end.",
    "try error(boom) catch error:_:St -> is_list(St) end.",
    "try (try throw(a) catch throw:_ -> throw(b) end) catch throw:X -> X end.",
    // receive after
    "receive _ -> got after 0 -> timeout end.",
    "receive after 1 -> done end.",
    // maps (integer / binary keys -- atom-keyed order is a documented divergence)
    "M = #{1 => one, 2 => two}, maps:to_list(M).",
    "maps:get(2, #{1 => one, 2 => two}).",
    "M = #{1 => 1}, #{1 := V} = M, V.",
    "[K || K := _ <- #{1 => a, 2 => b, 3 => c}].",
    "[{K,V} || K := V <- #{1 => a, 2 => b}].",
    "maps:fold(fun(_,V,A) -> V+A end, 0, #{1=>1,2=>2,3=>3}).",
    "maps:get(x, #{}, default).",
    "#{1 := V} = #{1 => 5, 2 => 6}, V.",
    // binaries
    "<<1, 2, 3>>.",
    "<<256:16>>.",
    "<<\"hello\">>.",
    "X = 5, <<X:4, 0:4>>.",
    "<<A, B, Rest/binary>> = <<1,2,3,4,5>>, {A, B, Rest}.",
    "<<X/utf8>> = <<\"e\"/utf8>>, X.",
    "Sz = 8, <<V:Sz>> = <<255>>, V.",
    "<<F:64/float>> = <<3.14/float>>, F.",
    "<<Xs:8/signed>> = <<255>>, Xs.",
    "<<Xl:16/little>> = <<1,0>>, Xl.",
    "<<Xb:16/big>> = <<1,0>>, Xb.",
    "bit_size(<<1:1,0:1,1:1>>).",
    "binary_to_list(<<1,2,3>>).",
    // remote + local calls, apply
    "lists:reverse([1,2,3]).",
    "lists:foldl(fun(Y, Acc) -> Y + Acc end, 0, [1,2,3,4]).",
    "lists:foldl(fun(Y,A) -> Y*A end, 1, lists:seq(1,20)).",
    "string:to_upper(\"abc\").",
    "apply(lists, reverse, [[1,2,3]]).",
    "apply(fun(X) -> X*X end, [9]).",
    "erlang:max(3, 7).",
    "lists:max([3,1,4,1,5]).",
    "hd(tl([1,2,3])).",
    "element(2, {a, b, c}).",
    "setelement(2, {a, b, c}, x).",
    "tuple_to_list({1,2,3}).",
    "list_to_tuple([a,b,c]).",
    // andalso / orelse short-circuit
    "false andalso (1/0).",
    "true orelse (1/0).",
    "1 < 2 andalso 2 < 3 andalso 3 < 4.",
    // term ordering + lists
    "lists:sort([3, a, 1.0, \"x\", {b}, [c], <<\"d\">>]).",
    "lists:seq(1,5).",
    "lists:sum([1,2,3,4,5]).",
    "[1,2,3] ++ [4,5].",
    "[1,2,3,2,1] -- [2,3].",
    // floats / chars
    "3.14 * 2.",
    "math:sqrt(16.0).",
    "round(2.5).",
    "floor(2.7).",
    "ceil(2.1).",
    "[$a, $b, $c].",
    "$z - $a.",
    "float_to_list(1.5, [{decimals,2}]).",
    "{float_to_binary(0.1), float_to_list(0.1), try float_to_binary(1) catch error:badarg -> badarg end, try float_to_list(1) catch error:badarg -> badarg end}.",
    // Pinned OTP bif.c::do_float_to_charbuf: last format option wins, compact
    // trims fixed output, and short uses round-to-even for a shortest tie.
    "{float_to_binary(7.12,[{decimals,4},compact]),float_to_list(100.0,[{decimals,2},compact]),float_to_binary(-2.5,[{decimals,0}]),float_to_list(1.0,[{scientific,-1}]),float_to_binary(33634736149693.3125,[short]),float_to_binary(7.12,[{decimals,4},short]),float_to_binary(7.12,[short,{decimals,4}])}.",
    // The complete proper option list is checked before either result builds.
    "begin F=fun(G)->try G() catch error:badarg->badarg end end,{byte_size(float_to_binary(1.0,[{decimals,253}])),length(float_to_list(1.0,[{scientific,249}])),F(fun()->float_to_binary(1.0,[{decimals,254}]) end),F(fun()->float_to_list(1.0,[{scientific,250}]) end),F(fun()->float_to_list(1.0,[short|bad]) end),F(fun()->float_to_binary(1.0,[{scientific,1 bsl 64}]) end),F(fun()->float_to_binary(1,[short]) end)} end.",
    // binary_to_float/1 uses OTP's C-string prefix and accepts either radix.
    "begin F = fun(B) -> try <<(binary_to_float(B)):64/float>> catch error:badarg -> badarg end end, [F(<<\"1.5\">>), F(<<\"1,5\">>), F(<<\"-0,0\">>), F(<<\"1.5\",0,\"junk\">>), F(<<\"1\">>), F(<<\"1.5\",1:1>>), F(<<>>), F(3)] end.",
    // list_to_float/1 validates the full byte list before parsing its prefix.
    "begin F = fun(L) -> try <<(list_to_float(L)):64/float>> catch error:badarg -> badarg end end, [F(\"1.0e10\"), F(\"1,5\"), F(\"-0,0\"), F([$1,$.,$5,0,$j]), F([$1,$.,$5,0|bad]), F([49,46,53,256]), F(\"1\"), F([]), F(3)] end.",
    // string's prefix parser keeps invalid or incomplete exponent cells in
    // the original Rest, and reports failures as tuples rather than raises.
    r#"begin F=fun(L)->try string:list_to_float(L) of {V,R} when is_float(V)->{<<V:64/float>>,R};Other->Other catch C:E->{raised,C,E} end end,[F("3.14 rest"),F("abc"),F([]),F(42),F("3 is int"),F(".5"),F("3.e1"),F("-1.5e2 tail"),F("+0.0"),F("1.2e10"),F("1,2"),F("+1,2e2"),F("-1,2e+2"),F("-1,53e-1+2"),F("-1,53foo"),F("-0,0"),F("7.9e"),F("7.9ee"),F("7.9e+"),F("7.9e-"),F("1.0e foo"),F("7.9e++"),F("7.9e+."),F("7.9E+10 t"),F("7.9e-2suffix"),F("1.0e9999"),F([$1,$.,$5|tail]),F([$1,$.,$5,{marker,1}|tail]),F([$1,$.,$5,1 bsl 100]),F([$1,$.,$5,256]),F([$1,$.,$5,0,$x]),F(<<"1.5">>),F(lists:duplicate(160,$0)++"1.25e+2rest")] end."#,
    // Return the exact existing suffix, including exponent rollback at e.
    r#"begin Tail=[{suffix,7}|improper],{V,R}=string:list_to_float([$1,$.,$5|Tail]),E=[$e,$+|Tail],{VE,RE}=string:list_to_float([$1,$.,$5|E]),{<<V:64/float>>,erts_debug:same(R,Tail),R,<<VE:64/float>>,erts_debug:same(RE,E),RE} end."#,
    // ERTS %T shares a term/atom/element counter and emits byte charlists.
    r#"begin N = <<119,13,"nonode@nohost">>,P=binary_to_term(<<131,88,N/binary,123:32,45:32,0:32>>),O=binary_to_term(<<131,120,N/binary,123:64,0:32>>),R=binary_to_term(<<131,90,3:16,N/binary,0:32,1:32,2:32,3:32>>),Ts=[P,O,R,42,hello,'',{}, {1},{1,2},[1,2],[1|2],"ABC",[],[233],[9,10,13,34,92],[0,127,128],<<>>,<<0,1,2>>,<<"ABC">>,<<34,92,65>>,<<5:3>>,<<0,7:3>>],{[{T,N,erts_internal:term_to_string(T,N)}||T<-Ts,N<-[2,3,5,10,undefined]],[try erts_internal:term_to_string(42,N) catch error:badarg->badarg end||N<-[0,1,-1,2147483647,2147483648,1 bsl 100,2.0,[],bad]]} end."#,
    // Atom escapes preserve UTF-8 bytes; full scalar text survives precision.
    r##"begin As=[list_to_atom(Cs)||Cs<-[[233],[955],[200,97],[97,223],[65],[97,39,92],[0,1,8,11,12,127,128,159,160,233,955,128512]]],B = <<0:3,65:8,34:8,92:8,7:3>>,<<_:3,U:24/bitstring,_:3>>=B,F=fun(T)->{erts_internal:term_to_string(T),erts_internal:term_to_string(T,2)} end,W=binary_to_term(<<131,113,119,5,"lists",119,3,"map",98,0,0,1,0>>),{[F(A)||A<-As],[F(T)||T<-[0.0,-0.0,1.25,1.0e-100,1 bsl 200,-(1 bsl 200),{[1,2],{3,4}},lists:duplicate(180,$a),U,fun lists:map/2,W,fun(X)->X end]],begin Parse=fun(M)->Text=erts_internal:term_to_string(M),{ok,Toks,_}=erl_scan:string(Text++"."),{ok,Again}=erl_parse:parse_term(Toks),Again=:=M end,K=list_to_atom("term_printer_eval_zebra"),J=list_to_atom("term_printer_eval_alpha"),M2=#{1=>1,2=>2},P2=erts_internal:term_to_string(M2,2),P3=erts_internal:term_to_string(M2,3),PA=erts_internal:term_to_string(#{K=>1,J=>2},2),{[Parse(M)||M<-[#{},M2,#{1=>integer,1.0=>float,K=>first,J=>second},maps:from_list([{I,I+1}||I<-lists:seq(1,40)]),#{nested=>#{a=>[1,2]},bits=><<0,1,2>>}]],erts_internal:term_to_string(#{},2),{lists:prefix("#{",P2),lists:suffix("=>... ",P2)},{lists:prefix("#{",P3),lists:suffix(",... ",P3)},{lists:prefix("#{",PA),lists:suffix("... ",PA),string:find(PA,"=>")==nomatch}} end} end."##,
    "integer_to_list(255, 16).",
    "list_to_integer(\"-42\").",
    "list_to_integer(\"ff\", 16).",
    "list_to_integer(\"123456789012345678901234567890\").",
    "binary_to_integer(<<\"-99\">>).",
    "binary_to_integer(<<\"ff\">>, 16).",
    "binary_to_integer(<<\"123456789012345678901234567890\">>).",
    "binary_to_integer(<<\"12a\">>).",
    "erts_internal:list_to_integer(\"42rest\", 10).",
    "erts_internal:list_to_integer(\"123456789012345678901234567890\", 10).",
    "erts_internal:list_to_integer(\"42\", 99).",
    // is_X guards as a value
    "[is_atom(a), is_list([]), is_tuple({}), is_map(#{}), is_binary(<<>>)].",
    "is_function(fun(X) -> X end, 1).",
    "erlang:fun_info(fun(X) -> X end, arity).",
    // exact error-class / reason a try/catch observes
    "Zz + 1.",
    "1 = 2.",
    "{a,Bz} = {x,y,z}.",
    "Ff = fun(0) -> zero end, Ff(1).",
    "Xv = 5, Xv(1).",
    "list_to_atom(123).",
    "case 99 of 1 -> a; 2 -> b end.",
    "try 5 of 1 -> a catch _:_ -> c end.",
    "1 + a.",
    "Xm = 5, Xm#{a => 1}.",
    "Mk = #{a => 1}, Mk#{b := 2}.",
    "error(myerr, [1,2]).",
];

/// Every scan -> parse -> eval VALUE renders identically on DREAM (`dream
/// escript`, the real bytecode + BIF path) and OTP 29.0.5 (`escript`). Locks in
/// the runtime eval surface against regression: comprehensions, closures,
/// try/catch, maps, binaries, calls, and the error-class/reason tuples.
#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_erl_eval_values_match_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_escript(
        &build_eval_escript(VALUE_CASES, VALUE_EVAL_RENDER),
        "values",
    );

    let otp_lines = run_battery(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines.len(),
        VALUE_CASES.len(),
        "sanity: OTP produced {} lines for {} eval cases",
        otp_lines.len(),
        VALUE_CASES.len()
    );

    let dream_lines = run_battery(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM erl_eval value flow diverged from OTP 29.0.5"
    );
}

#[rustfmt::skip]
const REASON_BIF_CASES: &[&str] = &[
    // Reason-raisers reached via erl_eval:do_apply: the BIF must NOT appear in
    // its own trace. Top frame is the caller (erl_eval:do_apply/7); error/2's
    // arglist replaces the caller frame's arity.
    "erlang:error(myreason).",
    "erlang:error(myreason, [a,b]).",
    "erlang:exit(myexit).",
    "erlang:throw(mythrow).",
    "error(bare).",
    // A genuinely-failing BIF DOES keep its own frame as the trace top.
    "1 div 0.",
    "erlang:hd([]).",
];

/// The pinned, normalised top-frame `~0tp` for each `REASON_BIF_CASES` entry,
/// in order. `{erl_eval, do_apply, 7}` is the caller frame (the reason BIF is
/// elided); `{erl_eval, do_apply, [a,b]}` is the `error/2` arglist substituted
/// into that caller frame; `{erlang, 'div'/hd, Args}` is a genuine BIF fault
/// keeping its own frame. Verified against OTP 29.0.5 (see module docs).
const REASON_BIF_EXPECTED_TOP: &[&str] = &[
    "{erl_eval,do_apply,7}",
    "{erl_eval,do_apply,[a,b]}",
    "{erl_eval,do_apply,7}",
    "{erl_eval,do_apply,7}",
    "{erl_eval,do_apply,7}",
    "{erlang,'div',[1,0]}",
    "{erlang,hd,[[]]}",
];

/// When `erl_eval` applies a reason-raising BIF (`error/1,2`, `exit/1`,
/// `throw/1`), OTP elides the BIF from its own stacktrace: the top frame is the
/// caller (`erl_eval:do_apply/7`), with `error/2`'s arglist substituted for the
/// caller frame's arity. DREAM used to synthesise a spurious `{erlang, error,
/// [Reason]}` apply frame; this battery is the regression guard. A genuinely-
/// failing BIF (`1 div 0`, `hd([])`) keeps the BIF frame as the trace top.
///
/// The harness drops each top frame's file/line `Loc` (per-run escript-name
/// noise) and pins the normalised `{M, F, A}` against OTP 29.0.5 live.
#[test]
fn dream_erl_eval_reason_bif_stacktrace_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    // Build a bespoke escript: each case evals under a try that captures the
    // stacktrace and prints the normalised top frame (file/line `Loc` dropped,
    // since it carries the escript's generated module name + line as per-run
    // noise).
    let mut body = String::from("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n");
    for (i, expr) in REASON_BIF_CASES.iter().enumerate() {
        body.push_str(&format!("    tf({i}, {expr:?}),\n"));
    }
    body.push_str("    halt(0).\n");
    body.push_str(
        "tf(I, S) ->\n\
         \x20   {ok,T,_} = erl_scan:string(S),\n\
         \x20   {ok,E} = erl_parse:parse_exprs(T),\n\
         \x20   R = try erl_eval:exprs(E, erl_eval:new_bindings()) of\n\
         \x20           {value,_,_} -> no_raise\n\
         \x20       catch _:_:St ->\n\
         \x20           case St of [{M,F,A,_}|_] -> {M,F,A}; _ -> St end\n\
         \x20       end,\n\
         \x20   io:format(\"~b|~0tp~n\", [I, R]).\n",
    );
    let script = write_escript(&body, "reason-bif-st");

    let want: Vec<String> = REASON_BIF_EXPECTED_TOP
        .iter()
        .enumerate()
        .map(|(i, top)| format!("{i}|{top}"))
        .collect();

    // Sanity gate: OTP 29.0.5 must produce the pinned baseline.
    let otp_lines = run_battery(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines, want,
        "sanity: OTP 29.0.5 reason-BIF stacktrace baseline drifted from pinned"
    );

    // The contract: DREAM matches OTP -- no spurious reason-BIF frame.
    let dream_lines = run_battery(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM reason-BIF stacktrace top frame diverged from OTP 29.0.5"
    );
}

/// `error/3` preserves the original reason, replaces caller Args only for a
/// list, and attaches only the last valid EEP-54 map. An invalid option drops
/// earlier maps, as in pinned OTP 29.0.5 `bif.c::error_3`.
#[test]
fn dream_erl_eval_error_3_stacktrace_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let cases = [
        "erlang:error(e,[a,b],[{error_info,#{note=>first}},{error_info,#{note=>last}}]).",
        "erlang:error(e,[a,b],[{error_info,#{note=>first}},bad]).",
        "erlang:error(e,[a,b],[{error_info,#{note=>first}}|bad]).",
        "erlang:error(e,none,[{error_info,#{note=>last}}]).",
    ];
    let expected = [
        "{error,e,erl_eval,do_apply,[a,b],{error_info,#{note => last}}}",
        "{error,e,erl_eval,do_apply,[a,b],false}",
        "{error,e,erl_eval,do_apply,[a,b],false}",
        "{error,e,erl_eval,do_apply,7,{error_info,#{note => last}}}",
    ];
    let mut body = String::from("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n");
    for (i, expr) in cases.iter().enumerate() {
        body.push_str(&format!("    tf({i}, {expr:?}),\n"));
    }
    body.push_str("    halt(0).\n");
    body.push_str(
        "tf(I, S) ->\n\
         \x20   {ok,T,_} = erl_scan:string(S),\n\
         \x20   {ok,E} = erl_parse:parse_exprs(T),\n\
         \x20   R = try erl_eval:exprs(E, erl_eval:new_bindings()) of\n\
         \x20           {value,_,_} -> no_raise\n\
         \x20       catch C:Reason:St ->\n\
         \x20           case St of\n\
         \x20               [{M,F,A,L}|_] -> {C,Reason,M,F,A,lists:keyfind(error_info,1,L)};\n\
         \x20               _ -> St\n\
         \x20           end\n\
         \x20       end,\n\
         \x20   io:format(\"~b|~0tp~n\", [I, R]).\n",
    );
    let script = write_escript(&body, "error-3-st");
    let want: Vec<String> = expected
        .iter()
        .enumerate()
        .map(|(i, top)| format!("{i}|{top}"))
        .collect();
    let otp_lines = run_battery(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines, want,
        "pinned OTP 29.0.5 error/3 baseline drifted"
    );
    let dream_lines = run_battery(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(dream_lines, otp_lines, "DREAM error/3 top frame diverged");
}

/// OTP's preloaded `erts_internal.beam` owns `spawn_init/1`: it applies a
/// valid MFA and raises `function_clause` for a malformed argument. A native
/// callback that always returns `ok` would suppress both observable outcomes.
#[test]
fn dream_erts_internal_spawn_init_beam_body_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let script = write_escript(
        "#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n\
         \x20   io:format(\"valid|~0tp~n\", [erts_internal:spawn_init({erlang, abs, [-7]})]),\n\
         \x20   Invalid = try erts_internal:spawn_init(bad) of\n\
         \x20       Value -> {ok, Value}\n\
         \x20   catch Class:Reason -> {Class, Reason}\n\
         \x20   end,\n\
         \x20   io:format(\"invalid|~0tp~n\", [Invalid]),\n\
         \x20   halt(0).\n",
        "spawn-init-beam",
    );
    let expected = vec![
        "valid|7".to_owned(),
        "invalid|{error,function_clause}".to_owned(),
    ];
    let otp_lines = run_battery(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(otp_lines, expected, "pinned OTP 29.0.5 spawn_init drifted");
    let dream_lines = run_battery(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM spawn_init BEAM body diverged"
    );
}

/// `nif_error/1,2` keeps a genuine BIF frame with the complete original
/// argument list and EEP-54 module map, unlike caller-frame `error/1,2`.
#[test]
fn dream_erl_eval_nif_error_bif_frame_matches_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let cases = [
        "erlang:nif_error({opaque,17}).",
        "erlang:nif_error({opaque,17},[a,b]).",
    ];
    let expected = [
        "{error,{opaque,17},erlang,nif_error,[{opaque,17}],{error_info,#{module => erl_erts_errors}}}",
        "{error,{opaque,17},erlang,nif_error,[{opaque,17},[a,b]],{error_info,#{module => erl_erts_errors}}}",
    ];
    let mut body = String::from("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n");
    for (i, expr) in cases.iter().enumerate() {
        body.push_str(&format!("    tf({i}, {expr:?}),\n"));
    }
    body.push_str("    halt(0).\n");
    body.push_str(
        "tf(I, S) ->\n\
         \x20   {ok,T,_} = erl_scan:string(S),\n\
         \x20   {ok,E} = erl_parse:parse_exprs(T),\n\
         \x20   R = try erl_eval:exprs(E, erl_eval:new_bindings()) of\n\
         \x20           {value,_,_} -> no_raise\n\
         \x20       catch C:Reason:St ->\n\
         \x20           case St of\n\
         \x20               [{M,F,A,L}|_] -> {C,Reason,M,F,A,lists:keyfind(error_info,1,L)};\n\
         \x20               _ -> St\n\
         \x20           end\n\
         \x20       end,\n\
         \x20   io:format(\"~b|~0tp~n\", [I, R]).\n",
    );
    let script = write_escript(&body, "nif-error-st");
    let want: Vec<String> = expected
        .iter()
        .enumerate()
        .map(|(i, top)| format!("{i}|{top}"))
        .collect();
    let otp_lines = run_battery(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines, want,
        "pinned OTP 29.0.5 nif_error baseline drifted"
    );
    let dream_lines = run_battery(&dream_bin(), &["escript"], &script, &otp_root);
    assert_eq!(dream_lines, otp_lines, "DREAM nif_error BIF frame diverged");
}

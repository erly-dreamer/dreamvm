%% Per-operation probe: each Kind runs a tight loop of one operation N times.
%% Driven by op-cost-instructions.py, which reports instructions:u per iteration.
-module(op_cost_probe).
-export([run/2, id/1, noop2/2]).
id(X) -> X.
run(K, N) -> go(K, N).
go(add,N) -> add(N,0);
go(element,N) -> el(N,{1,2,3,4},0);
go(setelement,N) -> se(N,{1,2,3,4},x);
go(tuple,N) -> tp(N,0);
go(cons,N) -> cn(N,[]);
go(fun_,N) -> fn(N,fun(X)->X end,0);
go(remote,N) -> rm(N,0);
go(remote_self,N) -> rs(N,0);
go(remote_peer,N) -> rp(N,0);
go(trav_none,N) -> trav(N,none);
go(trav_local,N) -> trav(N,loc);
go(trav_remote,N) -> trav(N,self_);
go(trav_peer,N) -> trav(N,peer);
go(lit_atom,N) -> la(N,0);
go(lit_tuple,N) -> lt(N,0);
go(lit_list,N) -> ll(N,0);
go(par_remote,N) -> par(N,8,self_);
go(par_local,N) -> par(N,8,loc);
go(is_key_int,N) -> ik(N,#{1=>a,2=>b,3=>c},0);
go(get_atom,N) -> ga(N,#{a=>1,b=>2,c=>3},0);
go(map_put,N) -> mp(N,#{a=>1},0);
go(length,N) -> ln(N,[1,2,3,4,5,6,7,8],0);
go(reverse8,N) -> rv(N,[1,2,3,4,5,6,7,8],[]);
go(member8,N) -> mb(N,[1,2,3,4,5,6,7,8],false);
go(binpart,N) -> bp(N,<<"hello world">>,0);
go(atom_to_list,N) -> al(N,[]);
go(ets_lookup,N) -> T=ets:new(t,[set]), ets:insert(T,{k,1}), et(N,T,[]);
go(phash2,N) -> ph(N,0);
go(spawn_proc,N) -> sp(N);
go(send_self,N) -> ss(N);
go(is_key_hamt_lit,N) -> {_,H}=mq(), ikl(N,H,0);
go(is_key_hamt_res,N) -> {K,H}=mq(), ikr(N,K,H,0);
go(is_key_flat_res,N) -> {K,_}=mq(), ikr(N,K,#{a=>1,K=>2,b=>3},0);
go(get_hamt_res,N) -> {K,H}=mq(), gr(N,K,H,0);
go(match_hamt_res,N) -> {K,H}=mq(), mr(N,K,H,0);
go(absent_hamt_res,N) -> {_,H}=mq(), ikr(N,{v,{id(4),a}},H,0);
go(eq_compound,N) -> eqc(N,mk(3,a),mk(3,a),0);
go(eq_deep,N) -> eqc(N,{mk(1,2),{mk(2,3),mk(4,5)}},{mk(1,2),{mk(2,3),mk(4,5)}},0);
go(sets_is_element,N) -> {K,_}=mq(), S=sets:from_list([{k,I}||I<-lists:seq(1,64)]++[K],[{version,2}]), se2(N,K,S,0).
add(0,A)->A; add(N,A)->add(N-1,A+1).
el(0,_,A)->A; el(N,T,_)->el(N-1,T,element(2,T)).
se(0,_,A)->A; se(N,T,_)->se(N-1,T,setelement(2,T,x)).
tp(0,A)->A; tp(N,_)->tp(N-1,{N,N}).
cn(0,A)->A; cn(N,_)->cn(N-1,[N|[N]]).
fn(0,_,A)->A; fn(N,F,_)->fn(N-1,F,F(N)).
rm(0,A)->A; rm(N,_)->rm(N-1,id(N)).
%% Fully qualified calls: to this module, and to another loaded module.
rs(0,A)->A; rs(N,_)->rs(N-1,op_cost_probe:id(N)).
rp(0,A)->A; rp(N,_)->rp(N-1,op_cost_probe_peer:id(N)).
ik(0,_,A)->A; ik(N,M,_)->ik(N-1,M,maps:is_key(2,M)).
ga(0,_,A)->A; ga(N,M,_)->ga(N-1,M,maps:get(b,M)).
mp(0,_,A)->A; mp(N,M,_)->mp(N-1,M,M#{b=>N}).
ln(0,_,A)->A; ln(N,L,_)->ln(N-1,L,length(L)).
rv(0,_,A)->A; rv(N,L,_)->rv(N-1,L,lists:reverse(L)).
mb(0,_,A)->A; mb(N,L,_)->mb(N-1,L,lists:member(8,L)).
bp(0,_,A)->A; bp(N,B,_)->bp(N-1,B,binary:part(B,2,3)).
al(0,A)->A; al(N,_)->al(N-1,atom_to_list(abc)).
et(0,_,A)->A; et(N,T,_)->et(N-1,T,ets:lookup(T,k)).
ph(0,A)->A; ph(N,_)->ph(N-1,erlang:phash2({N,x})).
sp(0)->ok; sp(N)->{P,R}=spawn_monitor(fun()->ok end), receive {'DOWN',R,_,P,_}->ok end, sp(N-1).
ss(0)->ok; ss(N)->self()!x, receive x->ok end, ss(N-1).
%% Interpreter-path calls: a 1000-element list traversed repeatedly, N elements
%% in all. The loop is not a native-candidate integer loop, so the cost of a call
%% is the interpreter's own: trav_none is the traversal alone, trav_local adds a
%% non-tail local call per element, trav_remote a fully qualified call to this
%% module and trav_peer one to op_cost_probe_peer.
trav(N,K) -> trav_n(N div 1000,lists:seq(1,1000),K).
trav_n(0,_,_) -> ok;
trav_n(M,L,K) -> trav_one(K,L), trav_n(M-1,L,K).
trav_one(none,L) -> t0(L);
trav_one(loc,L) -> t1(L);
trav_one(self_,L) -> t2(L);
trav_one(peer,L) -> t3(L).
t0([_|T]) -> t0(T); t0([]) -> ok.
t1([_|T]) -> id(x), t1(T); t1([]) -> ok.
t2([_|T]) -> op_cost_probe:id(x), t2(T); t2([]) -> ok.
t3([_|T]) -> op_cost_probe_peer:id(x), t3(T); t3([]) -> ok.
%% Eight processes traverse and call at once, N elements in all. Run it at
%% `+S 1` and `+S 8` and compare cycles:u: a lock every remote call takes shows
%% as cycles that grow with schedulers while instructions stay flat.
par(N,W,K) ->
    Me = self(),
    Ref = make_ref(),
    Pids = [spawn(fun() -> trav(N div W,K), Me ! {Ref,self()} end) || _ <- lists:seq(1,W)],
    [receive {Ref,P} -> ok end || P <- Pids],
    ok.
mq() -> K={v,{id(3),a}}, {K,maps:from_list([{{k,I},I}||I<-lists:seq(1,64)]++[{K,1}])}.
mk(X,Y) -> {v,{id(X),Y,[X,Y]}}.
ikl(0,_,A)->A; ikl(N,H,_)->ikl(N-1,H,maps:is_key({v,{3,a}},H)).
ikr(0,_,_,A)->A; ikr(N,K,H,_)->ikr(N-1,K,H,maps:is_key(K,H)).
gr(0,_,_,A)->A; gr(N,K,H,_)->gr(N-1,K,H,maps:get(K,H)).
mr(0,_,_,A)->A; mr(N,K,H,_)->mr(N-1,K,H,case H of #{K:=V}->V end).
eqc(0,_,_,A)->A; eqc(N,X,Y,_)->eqc(N-1,X,Y,X=:=Y).
se2(0,_,_,A)->A; se2(N,K,S,_)->se2(N-1,K,S,sets:is_element(K,S)).
%% A call whose first argument is an atom, a compound module literal, or a
%% 100-element literal list. The literal is a tagged pointer in OTP; its cost in
%% DREAM is the move that publishes it.
noop2(_, _) -> ok.
la(0,A) -> A; la(N,_) -> la(N-1,noop2(x,y)).
lt(0,A) -> A; lt(N,_) -> lt(N-1,noop2({v,{3,a}},y)).
ll(0,A) -> A; ll(N,_) -> ll(N-1,noop2([1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50],y)).

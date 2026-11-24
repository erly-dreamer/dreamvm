%% Observe the actual auth:init frame after suspending that original child.
%% Waiting status or an unsettled supervisor reply alone is not an init witness.
%% Only after that witness may the original cookie caller be tested for queued
%% admission; resume restores the same child and its original startup reply.
-module(auth_initialization_order).
-export([run/0]).
run() -> attempt(16).
attempt(0) -> erlang:error(no_initializer_captured);
attempt(N) ->
 ok=supervisor:terminate_child(net_sup,auth), Parent=self(), Ref=make_ref(),
 spawn(fun()->Parent!{Ref,supervisor:restart_child(net_sup,auth)} end),
 case hold(Ref,200) of
  completed -> attempt(N-1);
  {held,P} ->
   W=spawn(fun()->Parent!{cookie_result,self(),erlang:get_cookie()} end),
   Mode=queued(P,W,5000), true=erlang:resume_process(P),
   receive {Ref,{ok,P}} -> ok after 5000 -> erlang:error(no_auth_ready) end,
   Cookie=case Mode of queued -> receive {cookie_result,W,C}->C after 5000->erlang:error(no_cookie_reply) end; {early,C}->C end,
   erlang:display({auth_init_access,Mode,Cookie}), halt()
 end.
hold(Ref,0) -> receive {Ref,_}->completed after 5000->erlang:error(no_restart) end;
hold(Ref,N) ->
 receive {Ref,_}->completed after 0 ->
  case whereis(auth) of
   undefined -> erlang:yield(), hold(Ref,N-1);
   P ->
    case try erlang:suspend_process(P) catch error:badarg -> false end of
     true ->
      {current_stacktrace,Stack}=process_info(P,current_stacktrace),
      case lists:any(fun({auth,init,1,_})->true;(_)->false end,Stack) of
       true->{held,P};
       false->true=erlang:resume_process(P),erlang:yield(),hold(Ref,N-1)
      end;
     _ -> erlang:yield(),hold(Ref,N-1)
    end
  end
 end.
queued(_P,_W,0)->erlang:error(no_admitted_cookie_call);
queued(P,W,N)->
 {messages,Messages}=process_info(P,messages),
 case lists:any(fun({'$gen_call',{Caller,_},get_our_cookie})->Caller=:=W;(_)->false end,Messages) of
  true->queued;
  false->receive {cookie_result,W,C}->{early,C} after 1->queued(P,W,N-1) end
 end.

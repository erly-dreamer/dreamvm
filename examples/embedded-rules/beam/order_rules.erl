-module(order_rules).
-export([quote/2, quote_in_process/0, last_quote/0, service_fee/1]).

quote(Subtotal, Credits) when Subtotal >= 0, Credits >= 0 ->
    Ref = make_ref(),
    discount_rules ! {'$gen_call', {self(), Ref},
                      {apply_discount, Subtotal, Credits}},
    {discounted, Net} = receive
        {Ref, Reply} -> Reply
    after 1000 ->
        erlang:error(discount_rules_timeout)
    end,
    ServiceFee = ?MODULE:service_fee(Net),
    {quote, Net, ServiceFee, Net + ServiceFee}.

%% The Rust application links this exported function through #[bif].
service_fee(_Net) ->
    erlang:nif_error(nif_not_loaded).

quote_in_process() ->
    receive
        {quote_request, Subtotal, Credits} ->
            Quote = quote(Subtotal, Credits),
            put(last_quote, Quote),
            self() ! {quote_ready, Quote},
            {process_quote, self(), Quote}
    end.

last_quote() ->
    get(last_quote).

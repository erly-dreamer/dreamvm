-module(order_rules).
-export([quote/2, quote_in_process/0, last_quote/0, service_fee/1,
         discount_in_process/0, initialize_discount/0]).

quote(Subtotal, Credits) when Subtotal >= 0, Credits >= 0 ->
    Ref = make_ref(),
    discount_rules ! {'$gen_call', {self(), Ref},
                      {apply_discount, Subtotal, Credits}},
    {discounted, Net, ServiceFee} = receive
        {Ref, Reply} -> Reply
    after 1000 ->
        erlang:error(discount_rules_timeout)
    end,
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

%% The Rust service suspends its callback while this function receives from
%% the service's own mailbox and calls the linked lexical Rust fee helper.
discount_in_process() ->
    receive
        {discount_request, Subtotal, Credits} ->
            Net = erlang:max(0, Subtotal - Credits),
            Fee = ?MODULE:service_fee(Net),
            put(last_discount, {Net, Fee}),
            {Net, Fee} = get(last_discount),
            {service_discount, self(), Net, Fee}
    end.

%% Initialize this service's dictionary through the linked Rust fee provider.
initialize_discount() ->
    Fee = ?MODULE:service_fee(0),
    put(last_discount, {0, Fee}),
    {service_discount, self(), 0, Fee}.

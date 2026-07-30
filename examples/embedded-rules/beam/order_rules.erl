-module(order_rules).
-export([quote/2]).

quote(Subtotal, Credits) ->
    Ref = make_ref(),
    discount_rules ! {'$gen_call', {self(), Ref},
                      {apply_discount, Subtotal, Credits}},
    {discounted, Net} = receive
        {Ref, Reply} -> Reply
    after 1000 ->
        erlang:error(discount_rules_timeout)
    end,
    ServiceFee = Net div 10,
    {quote, Net, ServiceFee, Net + ServiceFee}.

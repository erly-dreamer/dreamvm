-module(order_rules).
-export([quote/2]).

quote(Subtotal, Credits) ->
    {discounted, Net} = gen_server:call(
        discount_rules,
        {apply_discount, Subtotal, Credits}
    ),
    ServiceFee = Net div 10,
    {quote, Net, ServiceFee, Net + ServiceFee}.

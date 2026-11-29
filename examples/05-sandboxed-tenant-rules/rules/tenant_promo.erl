%% A tenant's checkout promotion, written in Erlang by the tenant.
%%
%% apply_promo(CartCents, ItemCount, Tier) picks the best discount for a
%% cart and returns {promo, DiscountCents, TotalCents, RuleName}.
-module(tenant_promo).
-export([apply_promo/3]).

apply_promo(CartCents, ItemCount, Tier)
  when is_integer(CartCents), CartCents >= 0, is_integer(ItemCount), is_atom(Tier) ->
    {Discount, Rule} = best_discount(CartCents, ItemCount, Tier),
    {promo, Discount, CartCents - Discount, Rule}.

%% Gold members get 15% off, carts of 10 or more items get 10% off, and
%% carts of 100.00 or more get a flat 5.00 off. The first match wins.
best_discount(Cart, _Items, gold) ->
    {Cart * 15 div 100, gold_member};
best_discount(Cart, Items, _Tier) when Items >= 10 ->
    {Cart div 10, bulk_order};
best_discount(Cart, _Items, _Tier) when Cart >= 10000 ->
    {500, big_cart};
best_discount(_Cart, _Items, _Tier) ->
    {0, no_promo}.

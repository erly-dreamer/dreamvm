-module(tenant_rules).
-export([score/1, review_score/1, reserve_bytes/1]).

score(Items) ->
    {score, sum(Items, 0)}.

sum(0, Total) ->
    Total;
sum(Items, Total) ->
    sum(Items - 1, Total + Items).

review_score({score, Total}) ->
    Total + 10.

reserve_bytes(Size) ->
    try byte_size(binary:copy(<<0>>, Size))
    catch
        error:system_limit -> system_limit
    end.

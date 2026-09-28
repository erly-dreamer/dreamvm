%% Public crypto:pbkdf2_hmac/5 error reasons through the installed OTP NIF.
%% The last row runs on OTP's dirty CPU scheduler and exercises DREAM's
%% selected worker completion. Source: lib/crypto/c_src/pbkdf2_hmac.c.
-module(crypto_pbkdf2_errors).
-export([run/0]).

run() ->
    [observe(iter_not_integer,
             fun() -> crypto:pbkdf2_hmac(sha256, <<1>>, <<2>>, nope, 16) end),
     observe(iter_zero,
             fun() -> crypto:pbkdf2_hmac(sha256, <<1>>, <<2>>, 0, 16) end),
     observe(length_not_integer,
             fun() -> crypto:pbkdf2_hmac(sha256, <<1>>, <<2>>, 1, nope) end),
     observe(length_zero,
             fun() -> crypto:pbkdf2_hmac(sha256, <<1>>, <<2>>, 1, 0) end),
     observe(unknown_digest,
             fun() -> crypto:pbkdf2_hmac(sha1, <<1>>, <<2>>, 1, 16) end),
     observe(ineligible_digest,
             fun() -> crypto:pbkdf2_hmac(sha3_256, <<1>>, <<2>>, 1, 16) end),
     observe(nonbinary_password,
             fun() -> crypto:pbkdf2_hmac(sha256, [1], <<2>>, 1, 16) end),
     observe(nonbinary_salt,
             fun() -> crypto:pbkdf2_hmac(sha256, <<1>>, [2], 1, 16) end),
     observe(dirty_low_level,
             fun() -> crypto:pbkdf2_hmac(sha256, <<1>>, <<2>>, 2147483648, 1) end)].

observe(Label, Call) ->
    try Call() of
        Value -> {Label, value, Value}
    catch
        Class:Reason:Stack ->
            [{Module, Function, ArgsOrArity, Location} | _] = Stack,
            Arity = case ArgsOrArity of
                        Args when is_list(Args) -> length(Args);
                        Number -> Number
                    end,
            ErrorInfo = proplists:get_value(error_info, Location, #{}),
            ArgNum = maps:get(erl_function_arg_num, ErrorInfo, absent),
            {Label, Class, Reason, {Module, Function, Arity}, ArgNum}
    end.

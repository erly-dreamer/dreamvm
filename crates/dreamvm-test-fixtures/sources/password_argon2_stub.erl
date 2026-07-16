%% Minimal loaded-module stand-in for argon2_elixir 4.1.3's NIF stubs.
-module('Elixir.Argon2.Base').
-export([hash_nif/10, verify_nif/3, error_nif/1, encodedlen_nif/6]).

hash_nif(_, _, _, _, _, _, _, _, _, _) -> erlang:nif_error(not_loaded).
verify_nif(_, _, _) -> erlang:nif_error(not_loaded).
error_nif(_) -> erlang:nif_error(not_loaded).
encodedlen_nif(_, _, _, _, _, _) -> erlang:nif_error(not_loaded).

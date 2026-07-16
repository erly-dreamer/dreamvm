%% Minimal loaded-module stand-in for bcrypt_elixir 3.3.2's NIF stubs.
-module('Elixir.Bcrypt.Base').
-export([gensalt_nif/3, hash_nif/2, checkpass_nif/2]).

gensalt_nif(_, _, _) -> erlang:nif_error(not_loaded).
hash_nif(_, _) -> erlang:nif_error(not_loaded).
checkpass_nif(_, _) -> erlang:nif_error(not_loaded).

%% Erlang counterpart of elixir_spec_sample.ex for the cross-language differential oracle.
%%
%% Declares the same spec/type/callback content as the Elixir module.
%% erly-spec::from_forms parses this; erly-elixir-spec::parse parses the
%% Elixir .beam; the oracle asserts that the TypeExpr / FunctionType bodies
%% are identical for the shared declarations (shared = types/specs/callbacks
%% that exist in both languages). Elixir-only spellings are excluded:
%% @typep marks privacy in the declaration itself, while Erlang expresses
%% type privacy through -export_type membership (this module's -type
%% declarations are private because none of them is exported), and
%% @macrocallback has no Erlang form. Both are tested in the Elixir-only path.
-module(erly_elixir_spec_sample).

%% Types (shared with Elixir @type / @opaque)
-type plain_type() :: integer().
-type parameterised(A) :: {A, boolean()}.
-opaque opaque_type() :: binary().

%% Specs (shared with Elixir @spec)
-spec annotated_arg(X :: integer()) -> integer().
-spec simple_spec(integer()) -> boolean().
-spec bounded_spec(X) -> X when X :: integer().
-spec multi_arg_spec(integer(), atom(), boolean()) -> {integer(), atom()}.

%% Callbacks (shared with Elixir @callback)
-callback callback_one(integer()) -> boolean().
-callback callback_two(term(), term()) -> {ok, term()} | {error, term()}.

%% Stub implementations so the module compiles cleanly.
annotated_arg(X) -> X.
simple_spec(_X) -> true.
bounded_spec(X) -> X.
multi_arg_spec(N, A, _B) -> {N, A}.

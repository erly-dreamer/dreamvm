defmodule QuotedAtomModules do
  # Quoted-atom module references. tree-sitter-elixir emits these as
  # `quoted_atom` nodes (distinct from the `atom` node kind used for
  # `:lists`). All four module-relationship calls accept them; they are
  # valid Elixir (atom-named modules, e.g. Erlang modules with hyphens).
  use :"my-use-module"
  import :"my-import-module"
  alias :"my-alias-module"
  require :"my-require-module"
end

defmodule ComprehensiveExdoc do
  @moduledoc """
  A comprehensive module for testing all ExDoc attribute shapes.

  This module exercises all four recognised attribute names, all three
  AttributeBody variants, heredoc indentation stripping, charlist bodies,
  sigil fall-through, keyword-list bodies, and nested module scanning.
  """

  @typedoc "A string alias."
  @type text :: String.t()

  @typedoc 'A charlist alias.'
  @type charlist_alias :: charlist()

  @doc "Single-line doc."
  @spec single_line(integer()) :: integer()
  def single_line(x), do: x

  @doc """
  A multi-line heredoc doc body.

  This is a second paragraph.
  """
  @spec heredoc_func(term()) :: term()
  def heredoc_func(x), do: x

  @doc false
  @spec hidden_func() :: :hidden
  def hidden_func(), do: :hidden

  @moduledoc false

  @doc since: "1.0", deprecated: "Use new_func/0 instead."
  @spec keyword_func() :: :ok
  def keyword_func(), do: :ok

  @spec foo(integer()) :: integer()
  def foo(n), do: n + 1

  @doc ~S"A raw sigil string -- falls through to Other."
  @spec sigil_doc_func() :: :ok
  def sigil_doc_func(), do: :ok

  @doc ~s"An interpolatable sigil -- also falls through to Other."
  @spec sigil_s_func() :: :ok
  def sigil_s_func(), do: :ok

  @doc true
  @spec true_doc_func() :: :ok
  def true_doc_func(), do: :ok

  @behaviour GenServer

  @doc "Non-ASCII: cafe\u{0301} au lait."
  @spec unicode_func() :: :ok
  def unicode_func(), do: :ok

  @doc "Escape sequences: \\n \\t \\\" are not processed."
  @spec escape_func() :: :ok
  def escape_func(), do: :ok

  defmodule Inner do
    @moduledoc "An inner nested module."

    @typedoc "Inner type."
    @type inner_t :: atom()

    @doc "Inner function doc."
    @spec inner_func() :: :ok
    def inner_func(), do: :ok
  end

  defmodule InnerTwo do
    @moduledoc """
    Another nested module with a heredoc moduledoc.
    """

    @doc false
    @spec hidden_inner() :: :hidden
    def hidden_inner(), do: :hidden
  end
end

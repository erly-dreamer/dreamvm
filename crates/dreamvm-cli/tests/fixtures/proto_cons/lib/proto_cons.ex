defmodule ProtoCons.Job do
  @moduledoc "A struct that participates in the project-local Summable protocol."
  @enforce_keys [:id, :weight]
  defstruct id: nil, weight: 0
  def new(id, weight) when is_integer(weight), do: %__MODULE__{id: id, weight: weight}
end

defprotocol ProtoCons.Summable do
  @moduledoc "Anything that contributes a numeric cost. A project-local protocol."
  @fallback_to_any false
  def cost(value)
end

defimpl ProtoCons.Summable, for: ProtoCons.Job do
  def cost(%ProtoCons.Job{weight: w}), do: w
end

defimpl ProtoCons.Summable, for: Integer do
  def cost(n), do: n
end

defimpl ProtoCons.Summable, for: Float do
  def cost(n), do: n
end

defmodule ProtoCons.Summable.Util do
  def sum(items) when is_list(items) do
    Enum.reduce(items, 0, fn item, acc -> acc + ProtoCons.Summable.cost(item) end)
  end
end

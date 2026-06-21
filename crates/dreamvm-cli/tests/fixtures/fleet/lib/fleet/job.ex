defmodule Fleet.Job do
  @moduledoc """
  A unit of work. Demonstrates an Elixir struct with enforced keys plus a
  protocol implementation. `cost/1` flows through the `Fleet.Summable`
  protocol so `Fleet.Summable.sum/1` can total a heterogeneous list.
  """

  @enforce_keys [:id, :weight]
  defstruct id: nil, weight: 0, payload: %{}

  @type t :: %__MODULE__{id: term(), weight: non_neg_integer(), payload: map()}

  def new(id, weight, payload \\ %{}) when is_integer(weight) and weight >= 0 do
    %__MODULE__{id: id, weight: weight, payload: payload}
  end
end

defprotocol Fleet.Summable do
  @moduledoc "Anything that contributes a numeric cost can be summed."
  @fallback_to_any false
  @spec cost(t) :: number()
  def cost(value)
end

defimpl Fleet.Summable, for: Fleet.Job do
  def cost(%Fleet.Job{weight: w}), do: w
end

defimpl Fleet.Summable, for: Integer do
  def cost(n), do: n
end

defimpl Fleet.Summable, for: Float do
  def cost(n), do: n
end

defmodule Fleet.Summable.Util do
  @doc "Total the cost of a list via the protocol."
  def sum(items) when is_list(items) do
    Enum.reduce(items, 0, fn item, acc -> acc + Fleet.Summable.cost(item) end)
  end
end

# pipe.ex -- pipe operator usage.
defmodule Pipe do
  def process(list) do
    list
    |> Enum.filter(fn x -> x > 0 end)
    |> Enum.map(fn x -> x * 2 end)
    |> Enum.sum()
  end
end

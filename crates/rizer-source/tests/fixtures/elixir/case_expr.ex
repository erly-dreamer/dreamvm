# case_expr.ex -- case expression with pattern matching.
defmodule CaseExpr do
  def classify(n) do
    case n do
      0 -> :zero
      n when n > 0 -> :positive
      _ -> :negative
    end
  end
end

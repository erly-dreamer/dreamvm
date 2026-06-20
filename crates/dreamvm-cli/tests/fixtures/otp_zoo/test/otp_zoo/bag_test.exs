defmodule OtpZoo.BagTest do
  use ExUnit.Case, async: false

  alias OtpZoo.Bag

  setup do
    bag = start_supervised!({Bag, name: nil})
    %{bag: bag}
  end

  test "agent accumulates and drains in LIFO order", %{bag: bag} do
    Bag.add(bag, :a)
    Bag.add(bag, :b)
    Bag.add(bag, :c)
    assert Bag.all(bag) == [:c, :b, :a]
    assert Bag.take(bag) == :c
    assert Bag.all(bag) == [:b, :a]
  end

  test "draining an empty agent yields nil", %{bag: bag} do
    assert Bag.take(bag) == nil
  end
end

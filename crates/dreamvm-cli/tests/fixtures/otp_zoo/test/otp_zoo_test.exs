defmodule OtpZooTest do
  use ExUnit.Case, async: false
  doctest OtpZoo

  test "double/1 and greet/1" do
    assert OtpZoo.double(21) == 42
    assert OtpZoo.greet("Trillian") == "Hello, Trillian"
  end
end

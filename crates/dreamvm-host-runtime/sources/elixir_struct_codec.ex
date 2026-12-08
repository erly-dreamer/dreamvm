defmodule DreamTest.User do
  defstruct [:name, :note, :rank]
end

defmodule DreamTest.Wide do
  defstruct [
    f01: 0,
    f02: 0,
    f03: 0,
    f04: 0,
    f05: 0,
    f06: 0,
    f07: 0,
    f08: 0,
    f09: 0,
    f10: 0,
    f11: 0,
    f12: 0,
    f13: 0,
    f14: 0,
    f15: 0,
    f16: 0,
    f17: 0,
    f18: 0,
    f19: 0,
    f20: 0,
    f21: 0,
    f22: 0,
    f23: 0,
    f24: 0,
    f25: 0,
    f26: 0,
    f27: 0,
    f28: 0,
    f29: 0,
    f30: 0,
    f31: 0,
    f32: 0,
    note: nil
  ]
end

defmodule DreamTest.Exchange do
  def user, do: %DreamTest.User{name: "Ada"}
  def wide, do: %DreamTest.Wide{f32: 32, note: "last"}

  def check_user(%DreamTest.User{} = value), do: {value.name, value.note, value.rank}
  def check_wide(%DreamTest.Wide{} = value), do: {value.f32, value.note, map_size(value)}
end

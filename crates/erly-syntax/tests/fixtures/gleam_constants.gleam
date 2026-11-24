//// Module constants covering every `Constant` shape the cache can carry:
//// integers wide enough to need more than one bigint limb, floats, strings,
//// tuples, lists, bit arrays, records with labelled fields, and constant
//// references to other constants.

pub type Shape {
  Circle(radius: Float)
  Rect(width: Int, height: Int)
}

pub const small_int: Int = 42

pub const negative_int: Int = -7

pub const huge_int: Int = 123_456_789_012_345_678_901_234_567_890

pub const a_float: Float = 3.141_592_653_589_793

pub const negative_float: Float = -0.5

pub const a_string: String = "hello, cache"

pub const concatenated: String = "hello" <> ", " <> "cache"

pub const a_tuple: #(Int, String, Float) = #(1, "two", 3.0)

pub const a_list: List(Int) = [1, 2, 3]

pub const a_bit_array: BitArray = <<1, 2:size(16), 3:size(4), "utf":utf8>>

pub const a_record: Shape = Circle(radius: 1.5)

pub const another_record: Shape = Rect(width: 2, height: 3)

pub const aliased: Int = small_int

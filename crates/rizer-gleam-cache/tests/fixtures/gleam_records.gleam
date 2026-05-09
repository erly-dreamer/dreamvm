/// A module exercising records, record accessors, and module constants.
/// Used by rizer-gleam-cache fixture generation.

/// A simple record type.
pub type Point {
  Point(x: Float, y: Float)
}

/// A record type with multiple variants.
pub type Shape {
  Circle(center: Point, radius: Float)
  Rectangle(top_left: Point, width: Float, height: Float)
}

/// A module constant (Int).
pub const max_width: Int = 1920

/// A module constant (String).
pub const version: String = "1.0.0"

/// A module constant (Float).
pub const pi: Float = 3.14159

/// A function returning the x coordinate of a point.
pub fn point_x(p: Point) -> Float {
  p.x
}

/// A function returning the y coordinate of a point.
pub fn point_y(p: Point) -> Float {
  p.y
}

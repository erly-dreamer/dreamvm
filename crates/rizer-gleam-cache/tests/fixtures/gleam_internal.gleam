/// A module exercising @internal types and values.
/// Used by rizer-gleam-cache fixture generation.

/// An internal type -- only usable within the package.
@internal
pub type Secret {
  Secret(value: String)
}

/// A public type.
pub type Status {
  Active
  Inactive
}

/// An internal function.
@internal
pub fn reveal(s: Secret) -> String {
  s.value
}

/// A public function.
pub fn is_active(s: Status) -> Bool {
  case s {
    Active -> True
    Inactive -> False
  }
}

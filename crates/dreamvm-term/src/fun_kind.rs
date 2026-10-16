/// Distinguishes a local closure from an external `fun M:F/A` reference.
///
/// OTP stores this distinction in the `ErlFunThing` header. It affects
/// `fun_info(type)`, term ordering, and exact fun equality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FunKind {
    /// A closure created by `make_fun3` (NEW_FUN_EXT on the wire).
    Local,
    /// An external `fun M:F/A` reference (EXPORT_EXT on the wire).
    External,
}

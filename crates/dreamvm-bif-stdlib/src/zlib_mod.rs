//! End-of-stream policy enum for `zlib` inflate streams (`core_bifs`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EosBehavior {
    Error,
    Reset,
    Cut,
}

//! Framing and end-of-stream policy enums for `zlib` streams (`core_bifs`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ZlibMode {
    Zlib,
    Raw,
    Gzip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EosBehavior {
    Error,
    Reset,
    Cut,
}

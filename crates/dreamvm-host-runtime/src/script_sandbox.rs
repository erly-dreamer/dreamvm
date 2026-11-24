#![forbid(unsafe_code)]

//! Synchronous, Tokio-free embedded script sandbox over `beam-core` and [`SandboxSurface`].

pub use dreamvm_core_bif::{AllowedModules, BifVisibilityMask, SandboxPolicy, SandboxSurface};

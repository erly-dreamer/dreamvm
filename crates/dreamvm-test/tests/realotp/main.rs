//! Consolidated live-OTP toolchain and inline-source integration tests for `dreamvm-test`.

#[cfg(feature = "runtime")]
mod code_load_caller_mail;
#[cfg(feature = "runtime")]
mod cold_handle_leak_bound;
#[cfg(feature = "runtime")]
mod embedded_vm_otp;
#[cfg(feature = "runtime")]
mod inline_source;
#[cfg(feature = "runtime")]
mod oracle_and_macros_otp;
#[cfg(feature = "runtime")]
mod shifted_binaries_otp;
mod toolchain_oracle_pool;

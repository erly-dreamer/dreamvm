//! OTP process-group operations through the VM's installed PG host.
//!
//! Distributed DREAM nodes install a supervised process-group host after their
//! node identity is established. The lexical providers expose `pg:join/3`,
//! `pg:leave/3`, `pg:monitor_scope/1`, `pg:monitor/2`, `pg:demonitor/2`,
//! `pg:get_members/2`, `pg:get_local_members/2`, and `pg:which_groups/1`.
//! OTP's loaded `pg.beam` supplies the convenience wrappers.
//!
//! Group arguments retain their complete canonical source until the host
//! request is admitted. Wait-bearing work parks only its caller; results are
//! constructed in the destination process. Membership notifications preserve
//! FIFO order across publication retry. A standalone VM without an installed
//! host leaves these calls to the loaded bytecode implementation.

#![forbid(unsafe_code)]

mod selected;

#[doc(hidden)]
pub use selected::{SelectedPgService, install_selected_pg_service};

//! OTP process-group operations through the VM's installed PG host.
//!
//! Distributed DREAM nodes install a supervised process-group host after their
//! node identity is established. `core_pg` exposes `pg:join/{2,3}`,
//! `pg:leave/{2,3}`, `pg:monitor_scope/{0,1}`, `pg:monitor/{1,2}`,
//! `pg:demonitor/{1,2}`, `pg:get_members/{1,2}`, `pg:get_local_members/{1,2}`,
//! `pg:which_groups/{0,1}`, and `pg:which_local_groups/{0,1}` over
//! `CoreBifRegistration`.

#![forbid(unsafe_code)]

pub mod core_pg;

pub use core_pg::*;

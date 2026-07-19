//! External proof that Rustler's default feature chain resolves through DREAM.

/// Keep one ordinary safe item in the compiled dependency graph.
pub fn normal_scheduler_flag() -> isize {
    rustler::SchedulerFlags::Normal as isize
}

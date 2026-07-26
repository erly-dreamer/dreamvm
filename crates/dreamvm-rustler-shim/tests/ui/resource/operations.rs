use rustler::{Env, LocalPid, Monitor, Resource, ResourceArc};

fn unavailable<'a, T: Resource>(
    resource: &ResourceArc<T>,
    env: Env<'a>,
    pid: &LocalPid,
    monitor: &Monitor,
) {
    let _ = env.monitor(resource, pid);
    let _ = env.demonitor(resource, monitor);
    let _ = resource.monitor(Some(env), pid);
    let _ = resource.demonitor(Some(env), monitor);
    let _ = resource.make_binary(env, |_| &[]);
}

fn main() {}

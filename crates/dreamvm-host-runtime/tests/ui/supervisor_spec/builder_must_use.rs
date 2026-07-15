#![deny(unused_must_use)]

use dreamvm_host_runtime::home::AsyncTask;
use dreamvm_host_runtime::{Child, ProcessSpec, ServiceSpec, ServiceStart, SupervisorSpec};

fn service_spec() -> ServiceSpec {
    unimplemented!()
}

fn service_start() -> ServiceStart {
    unimplemented!()
}

fn process_spec() -> ProcessSpec<AsyncTask> {
    unimplemented!()
}

fn child() -> Child {
    unimplemented!()
}

fn supervisor_spec() -> SupervisorSpec {
    unimplemented!()
}

fn main() {
    service_spec();
    service_start();
    process_spec();
    child();
    supervisor_spec();
}

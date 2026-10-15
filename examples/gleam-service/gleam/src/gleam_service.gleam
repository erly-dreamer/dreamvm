/// An ordinary BEAM PID returned by the service binding.
pub type Service

pub type Snapshot {
  Snapshot(owner: Service, count: Int)
}

@external(erlang, "gleam_service_bridge", "start")
fn start() -> Service

@external(erlang, "gleam_service_bridge", "add")
fn add(service: Service, amount: Int) -> Snapshot

@external(erlang, "gleam_service_bridge", "stop")
fn stop(service: Service) -> Bool

/// Start the application, call its original service twice, and stop it.
pub fn run() -> #(Bool, Int, Int, Bool) {
  let service = start()
  let Snapshot(first_owner, first) = add(service, 5)
  let Snapshot(second_owner, second) = add(service, 7)
  #(service == first_owner && service == second_owner, first, second, stop(service))
}

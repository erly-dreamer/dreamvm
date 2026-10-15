import dream_gleam_dep
import gleam/erlang/process.{type Pid, type Subject}
import gleam/list
import gleam/otp/actor
import gleam/otp/static_supervisor
import gleam/otp/supervision
import gleam/string

@external(erlang, "dream_gleam_priv", "read")
fn read_priv() -> BitArray

pub fn answer() {
  dream_gleam_dep.answer()
}

pub fn probe() {
  #(answer(), read_priv())
}

// Exercise generated stdlib modules and their Erlang Unicode/string FFI.
pub fn stdlib_probe() {
  let numbers =
    [1, 2, 3, 4]
    |> list.map(fn(value) { value * 2 })
    |> list.filter(fn(value) { value > 4 })
    |> list.reverse
  #(
    numbers,
    string.uppercase("h\u{e9}ll\u{f6}"),
    string.split("one::two", "::"),
    string.length("e\u{301}"),
  )
}

// A real supervisor restarts the actor, while unrelated subject mail stays queued.
type CounterMessage {
  Add(Int, Subject(#(Pid, Int)))
}

fn counter_start(notifications: Subject(#(Pid, Subject(CounterMessage)))) {
  actor.new_with_initialiser(1000, fn(subject) {
    process.send(notifications, #(process.self(), subject))
    Ok(actor.initialised(0))
  })
  |> actor.on_message(fn(count, message) {
    let Add(amount, reply) = message
    let count = count + amount
    process.send(reply, #(process.self(), count))
    actor.continue(count)
  })
  |> actor.start
}

fn down_reason(monitor: process.Monitor, expected_pid: Pid) {
  let assert Ok(process.ProcessDown(monitor: received, pid: pid, reason: reason)) =
    process.new_selector()
    |> process.select_specific_monitor(monitor, fn(down) { down })
    |> process.selector_receive(1000)
  let assert True = received == monitor
  let assert True = pid == expected_pid
  reason
}

@external(erlang, "gen_server", "stop")
fn stop_supervisor(pid: Pid) -> Nil

pub fn otp_probe() {
  let owner = process.self()
  let unread = process.new_subject()
  process.send(unread, "still queued")
  let notifications = process.new_subject()
  let assert Ok(supervisor) =
    static_supervisor.new(static_supervisor.OneForOne)
    |> static_supervisor.add(
      supervision.worker(fn() { counter_start(notifications) }),
    )
    |> static_supervisor.start
  process.unlink(supervisor.pid)
  let supervisor_monitor = process.monitor(supervisor.pid)
  let assert Ok(#(first_pid, first)) = process.receive(notifications, 1000)
  let #(reply_pid, count) = actor.call(first, 1000, Add(5, _))
  let assert True = reply_pid == first_pid
  let first_monitor = process.monitor(first_pid)
  process.kill(first_pid)
  let first_reason = down_reason(first_monitor, first_pid)
  let assert Ok(#(second_pid, second)) = process.receive(notifications, 1000)
  let assert True = first_pid != second_pid
  let #(replacement_pid, reset_count) = actor.call(second, 1000, Add(0, _))
  let assert True = replacement_pid == second_pid
  let second_monitor = process.monitor(second_pid)
  stop_supervisor(supervisor.pid)
  let supervisor_reason = down_reason(supervisor_monitor, supervisor.pid)
  let second_reason = down_reason(second_monitor, second_pid)
  let assert Ok(sentinel) = process.receive(unread, 0)
  let assert True = owner == process.self()
  #(
    count,
    reset_count,
    first_reason,
    supervisor_reason,
    second_reason,
    sentinel,
  )
}

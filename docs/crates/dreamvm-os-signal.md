# dreamvm-os-signal

Layer: 4 (foundation above erly, with no internal runtime dependencies).

## Purpose

`dreamvm-os-signal` owns the process's operating-system signal dispositions.
A signal disposition belongs to the whole OS process, not to one VM, so this
crate is the single place in DREAM that installs handlers for the signals a VM
manages. It knows nothing about terms, processes, or schedulers: a VM supplies
the delivery callback that turns a signal into a message.

## The model

- **One owner.** `claim(deliver)` returns an `OsSignalOwner`. While it lives,
  a second claim fails with `ClaimError::AlreadyOwned`. Dropping the owner
  restores the default action of every signal it changed and releases the
  claim. The CLI's VM always claims; an embedded VM claims only when its
  configuration opts in.
- **Dispositions.** Each signal is `Default`, `Ignore`, or `Handle`, the
  options of `os:set_signal/2`. Every disposition starts as `Default`.
  `Handle` passes the signal to the owner's `deliver` callback; a BEAM VM sends
  `{notify, Signal}` to `erl_signal_server` from it, as OTP's
  `signal_notify_requested` does (`erts/emulator/sys/unix/sys.c`).
- **Traps.** `OsSignalOwner::trap` lets Rust code observe a signal. The
  observer receives the signal and the disposition in force. A trapped signal
  is always caught, so an observer that sees `Default` acts in place of the
  default action. The CLI uses traps for SIGINT and for `dreamvm daemon`'s
  operator signals.
- **Thread scopes.** A VM binds `OsSignalOwner::scope()` to the threads that
  run its code (`bind_thread_scope` on scheduler start and stop,
  `with_thread_scope` around a single-threaded drive). `set_signal` acts for
  the owner bound to the calling thread and fails with `SetError::NotOwner`
  on a thread whose VM does not own the signals. `os:set_signal/2` answers
  `ok` there and changes nothing, since OTP never raises for a valid signal on
  Unix; that VM receives no signals.
- **Dispatch.** One `dream-os-signals` thread receives signals through
  `signal-hook`'s iterator and runs the delivery callback and observers. A
  callback must not block: it queues work and returns.

## Unix implementation

A managed signal carries two `signal-hook` actions installed the first time
it leaves the default: the iterator action that wakes the dispatcher, and a
conditional default action whose flag says whether the signal should take its
default action now. Neither is unregistered; a disposition change flips the
flag. Consequences:

- A signal the crate never manages keeps the disposition the process
  inherited.
- `Default` runs the default action from the handler: termination and
  core-dump signals re-raise with `SIG_DFL` restored, stop signals stop the
  process, and signals whose default is to be ignored are dropped.
- `Ignore` is a caught signal that is dropped, not `SIG_IGN`. Programs the VM
  starts afterwards do not inherit it, and a `SIGCHLD` set to `ignore` does
  not make the kernel reap children automatically, so `std::process` waits
  keep working.
- `SIGSTOP` cannot be caught. Any disposition is accepted and recorded, as
  `sigaction`'s refusal is ignored by OTP's `sys_signal`; it cannot be
  trapped.

`os:set_signal/2` accepts the names OTP's `signalterm_to_signum` knows:
`sighup`, `sigquit`, `sigabrt`, `sigalrm`, `sigterm`, `sigusr1`, `sigusr2`,
`sigchld`, `sigstop`, `sigtstp`, `sigcont`, `sigwinch`, and `siginfo` where
the system defines SIGINFO. `sigint` is reserved for the break handler.

## Non-Unix

Claims succeed so ownership stays uniform, but every disposition and trap
fails with `SetError::Unsupported`, and `os:set_signal/2` raises `badarg`, as
OTP's Windows `erts_set_signal` does.

## Out of scope

- The ERTS break handler and its menu. It consumes SIGINT through a trap.
- Signals that report faults (`SIGSEGV`, `SIGBUS`, `SIGFPE`, `SIGILL`) and
  `SIGPIPE`, which Rust's runtime already ignores.

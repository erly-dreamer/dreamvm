# Security policy

## Report a vulnerability privately

If you think you've found a vulnerability in DREAM, use the repository's
[private vulnerability report form](https://github.com/erly-dreamer/dreamvm/security/advisories/new).
That opens a conversation with the maintainers through GitHub Security
Advisories. Keep the details in that conversation while the report is under
review.

Please include what another person needs to understand the impact and
reproduce the behavior. A short report is enough to get started.

- Give the DREAM version and affected crate or command.
- Describe what the caller could do and which boundary you expected to
  contain it.
- Include the smallest example you can share, along with any feature flags,
  sandbox policy, or operating system details the result depends on.

Remove credentials, cluster cookies, private keys, and customer data from
any configuration or logs you attach.

## Supported versions

The `0.1.x` release series receives security fixes. Include the patch version
in your report so maintainers can test the same release.

## Where the trust boundary lies

DREAM uses safe Rust by default. Within the host process, `ScriptSandbox`
restricts individual BEAM calls and `VmIsolate` can run several BEAM processes
under one isolate policy. A restricted policy limits what bytecode can access
and sets budgets for execution, memory, and atoms.

Native Rust and C code linked into the host shares its address space and OS
permissions. Hostile native code requires a separate process with
OS-enforced restrictions. The [trust and isolation guide](docs/concepts/trust-and-isolation.md)
describes which controls apply to each boundary.

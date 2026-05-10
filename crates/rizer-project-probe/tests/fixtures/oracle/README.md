# Oracle files

These files contain verbatim tool output captured against the fixture projects
in `projects/` using the toolchain versions pinned in `mise.toml`.

To regenerate:

```
cargo xtask gen-project-probe-oracle
```

Each file has a leading comment block recording the tool version, capture date,
and the `xtask` command to regenerate. The body is verbatim stdout from the
tool (ANSI stripped for rebar3; `\x{NNNN}` Latin-1 escapes preserved for rebar3
as that is the canonical runtime output in Erlang Latin-1 locale mode).

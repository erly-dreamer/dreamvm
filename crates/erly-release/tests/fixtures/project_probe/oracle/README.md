# Oracle files

These files contain verbatim tool output captured against the fixture projects
in `projects/` using the toolchain versions pinned in `mise.toml` at capture
time. They are committed static captures: no automatic regeneration command
exists in this tree. A re-capture means running the corresponding tool
(`mix deps.tree`, `rebar3 tree`, `gleam deps`) inside the fixture project and
recording its verbatim stdout below the header comment.

Each file has a leading comment block recording the tool version and capture
date. The body is verbatim stdout from the
tool (ANSI stripped for rebar3; `\x{NNNN}` Latin-1 escapes preserved for rebar3
as that is the canonical runtime output in Erlang Latin-1 locale mode).

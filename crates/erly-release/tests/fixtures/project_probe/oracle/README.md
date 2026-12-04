# Oracle files

These files contain verbatim tool output captured against the fixture projects
in `projects/` using the toolchain versions pinned in `mise.toml` at capture
time. They are committed static captures: no automatic regeneration command
exists in this tree. A re-capture means running the capture command below
inside the fixture project and recording its verbatim stdout below the header
comment.

- `mix_demo.deps_tree.txt` -- `mix deps.tree --format=plain`
- `rebar3_demo.tree.txt` -- `rebar3 tree`
- `gleam_demo.deps_tree.txt` -- `gleam deps tree`
- `gleam_demo.deps_list.txt` -- `gleam deps list`

Each file has a leading comment block recording the tool version and capture
date. The body is verbatim stdout: the rebar3 capture retains raw ANSI escape
sequences and literal `\x{NNNN}` Latin-1 escape sequences (both appear on the
first body lines of `rebar3_demo.tree.txt`); the parser strips the ANSI
sequences and decodes the Latin-1 escapes when it reads the capture.

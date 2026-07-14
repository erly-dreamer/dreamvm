# erly documentation

Internal design, stewardship, and process docs. The public-facing
documentation for each crate lives in its rustdoc (the `//!` and `///`
comments in `src/`).

For project overview, quick start, and positioning, see the top-level
`README.md`. For dev setup, gates, and commit conventions, see
`CONTRIBUTING.md`.

## Layout

- `decisions/`: Architecture Decision Records. Dated, superseded by
  replacement, never silently rewritten.
- `design/`: Living design docs. Ecosystem overview, architecture,
  roadmap, concurrency direction.
- `stewardship/`: Project disciplines and non-goals. The authority on
  what work the project accepts and declines.
- `crates/`: Per-crate scope docs. Internal design contracts that
  declare scope, out-of-scope items, performance budget, and test
  strategy for each crate.
- `process/`: Working loop, rolling plan, and backlog. These drive
  agent sessions; human contributors should start with
  `CONTRIBUTING.md` instead.
- `by-design.md`: Specific "why isn't this X?" callouts.
- `upstream-footguns.md`: Inward-facing OTP and ecosystem footgun
  audit checklist.
- `upstream-issues.md`: Outward-facing list of findings worth filing
  upstream.

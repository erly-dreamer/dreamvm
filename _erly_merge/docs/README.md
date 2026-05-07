# rizer documentation

Navigation guide for the design, stewardship, and decision docs.

## Where to start

- Making progress on rizer right now: `process/loop.md` ->
  `process/plan.md`. Hot path; read every session.
- New to the project: `stewardship/README.md` ->
  `design/00-overview.md` -> `design/02-roadmap.md`.
- Looking for what's next strategically: `design/02-roadmap.md`.
- Thinking about whether a proposed crate earns its place:
  `design/03-axes-of-growth.md`.
- Looking for a specific design choice: `decisions/README.md`.
- Touching a specific crate: `crates/<name>.md`.
- Hit a "why isn't this X?" question: `by-design.md`.

## Layout

- `process/` -- working loop and rolling plan. The hot path read
  every session.
- `stewardship/` -- goals, non-goals, trust model, what we decline.
- `decisions/` -- ADRs. Dated and superseded by replacement files,
  never silently rewritten.
- `design/` -- living design docs. Updated when reality moves.
- `crates/` -- per-crate scope docs. Each declares what the crate
  covers, what it doesn't, what "done v0.1" looks like, and the
  performance budget.
- `by-design.md` -- specific "someone might ask about this exact
  thing" callouts.

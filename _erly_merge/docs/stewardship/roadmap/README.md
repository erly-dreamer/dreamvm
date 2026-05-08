# Roadmap

Direction items that are stated goals or considered directions
but not currently scheduled work. Each file captures the rough
shape, the use case it could address, open design questions,
and observations from the current codebase that may become
relevant when the work is taken up.

Observations that connect to a roadmap item, from any source
(design discussions, refactors, exploration, review passes),
get appended to that item's "Observations" section rather than
tracked as standalone work.

This is distinct from `docs/design/02-roadmap.md`, which is the
sequence in which crates land. The items here are *considered
directions* that may or may not become scheduled crate work.

## Items

- `shared-service-mode.md` -- Running rizer-based tools as a
  shared service or CI sandbox consuming BEAMs from less-
  trusted sources. Pairs with `../trust-model.md`; the items
  deferred today (tighter caps, message size limits, sandbox-
  friendly resource bounds, capability-style file access)
  become relevant if the direction is taken up.

(More items appear here as directions get articulated.)

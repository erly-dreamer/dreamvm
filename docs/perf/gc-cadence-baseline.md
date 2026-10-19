# GC cadence baseline: 19 BIF families against OTP

Each family runs its operation in a fresh process after a forced
`erlang:garbage_collect()`, for the iteration count in the probe, and records
`statistics(garbage_collection)` collections plus the final `heap_size` words.
OTP is the pinned 29.0.5 BEAM. "before" is DREAM before the young-heap
growth and in-place append cadence commits; "after" is DREAM with them.
Cells are `collections / heap_size`.

| family | OTP | DREAM before | DREAM after |
|---|---|---|---|
| seq300 | 30 / 1598 | 54 / 987 | 54 / 987 |
| duplicate300 | 55 / 1598 | 3 / 2586 | 54 / 987 |
| reverse1000 | 9 / 6772 | 9 / 6772 | 9 / 6772 |
| append1000 | 9 / 6772 | 13 / 6772 | 13 / 6772 |
| map_from_list100 | 23 / 1598 | 25 / 610 | 34 / 610 |
| maps_to_list100 | 7 / 987 | 11 / 2586 | 11 / 2586 |
| maps_keys100 | 2 / 610 | 7 / 987 | 7 / 987 |
| bin_to_list2000 | 5 / 10958 | 25 / 4185 | 25 / 4185 |
| list_to_bin1000 | 0 / 4185 | 0 / 2586 | 0 / 2586 |
| t2b100 | 2 / 987 | 1 / 233 | 1 / 233 |
| b2t100 | 4 / 2586 | 4 / 2586 | 4 / 2586 |
| tuple_to_list100 | 5 / 987 | 0 / 233 | 0 / 233 |
| list_to_tuple100 | 3 / 233 | 0 / 233 | 0 / 233 |
| int_to_list | 1 / 610 | 0 / 233 | 0 / 233 |
| split_binary | 2 / 987 | 0 / 233 | 0 / 233 |
| lists_map100 | 14 / 987 | 50 / 233 | 50 / 233 |
| sort1000 | 5 / 6772 | 4 / 17731 | 5 / 10958 |
| atom_to_list | 1 / 376 | 0 / 233 | 0 / 233 |
| string_concat | 26 / 1598 | 6 / 6772 | 53 / 610 |

## Reading the table

- A BIF that builds its whole result in one commit allocates past the young
  cap and collects after the fact; OTP builds in reduction-bounded chunks and
  collects between them. The families with a large gap that remains after the
  cadence work (`seq300`, `lists_map100`, `string_concat`, `map_from_list100`,
  `bin_to_list2000`, `maps_to_list100`, `maps_keys100`) are the candidates for
  inline prefixes and chunked builds.
- Families that collect less often than OTP (`list_to_bin1000`,
  `tuple_to_list100`, `list_to_tuple100`, `t2b100`, `split_binary`,
  `atom_to_list`, `int_to_list`) allocate off-heap or fit the initial heap;
  they are not a cadence defect.
- `heap_size` is the peak young block, so it moves with every table step of
  the sizing rule; equal collection counts with a larger heap point at the
  growth rule, a larger count with a smaller heap at an overshoot.

## GC trace sequences

`erlang:trace(Pid, true, [garbage_collection])` events (kind, `heap_block_size`,
`old_heap_block_size`) for the `cons`, `keep` and `mixed` scripts in the probe
are the second measurement. After the old-heap allocation rule matches
`erl_gc.c:1432` (an old heap exists whenever a minor sees mature data, sized
`next_heap_size(size_before, 1)`), the `cons` and `mixed` sequences agree with
OTP for 40 events. `keep` diverges at the second collection: DREAM's young
usage is 7 to 10 words above OTP's for the same program, which tips
`next_heap_size` over the 233-word class (376 against 233). That is a
representation offset, not a sizing-rule difference.

## Next step

Find where DREAM's live young words exceed OTP's for the same program: at the
second collection of `keep`, 231 words against 224 (and 220 against 210 after
the sweep). Suspects are the spawn closure and escript environment copied
into the new process, and the stack frame reserve counted into young
occupancy. Until that offset is closed, live-heavy traces cannot match OTP
word for word, and adding OTP's `S_RESERVED` term to major sizing
(`erl_gc.c:1844-1858`) would move them further away. Inline prefixes and
chunked builds for the families that still overshoot the table above follow
after that.

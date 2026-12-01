# Focus view detail bar and `changed_files` — manual walkthrough

Verifies [`docs/superpowers/specs/2026-12-01-focus-view-detail-bar-design.md`](../superpowers/specs/2026-12-01-focus-view-detail-bar-design.md).

## Setup

A repo with a base branch set and a workspace whose branch changes at
least two files, one of them deleted. Launch `target/debug/wsx`.

## Steps

1. Select the repo header and press `f`. The full detail bar shows under
   the rows (header, containers, reply row). The side panel is closed.
2. Press `c`. The side panel opens on Next. Press `c` again to close it.
3. Press `b` and add `changed_files` to a container through the layout
   editor. FILES lists the branch's files with `+N −M` counts and a
   total line.
4. Press `Tab`. FILES takes focus, its title shows the `diff` / `edit`
   hints, and the first file is highlighted. `j` / `k` move the highlight.
5. Press `enter`. The diff viewer opens on the highlighted file, with the
   minimap. Press `]`, then `esc`. The highlight is on the next file.
6. Highlight the deleted file and press `o`. An error says it's deleted
   on this branch. Highlight another file and press `o`. It opens in the
   editor.
7. Shrink the terminal until the bar won't fit. Only the reply row stays,
   and `Tab` goes straight to it.
8. Leave with `esc`, re-enter with `f`. The side panel is closed again.

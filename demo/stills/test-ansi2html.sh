#!/usr/bin/env bash
# ansi2html pads short rows with the default background: tmux capture-pane
# trims only default-bg trailing cells, so a bg left open at the end of one
# row must not paint the trimmed cells of the next (the grey band under the
# header bar).
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
python3 - "$HERE" <<'PY'
import sys
sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1])
from ansi2html import convert
row0 = "\x1b[48;2;108;108;108m counts"   # bg still open at end of row
out = convert(row0 + "\n" + "" + "\n" + "\x1b[49mnext", 12).split("\n")
assert "#6c6c6c" in out[0], "row 0 keeps its own background"
assert "#6c6c6c" not in out[1], f"empty row inherited the bg: {out[1]!r}"
assert "#6c6c6c" not in out[0].rsplit("counts", 1)[1], "row 0 padding painted with the bg"
# a row ratatui filled to the edge (selection bar) is untouched
sel = convert("\x1b[48;2;68;68;68m" + "x" * 12, 12).split("\n")[0]
assert "#444444" in sel
print("PASS")
PY

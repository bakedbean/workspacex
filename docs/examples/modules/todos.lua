-- TODO and FIXME comments in the worktree, counted per file.
-- Copy to ~/.config/wsx/modules/todos.lua and add "todos" to a container.
return {
  title = "TODOS",
  description = "TODO and FIXME comments in the worktree, per file",
  interval = 15,

  render = function(ctx, width)
    local r = wsx.exec({ "git", "grep", "-c", "-E", "TODO|FIXME" })
    local rows = {}
    for file, count in r.stdout:gmatch("([^\n]+):(%d+)\n") do
      rows[#rows + 1] = { file = file, count = tonumber(count) }
    end
    if #rows == 0 then
      return { { { "none", "ok" } } }
    end
    table.sort(rows, function(a, b) return a.count > b.count end)

    local lines = {}
    for i, row in ipairs(rows) do
      if i > 8 then
        lines[#lines + 1] = { { "+" .. (#rows - 8) .. " more files", "dim" } }
        break
      end
      local n = tostring(row.count)
      local room = width - #n - 2
      local file = row.file
      if #file > room then file = "…" .. file:sub(-(room - 1)) end
      lines[#lines + 1] = { { n, "warn" }, "  ", { file, "path" } }
    end
    return lines
  end,
}

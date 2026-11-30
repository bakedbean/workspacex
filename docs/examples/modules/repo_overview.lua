-- A repo header module: the main checkout's branch and state, then the
-- repo's workspaces with their status and PR.
-- Copy to ~/.config/wsx/modules/repo_overview.lua, select a repo header,
-- press `b`, and add "repo_overview" to a container.
local status_style = {
  question = "question",
  stalled = "stalled",
  waiting = "waiting",
  thinking = "thinking",
  complete = "complete",
  idle = "idle",
}

local function fit(s, width)
  if #s <= width then
    return s
  end
  return s:sub(1, math.max(width - 1, 0)) .. "…"
end

return {
  title = "REPO",
  description = "The main checkout's branch and state, and the repo's workspaces",
  scope = "repo",
  interval = 10,

  render = function(ctx, width)
    local lines = {}
    -- In a repo header's bar, wsx.exec runs in the repo's checkout.
    local r = wsx.exec({ "git", "status", "--short", "--branch" })
    if r.code == 0 then
      local branch = r.stdout:match("^## ([^\n]*)") or "?"
      local changed = 0
      for _ in r.stdout:gmatch("\n[^\n]") do
        changed = changed + 1
      end
      local state = changed == 0 and { "clean", "ok" } or { changed .. " changed", "warn" }
      table.insert(lines, { { fit(branch, width), "path" } })
      table.insert(lines, { state })
    else
      table.insert(lines, { { "not a git checkout", "err" } })
    end
    table.insert(lines, "")

    if #ctx.workspaces == 0 then
      table.insert(lines, { { "no workspaces", "dim" } })
      return lines
    end
    for _, w in ipairs(ctx.workspaces) do
      local pr = w.pr and w.pr.number and ("  #" .. w.pr.number .. " " .. (w.pr.state or "")) or ""
      table.insert(lines, {
        id = w.name,
        { "● ", status_style[w.status] or "dim" },
        fit(w.name, math.max(width - 2 - #pr, 4)),
        { pr, "dim" },
      })
    end
    return lines
  end,
}

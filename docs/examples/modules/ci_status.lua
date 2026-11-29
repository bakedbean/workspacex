-- The latest GitHub Actions runs for the workspace's branch, via `gh`.
-- Copy to ~/.config/wsx/modules/ci_status.lua and add "ci_status" to a container.
local icons = {
  success = { "✓", "ok" },
  failure = { "✗", "err" },
  cancelled = { "⊘", "dim" },
}

return {
  title = "CI",
  description = "Latest GitHub Actions runs for this branch",
  interval = 30,

  render = function(ctx, width)
    local r = wsx.exec({
      "gh", "run", "list",
      "--branch", ctx.workspace.branch,
      "--limit", "3",
      "--json", "status,conclusion,workflowName",
      "--template",
      '{{range .}}{{.status}}\t{{.conclusion}}\t{{.workflowName}}{{"\\n"}}{{end}}',
    }, { timeout = 15 })
    if r.code ~= 0 then
      return { { { (r.stderr:match("[^\n]+") or "gh failed"), "err" } } }
    end

    local lines = {}
    for status, conclusion, name in r.stdout:gmatch("([^\t\n]*)\t([^\t\n]*)\t([^\n]*)\n") do
      local icon = icons[conclusion] or { "●", "thinking" }
      if status ~= "completed" then icon = { "●", "thinking" } end
      lines[#lines + 1] = { icon, " ", name }
    end
    if #lines == 0 then
      return { { { "no runs for " .. ctx.workspace.branch, "dim" } } }
    end
    return lines
  end,
}

-- The repo's open pull requests that nobody has reviewed yet, via `gh`:
-- number, title, author and how long ago each was opened, oldest first.
-- Drafts are left out. Tab to the module, pick one with j/k, and press
-- Enter to open the PR's workspace: the one whose branch the PR is from, or
-- the `pr-<number>` one an earlier Enter created. With neither, Enter creates
-- `pr-<number>`, tagged "review", whose agent gets the PR's description and
-- changed files as its first prompt. `o` opens the PR in the browser.
-- Matching is a heuristic: a workspace counts once wsx has seen its PR, and
-- any `pr-<number>` workspace counts whatever its branch.
--
-- Copy to ~/.config/wsx/modules/unreviewed_prs.lua and add "unreviewed_prs"
-- to a container, in a workspace's bar or a repo header's bar. Needs `gh`,
-- signed in (`gh auth login`).

local EVERY = 60 -- seconds between fetches
local SHOWN = 50 -- pull requests listed

-- `review:none` matches PRs without any submitted review; requested
-- reviewers who haven't responded yet don't count as a review.
local SEARCH = "review:none draft:false sort:created-asc"
local ROWS = [[
  .[]
  | [.number, (.title | gsub("[\t\n\r]+"; " ")), (.author.login | ltrimstr("app/")),
     ((now - (.createdAt | fromdateiso8601)) | floor)]
  | @tsv
]]

-- The new workspace's prompt: the PR's details, description and files.
local PROMPT = [[
  "Review GitHub pull request #\(.number): \(.title)\n\n"
  + "Author: \(.author.login | ltrimstr("app/"))\n"
  + "Branch: \(.headRefName) → \(.baseRefName)\n"
  + "URL: \(.url)\n"
  + "Size: +\(.additions) −\(.deletions) in \(.files | length) files\n\n"
  + (if (.body // "") != "" then "Description:\n\n\(.body[:4000])\n\n" else "" end)
  + "Changed files:\n"
  + ([.files[:100][] | "  \(.path) (+\(.additions) −\(.deletions))"] | join("\n"))
  + "\n\nCheck it out with `gh pr checkout \(.number)`; `gh pr diff \(.number)` shows the diff."
]]

-- Repo path -> { at, fetched, prs, err }: `at` is the last attempt,
-- `fetched` when `prs` (and their ages) came in. Keyed by repo so the module can sit in
-- several repos' bars without showing one repo's PRs in another's.
local cache = {}

local function slug(num) return "pr-" .. num end

-- The workspace that has PR `num`: the one whose branch it's from, else the
-- one Enter created for it.
local function workspace_for(ctx, num)
  local named
  for _, w in ipairs(ctx.workspaces or {}) do
    if w.pr and tostring(w.pr.number) == num then return w.name end
    if w.name == slug(num) then named = w.name end
  end
  return named
end

local function fetch()
  local ok, r = pcall(wsx.exec, {
    "gh", "pr", "list",
    "--state", "open",
    "--search", SEARCH,
    "--limit", tostring(SHOWN),
    "--json", "number,title,author,createdAt",
    "--jq", ROWS,
  }, { timeout = 20 })
  if not ok then return nil, "couldn't run gh (is it installed?)" end
  if r.timed_out then return nil, "gh didn't answer in time" end
  if r.code ~= 0 then return nil, (r.stderr:match("[^\n]+") or "gh failed") end
  local prs = {}
  for line in r.stdout:gmatch("[^\n]+") do
    local num, title, author, age = line:match("^(%d+)\t([^\t]*)\t([^\t]*)\t(%-?%d+)$")
    if num then
      prs[#prs + 1] = { num = num, title = title, author = author, age = tonumber(age) }
    end
  end
  return prs
end

local function len(text) return utf8.len(text) or #text end

local function fit(text, room)
  if room < 1 then return "" end
  if len(text) <= room then return text end
  if room == 1 then return "…" end
  return text:sub(1, (utf8.offset(text, room) or room) - 1) .. "…"
end

-- A compact age: "45s", "12m", "3h", "9d", "5w".
local function ago(secs)
  secs = math.max(0, secs)
  if secs < 60 then return secs .. "s" end
  if secs < 3600 then return secs // 60 .. "m" end
  if secs < 86400 then return secs // 3600 .. "h" end
  if secs < 86400 * 28 then return secs // 86400 .. "d" end
  return secs // (86400 * 7) .. "w"
end

-- Opened over a day ago reads as waiting, over a week as overdue.
local function age_style(secs)
  if secs >= 86400 * 7 then return "err" end
  if secs >= 86400 then return "warn" end
  return "dim"
end

return {
  title = "UNREVIEWED PRS",
  description = "Open pull requests with no review yet; Enter opens or starts a workspace",
  scope = "both",
  interval = EVERY,

  render = function(ctx, width)
    local key = ctx.repo and ctx.repo.path or ""
    local c = cache[key]
    if not c or os.time() - c.at >= EVERY then
      local now = os.time()
      local prs, err = fetch()
      -- On a failed fetch, keep showing the last list under the error.
      c = {
        at = now,
        fetched = prs and now or (c and c.fetched) or now,
        prs = prs or (c and c.prs) or {},
        err = err,
      }
      cache[key] = c
    end

    local lines = {}
    if c.err then lines[#lines + 1] = { { fit(c.err, width), "err" } } end
    -- Ages count from the fetch, so add the time since then.
    local since = os.time() - c.fetched
    for _, pr in ipairs(c.prs) do
      local num = "#" .. pr.num .. " "
      local age = pr.age + since
      local meta = "  " .. pr.author .. " · " .. ago(age)
      local room = width - len(num) - len(meta)
      if room < 8 then
        -- Too narrow for everything: drop the author before the title.
        meta = "  " .. ago(age)
        room = width - len(num) - len(meta)
      end
      local title = fit(pr.title, math.max(room, 0))
      local pad = string.rep(" ", math.max(room - len(title), 0))
      local author_end = #meta - #ago(age)
      lines[#lines + 1] = {
        id = pr.num,
        { num, "code" },
        title .. pad,
        { meta:sub(1, author_end), "path" },
        { meta:sub(author_end + 1), age_style(age) },
      }
    end
    if #c.prs == 0 and not c.err then
      lines[#lines + 1] = { { fit("no unreviewed pull requests", width), "ok" } }
    end
    return lines
  end,

  actions = {
    enter = {
      label = "workspace",
      run = function(ctx, id)
        local existing = workspace_for(ctx, id)
        if existing then
          wsx.open_workspace({ name = existing })
          return
        end
        local r = wsx.exec({ "gh", "pr", "view", id, "--json",
          "number,title,author,url,body,headRefName,baseRefName,files,additions,deletions",
          "--jq", PROMPT }, { timeout = 20 })
        local prompt = r.code == 0 and not r.timed_out and r.stdout or nil
        if not prompt or prompt == "" then
          -- Fall back to what the list knows.
          local pr
          local c = cache[ctx.repo and ctx.repo.path or ""]
          for _, p in ipairs(c and c.prs or {}) do
            if p.num == id then pr = p end
          end
          prompt = "Review GitHub pull request #" .. id
            .. (pr and (": " .. pr.title .. " (by " .. pr.author .. ")") or "")
            .. ".\n\n(Its details couldn't be fetched: "
            .. (r.stderr:match("[^\n]+") or "gh failed")
            .. ". Run `gh pr view " .. id .. "` and `gh pr diff " .. id .. "`.)"
        end
        wsx.create_workspace({ name = slug(id), tags = { "review" }, prompt = prompt })
      end,
    },
    o = {
      label = "open",
      run = function(ctx, id)
        local r = wsx.exec({ "gh", "pr", "view", id, "--web" }, { timeout = 15 })
        if r.code ~= 0 or r.timed_out then
          error(r.stderr:match("[^\n]+") or "gh couldn't open #" .. id)
        end
      end,
    },
  },
}

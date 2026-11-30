-- The repo's open pull requests that nobody has reviewed yet, via `gh`:
-- number, title, author and how long ago each was opened, oldest first.
-- Drafts are left out. Tab to the module, pick one with j/k, and press `o`
-- to open it in the browser.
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

-- Repo path -> { at, prs, err }. Keyed by repo so the module can sit in
-- several repos' bars without showing one repo's PRs in another's.
local cache = {}

local function fetch()
  local r = wsx.exec({
    "gh", "pr", "list",
    "--state", "open",
    "--search", SEARCH,
    "--limit", tostring(SHOWN),
    "--json", "number,title,author,createdAt",
    "--jq", ROWS,
  }, { timeout = 20 })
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
  description = "Open pull requests with no review yet; o opens one",
  scope = "both",
  interval = EVERY,

  render = function(ctx, width)
    local key = ctx.repo and ctx.repo.path or ""
    local c = cache[key]
    if not c or os.time() - c.at >= EVERY then
      local prs, err = fetch()
      -- On a failed fetch, keep showing the last list under the error.
      c = { at = os.time(), prs = prs or (c and c.prs) or {}, err = err }
      cache[key] = c
    end

    local lines = {}
    if c.err then lines[#lines + 1] = { { fit(c.err, width), "err" } } end
    -- Ages count from the fetch, so add the time since then.
    local since = os.time() - c.at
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
    o = {
      label = "open",
      run = function(ctx, id)
        local r = wsx.exec({ "gh", "pr", "view", id, "--web" }, { timeout = 15 })
        if r.code ~= 0 then error(r.stderr:match("[^\n]+") or "gh couldn't open #" .. id) end
      end,
    },
  },
}

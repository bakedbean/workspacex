-- Open helpdesk tickets from the ElloCharlie API. Tab to the module,
-- pick a ticket with j/k, and press Enter to start a workspace tagged
-- "support" whose agent gets the ticket as its first prompt; `o` opens
-- the ticket in the browser.
--
-- Copy to ~/.config/wsx/modules/support_tickets.lua, add "support_tickets"
-- to a container, and put an API key with the `tickets:read` scope
-- (Settings > API Keys) in a header file only you can read, so it never
-- shows up in `ps`:
--
--   printf 'Authorization: Bearer <key>\n' > ~/.config/wsx/ellocharlie-header
--   chmod 600 ~/.config/wsx/ellocharlie-header
--
-- Needs `curl` and `jq`. Shows tickets that aren't closed or archived,
-- with status names looked up from /ticket-statuses.

local API = "https://app.ellocharlie.com/api/v1"
-- Where a ticket opens in the browser; adjust if your links differ.
local APP = "https://app.ellocharlie.com"
local HEADER = (os.getenv("HOME") or "") .. "/.config/wsx/ellocharlie-header"
local EVERY = 120 -- seconds between fetches (the API allows 100 a minute)

-- Open tickets only: ElloCharlie marks a closed ticket with `closedAt`.
local TICKETS = [[
  .data[]
  | select(.closedAt == null and (.isArchived | not))
  | [
      .id,
      (.ticketNumber // .id | tostring),
      (.statusId // ""),
      (.priority | if type == "object" then (.name // .label // "")
                   elif . == null then "" else tostring end),
      (.title // "(untitled)"),
      ((.description // "") | gsub("[\t\n\r]+"; " "))
    ]
  | @tsv
]]
local STATUSES = [[ (.data // .) | .[] | [.id, (.name // .label // .title // .id)] | @tsv ]]
local SHOWN = 20 -- tickets listed

local tickets, by_id, fetched_at, err = {}, {}, 0, nil
local status_names, statuses_at = {}, -math.huge

-- GET `path` and run `filter` over it; returns jq's output or nil and an
-- error. Not `curl | jq`: without pipefail a failed curl would look like
-- an empty result.
local function get(path, filter)
  local script = 'out=$(curl -sSf -H @"$1" "$2") || exit $?; printf "%s" "$out" | jq -r "$3"'
  local r = wsx.exec({ "sh", "-c", script, "sh", HEADER, API .. path, filter }, { timeout = 15 })
  if r.timed_out then return nil, "ElloCharlie didn't answer in time" end
  if r.code ~= 0 then
    return nil, (r.stderr:match("[^\n]+") or "fetch failed (is the header file set up?)")
  end
  return r.stdout
end

-- Status names change rarely: refetch them hourly.
local function refresh_statuses()
  if os.time() - statuses_at < 3600 then return end
  local out = get("/ticket-statuses", STATUSES)
  if not out then return end -- keep the old names; ids show as "?"
  statuses_at = os.time()
  status_names = {}
  for id, name in out:gmatch("([^\t\n]*)\t([^\n]*)") do
    status_names[id] = name
  end
end

local function fetch()
  refresh_statuses()
  local out, e = get("/tickets?limit=100", TICKETS)
  if not out then return nil, e end
  local list, index = {}, {}
  for line in out:gmatch("[^\n]+") do
    local id, num, status, prio, title, body = line:match(
      "^([^\t]*)\t([^\t]*)\t([^\t]*)\t([^\t]*)\t([^\t]*)\t?(.*)$")
    if id and id ~= "" and #list < SHOWN then
      local t = {
        id = id, num = num, prio = prio, title = title, body = body,
        status = status_names[status] or "?",
      }
      list[#list + 1] = t
      index[id] = t
    end
  end
  return list, index
end

local function fit(text, room)
  if room < 2 then return "" end
  if (utf8.len(text) or #text) <= room then return text end
  return text:sub(1, (utf8.offset(text, room) or room) - 1) .. "…"
end

local prio_style = { urgent = "err bold", high = "warn", low = "dim" }

return {
  title = "SUPPORT",
  description = "Open ElloCharlie tickets; Enter starts a support workspace",
  interval = EVERY,

  render = function(ctx, width)
    if os.time() - fetched_at >= EVERY then
      fetched_at = os.time()
      local list, index = fetch()
      if list then
        tickets, by_id, err = list, index, nil
      else
        err = index
      end
    end

    local lines = {}
    if err then lines[#lines + 1] = { { fit(err, width), "err" } } end
    for _, t in ipairs(tickets) do
      local head = "#" .. t.num .. " " .. t.status .. " "
      lines[#lines + 1] = {
        id = t.id,
        { "#" .. t.num, "code" }, " ",
        { t.status, prio_style[t.prio:lower()] or "thinking" }, " ",
        fit(t.title, width - (utf8.len(head) or #head)),
      }
    end
    if #lines == 0 then lines[1] = { { "no open tickets", "ok" } } end
    return lines
  end,

  actions = {
    enter = {
      label = "start workspace",
      run = function(ctx, id)
        local t = by_id[id]
        if not t then error("ticket " .. id .. " is gone; wait for the next refresh") end
        local slug = ("cs-" .. t.num):lower():gsub("[^%w%-]", "-")
        local prompt = "Investigate ElloCharlie support ticket #" .. t.num .. ": " .. t.title
        if t.body ~= "" then prompt = prompt .. "\n\n" .. t.body end
        prompt = prompt .. "\n\nTicket: " .. APP .. "/tickets/" .. t.id
        wsx.create_workspace({ name = slug, tags = { "support" }, prompt = prompt })
      end,
    },
    o = {
      label = "open",
      run = function(ctx, id)
        wsx.exec({ "xdg-open", APP .. "/tickets/" .. id })
      end,
    },
  },
}

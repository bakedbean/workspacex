-- Open support conversations from the ElloCharlie API. Tab to the module,
-- pick a conversation with j/k, and press Enter to start a workspace tagged
-- "support" whose agent gets the conversation as its first prompt; `o`
-- opens it in the browser.
--
-- Copy to ~/.config/wsx/modules/support_tickets.lua, add "support_tickets"
-- to a container (in a workspace's bar or a repo header's bar; Enter creates
-- the workspace in that bar's repo), and put an API key with the
-- `conversations:read` and `users:read` scopes (Settings > API Keys) in a
-- header file only you can read, so it never shows up in `ps`:
--
--   (umask 077; printf 'Authorization: Bearer <key>\n' > ~/.config/wsx/ellocharlie-header)
--
-- Needs `curl` and `jq`. Shows open conversations that aren't snoozed,
-- spam or archived, most recently started first, under two headers that
-- always show with their counts: "My Conversations" (assigned to the API
-- key's user) and "Open Conversations" (all the rest). Each shows as three
-- wrapped lines with a blank line between conversations: number, company,
-- who started it, the comment count, when it started and who it's assigned
-- to; the first comment; and the last comment with who wrote it. A
-- conversation whose customer spoke last has its number highlighted.

local API = "https://app.ellocharlie.com/api/v1"
local APP = "https://app.ellocharlie.com"
local HEADER = (os.getenv("HOME") or "") .. "/.config/wsx/ellocharlie-header"
local EVERY = 120 -- seconds between fetches (the API allows 100 a minute)
local SHOWN = 20 -- conversations listed under "Open Conversations"; yours are all shown

local CONVERSATIONS = [[
  def time: sub("\\.[0-9]+"; "") | fromdateiso8601;
  .data
  | map(select((.isArchived | not) and (.isSpam | not)
               and (.snoozedUntil == null or (.snoozedUntil | time) < now)))
  | sort_by(.createdAt // "") | reverse
  | .[]
  | [
      .id,
      (.conversationNumber // .id),
      (.companyName // ""),
      (.visitorName // .visitorEmail // ""),
      (if (.lastVisitorMessageAt // "") > (.lastAgentMessageAt // "")
       then "waiting" else "" end),
      (.lastMessageAt // ""),
      (if .createdAt then (now - (.createdAt | time)) | floor else "" end),
      (.assignedToUserId // ""),
      (if .isAssignedToAi then "ai" else "" end),
      ((.emailSubject // .lastMessagePreview // "") | gsub("[\t\n\r]+"; " "))
    ]
  | @tsv
]]
-- One conversation's comments, summarized: count, who started it, the
-- first comment, and the last comment's author, sender type and text.
-- Comments are capped so a parallel job's line stays one atomic write.
local SUMMARY = [[
  def clean: gsub("\\s+"; " ") | ltrimstr(" ") | rtrimstr(" ") | .[0:600];
  [.data[] | select((.isInternalNote | not) and .deletedAt == null
                    and .senderType != "system" and (.message // "") != "")] as $m
  | if ($m | length) == 0 then empty else
      [$id, ($m | length),
       ($m[0].senderName // $m[0].senderType // ""), ($m[0].message | clean),
       ($m[-1].senderName // $m[-1].senderType // ""), ($m[-1].senderType // ""),
       ($m[-1].message | clean)]
      | @tsv
    end
]]
local USERS = [[ .data[] | [.userId, (.user.name // .user.email // "")] | @tsv ]]
local PARALLEL = 8 -- message fetches at once
local COMMENT_ROWS = 3 -- rows a wrapped comment may take before it's cut
-- The transcript for a new workspace's prompt, without internal notes.
local MESSAGES = [[
  [.data[] | select((.isInternalNote | not) and .deletedAt == null and (.message // "") != "")]
  | .[-100:][]
  | "\(.senderName // .senderType): \(.message)\n"
]]
local TRANSCRIPT_MAX = 8000 -- bytes kept from the end of a transcript

local mine, others, others_total, by_id, fetched_at, err = {}, {}, 0, {}, 0, nil
local details = {} -- id -> comment summary, kept while lastMessageAt holds
local pending, loaded = false, false
local opener -- "open" on macOS, "xdg-open" elsewhere; set on first use
local names = {} -- user id -> name, for assignees
local workspace -- the ElloCharlie workspace's address, from /me
local me -- the API key's user id, from /me

-- GET `path` and run `filter` over it; returns jq's output or nil and an
-- error. Not `curl | jq`: without pipefail a failed curl would look like
-- an empty result.
local function get(path, filter, timeout)
  local script = 'out=$(curl -sSf -H @"$1" "$2") || exit $?; printf "%s" "$out" | jq -r "$3"'
  local r = wsx.exec({ "sh", "-c", script, "sh", HEADER, API .. path, filter },
    { timeout = timeout or 15 })
  if r.timed_out then return nil, "ElloCharlie didn't answer in time" end
  if r.code ~= 0 then
    return nil, (r.stderr:match("[^\n]+") or "fetch failed (is the header file set up?)")
  end
  return r.stdout
end

-- Where a conversation opens in the browser, as the ElloCharlie app links
-- it. The path needs the workspace's address: the app redirects a bare
-- /helpdesk there and drops the query on the way.
-- Look up the workspace address and the key's user once. On failure both
-- stay nil and the next caller tries again.
local function whoami()
  if workspace and me then return end
  local out = get("/me", '[.data.workspace.slug // "", .data.user.id // ""] | @tsv')
  local line = out and out:match("[^\n]+")
  if not line then return end
  local slug, user = line:match("^([^\t]*)\t([^\t]*)$")
  if slug and slug ~= "" then workspace = slug end
  if user and user ~= "" then me = user end
end

local function link(id)
  whoami()
  if not workspace then return nil end
  return APP .. "/" .. workspace .. "/helpdesk?conversation=" .. id
end

-- Fetch the comment summaries of the conversations in `ids`, PARALLEL at
-- a time, into `details`. A conversation whose fetch fails is left out
-- and tried again on the next refresh.
-- Undo jq's @tsv escaping in one field: \\ becomes \, and an escaped tab
-- or line break becomes a space. One pass, so "\\n" stays a literal \n.
local TSV_ESCAPES = { ["\\"] = "\\", t = " ", n = " ", r = " " }
local function unescape(field)
  return (field:gsub("\\(.)", function(c) return TSV_ESCAPES[c] or "\\" .. c end))
end

-- Split one @tsv line into `n` unescaped fields, or nil if it has fewer.
local function fields(line, n)
  local out = {}
  for f in (line .. "\t"):gmatch("([^\t]*)\t") do out[#out + 1] = unescape(f) end
  if #out < n then return nil end
  return table.unpack(out, 1, n)
end

local function fetch_details(ids, stamps)
  if #ids == 0 then return end
  local inner = 'out=$(curl -sSf -H @"$1" "$2/conversations/$4/messages") || exit 0; '
    .. 'printf "%s" "$out" | jq -r --arg id "$4" "$3"'
  local outer = 'inner=$1 h=$2 api=$3 f=$4; shift 4; '
    .. 'printf "%s\\n" "$@" | xargs -P ' .. PARALLEL .. ' -n 1 sh -c "$inner" sh "$h" "$api" "$f"'
  local argv = { "sh", "-c", outer, "sh", inner, HEADER, API, SUMMARY }
  for _, id in ipairs(ids) do argv[#argv + 1] = id end
  local ok, r = pcall(wsx.exec, argv, { timeout = 30 })
  if not ok or r.timed_out and r.stdout == "" then return end
  for line in r.stdout:gmatch("[^\n]+") do
    local id, count, starter, first, last_who, last_type, last = fields(line, 7)
    if id and stamps[id] then
      details[id] = {
        stamp = stamps[id], count = tonumber(count) or 0, starter = starter, first = first,
        last_who = last_who, last_visitor = last_type == "visitor", last = last,
      }
    end
  end
end

-- Reload the workspace's user names. Called only when a conversation is
-- assigned to someone not in `names`, so a new teammate shows up on the
-- next refresh. An assignee /users doesn't list is stored as false, so it
-- doesn't trigger a reload every refresh. On failure the old names stay.
local function fetch_names(assignees)
  local out = get("/users", USERS)
  if not out then return end
  local fresh = {}
  for line in out:gmatch("[^\n]+") do
    local id, name = fields(line, 2)
    if id and id ~= "" and name ~= "" then fresh[id] = name end
  end
  for _, id in ipairs(assignees) do
    if fresh[id] == nil then fresh[id] = false end
  end
  names = fresh
end

local function fetch()
  local out, e = get("/conversations?status=open&limit=200", CONVERSATIONS)
  if not out then return nil, e end
  whoami()
  local yours, rest, index, stale, stamps, unknown = {}, {}, {}, {}, {}, false
  local total = 0 -- all of the rest, including those past SHOWN
  for line in out:gmatch("[^\n]+") do
    local id, num, company, visitor, waiting, stamp, age, assignee, ai, subject = fields(line, 10)
    local is_mine = me ~= nil and assignee == me
    if id and id ~= "" and not is_mine then total = total + 1 end
    if id and id ~= "" and (is_mine or #rest < SHOWN) then
      local c = {
        id = id, num = num, company = company, visitor = visitor,
        waiting = waiting ~= "", subject = subject, age = tonumber(age), stamp = stamp,
        assignee = assignee, ai = ai ~= "", mine = is_mine,
      }
      if assignee ~= "" and names[assignee] == nil then unknown = true end
      local list = is_mine and yours or rest
      list[#list + 1] = c
      index[id] = c
      stamps[id] = stamp
      if not details[id] or details[id].stamp ~= stamp then stale[#stale + 1] = id end
    end
  end
  for id in pairs(details) do
    if not index[id] then details[id] = nil end
  end
  fetch_details(stale, stamps)
  if unknown then
    local assignees = {}
    for _, c in pairs(index) do
      if c.assignee ~= "" then assignees[#assignees + 1] = c.assignee end
    end
    fetch_names(assignees)
  end
  return yours, rest, index, total
end

local function len(text) return utf8.len(text) or #text end

-- A compact age: "45s ago", "12m ago", "3h ago", "9d ago", "5w ago".
local function ago(secs)
  secs = math.max(0, secs)
  if secs < 60 then return secs .. "s ago" end
  if secs < 3600 then return secs // 60 .. "m ago" end
  if secs < 86400 then return secs // 3600 .. "h ago" end
  if secs < 86400 * 28 then return secs // 86400 .. "d ago" end
  return secs // (86400 * 7) .. "w ago"
end

local function pluralize_comments(n)
  return n .. (n == 1 and " comment" or " comments")
end

local function fit(text, room)
  if room < 2 then return "" end
  if len(text) <= room then return text end
  return text:sub(1, (utf8.offset(text, room) or room) - 1) .. "…"
end

-- Word-wrap `spans` ({ text, style } pairs) to `width` columns. The first
-- row starts with `first`, later rows with `rest`. Rows past `max` are
-- dropped and the last kept row ends in "…". Words wider than a row are
-- split. Returns rows of spans, ready to use as render lines.
local function wrap(spans, width, first, rest, max)
  -- An indent that leaves no room for text would let words run past the
  -- edge, so drop it when the column is that narrow.
  width = math.max(width, 1)
  if len(first) >= width then first = "" end
  if len(rest) >= width then rest = "" end
  local words, gap = {}, false
  for _, sp in ipairs(spans) do
    local text, pos = sp[1], 1
    while pos <= #text do
      local s, e = text:find("^%s+", pos)
      if s then
        gap = true
      else
        s, e = text:find("^%S+", pos)
        words[#words + 1] = { text:sub(s, e), sp[2], gap }
        gap = false
      end
      pos = e + 1
    end
  end

  local rows = {}
  local function start(prefix)
    local row = { used = len(prefix) }
    if prefix ~= "" then row[1] = { prefix } end
    rows[#rows + 1] = row
    return row
  end
  local function put(row, text, style)
    local tail = row[#row]
    if tail and tail[2] == style then
      tail[1] = tail[1] .. text
    else
      row[#row + 1] = { text, style }
    end
    row.used = row.used + len(text)
  end

  local row = start(first)
  local base = row.used
  for _, w in ipairs(words) do
    local text, style, spaced = w[1], w[2], w[3]
    local sep = (spaced and row.used > base) and 1 or 0
    if row.used + sep + len(text) > width and row.used > base then
      row = start(rest)
      base, sep = row.used, 0
    end
    if sep == 1 then put(row, " ", row[#row] and row[#row][2]) end
    while row.used + len(text) > width and width - row.used >= 1 do
      local room = width - row.used
      put(row, text:sub(1, (utf8.offset(text, room + 1) or #text + 1) - 1), style)
      text = text:sub(utf8.offset(text, room + 1) or #text + 1)
      row = start(rest)
      base = row.used
    end
    if text ~= "" then put(row, text, style) end
  end

  if max and #rows > max then
    for i = #rows, max + 1, -1 do rows[i] = nil end
    local last = rows[max]
    while last.used + 1 > width and #last > 0 do
      local tail = last[#last]
      local n = len(tail[1])
      if n <= 1 then
        last[#last] = nil
      else
        tail[1] = tail[1]:sub(1, utf8.offset(tail[1], n) - 1)
      end
      last.used = last.used - 1
    end
    put(last, "…", nil)
  end

  for _, r in ipairs(rows) do
    r.used = nil
    for i, sp in ipairs(r) do
      if not sp[2] then r[i] = sp[1] end
    end
  end
  return rows
end

return {
  title = "SUPPORT",
  description = "Open ElloCharlie conversations; Enter starts a support workspace",
  scope = "both",
  -- wsx keeps a module's last output on screen while it renders, so a due
  -- fetch first renders the "refreshing" line and runs on the next tick,
  -- with that line showing for as long as the fetch takes.
  interval = 1,

  render = function(ctx, width)
    if pending then
      pending = false
      fetched_at = os.time()
      local yours, rest, index, total = fetch()
      loaded = true
      if yours then
        mine, others, others_total, by_id, err = yours, rest, total, index, nil
      else
        err = rest
      end
    elseif os.time() - fetched_at >= EVERY then
      pending = true
    end

    local lines = {}
    if pending and not loaded then
      return { { { fit("⟳ loading conversations…", width), "dim" } } }
    end
    if pending then lines[#lines + 1] = { { fit("⟳ refreshing…", width), "dim" } } end
    if err then lines[#lines + 1] = { { fit(err, width), "err" } } end
    local function add(rows, id)
      for i, row in ipairs(rows) do
        -- Only the head row is selectable: j/k can't step past rows that
        -- share an id, since the cursor follows the id.
        if i == 1 and id then row.id = id end
        lines[#lines + 1] = row
      end
    end
    -- A count past what's listed reads "20 of 37".
    local function section(title, shown, total)
      if #lines > 0 then lines[#lines + 1] = "" end
      local count = total > shown and shown .. " of " .. total or tostring(total)
      lines[#lines + 1] = { { fit(title .. " (" .. count .. ")", width), "header" } }
    end
    local function show(list)
      for i, c in ipairs(list) do
        if i > 1 then lines[#lines + 1] = "" end
        -- A summary from before the last message is stale: its fetch failed,
        -- and it's kept only to compare stamps on the next refresh.
        local d = details[c.id]
        if d and d.stamp ~= c.stamp then d = nil end
        local starter = d and d.starter ~= "" and d.starter or c.visitor
        local head = { { c.num, c.waiting and "attention" or "code" } }
        if c.company ~= "" then head[#head + 1] = { " " .. c.company, "header" } end
        if starter ~= "" and starter ~= c.company then
          head[#head + 1] = { " " .. starter, "thinking" }
        end
        if d then head[#head + 1] = { " · " .. pluralize_comments(d.count), "dim" } end
        if c.age then head[#head + 1] = { " · started " .. ago(c.age), "dim" } end
        if c.mine then
          head[#head + 1] = { " · assigned to you", "path" }
        elseif c.assignee ~= "" then
          head[#head + 1] = { " · assigned to " .. (names[c.assignee] or "a former teammate"), "path" }
        elseif c.ai then
          head[#head + 1] = { " · assigned to AI", "path" }
        else
          head[#head + 1] = { " · unassigned", "warn" }
        end
        add(wrap(head, width, "", "  "), c.id)

        if d then
          add(wrap({ { "▸ ", "dim" }, { d.first } }, width, "  ", "    ", COMMENT_ROWS))
          if d.count > 1 then
            add(wrap({ { "◂ ", "dim" }, { d.last_who .. ":", d.last_visitor and "attention" or "thinking" },
              { " " .. d.last } }, width, "  ", "    ", COMMENT_ROWS))
          end
        elseif c.subject ~= "" then
          add(wrap({ { "▸ ", "dim" }, { c.subject, "dim" } }, width, "  ", "    ", COMMENT_ROWS))
        end
      end
    end

    section("My Conversations", #mine, #mine)
    show(mine)
    section("Open Conversations", #others, others_total)
    show(others)
    return lines
  end,

  actions = {
    enter = {
      label = "start workspace",
      run = function(ctx, id)
        local c = by_id[id]
        if not c then error("conversation " .. id .. " is gone; wait for the next refresh") end
        local slug = c.num:lower():gsub("[^%w%-]", "-")
        local prompt = "Investigate ElloCharlie support conversation " .. c.num
        local who = c.company ~= "" and c.company or c.visitor
        if who ~= "" then prompt = prompt .. " with " .. who end
        local transcript, terr = get("/conversations/" .. id .. "/messages", MESSAGES, 20)
        if transcript and transcript ~= "" then
          if #transcript > TRANSCRIPT_MAX then
            -- Cut on a character boundary: drop a split character's tail.
            transcript = "…" .. transcript:sub(-TRANSCRIPT_MAX):gsub("^[\128-\191]+", "")
          end
          prompt = prompt .. ".\n\nTranscript:\n\n" .. transcript
        else
          if c.subject ~= "" then prompt = prompt .. ": " .. c.subject end
          prompt = prompt .. "\n\n(The transcript couldn't be fetched"
            .. (terr and ": " .. terr or "") .. "; open the conversation in ElloCharlie.)"
        end
        local url = link(id)
        if url then prompt = prompt .. "\n\nConversation: " .. url end
        wsx.create_workspace({ name = slug, tags = { "support" }, prompt = prompt })
      end,
    },
    o = {
      label = "open",
      run = function(ctx, id)
        local url = link(id)
        if not url then error("couldn't look up the ElloCharlie workspace address") end
        if opener == nil then
          local r = wsx.exec({ "uname", "-s" })
          opener = r.stdout:match("^Darwin") and "open" or "xdg-open"
        end
        local r = wsx.exec({ opener, url })
        if r.code and r.code ~= 0 then error(opener .. " couldn't open " .. url) end
      end,
    },
  },
}

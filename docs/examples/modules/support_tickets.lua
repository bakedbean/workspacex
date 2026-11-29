-- Open support conversations from the ElloCharlie API. Tab to the module,
-- pick a conversation with j/k, and press Enter to start a workspace tagged
-- "support" whose agent gets the conversation as its first prompt; `o`
-- opens it in the browser.
--
-- Copy to ~/.config/wsx/modules/support_tickets.lua, add "support_tickets"
-- to a container, and put an API key with the `conversations:read` scope
-- (Settings > API Keys) in a header file only you can read, so it never
-- shows up in `ps`:
--
--   (umask 077; printf 'Authorization: Bearer <key>\n' > ~/.config/wsx/ellocharlie-header)
--
-- Needs `curl` and `jq`. Shows open conversations that aren't snoozed,
-- spam or archived, newest message first. A conversation whose customer
-- spoke last is highlighted.

local API = "https://app.ellocharlie.com/api/v1"
local APP = "https://app.ellocharlie.com"
local HEADER = (os.getenv("HOME") or "") .. "/.config/wsx/ellocharlie-header"
local EVERY = 120 -- seconds between fetches (the API allows 100 a minute)
local SHOWN = 20 -- conversations listed

local CONVERSATIONS = [[
  def time: sub("\\.[0-9]+"; "") | fromdateiso8601;
  .data
  | map(select((.isArchived | not) and (.isSpam | not)
               and (.snoozedUntil == null or (.snoozedUntil | time) < now)))
  | sort_by(.lastMessageAt // "") | reverse
  | .[]
  | [
      .id,
      (.conversationNumber // .id),
      (.companyName // .visitorName // .visitorEmail // ""),
      (if (.lastVisitorMessageAt // "") > (.lastAgentMessageAt // "")
       then "waiting" else "" end),
      ((.emailSubject // .lastMessagePreview // "") | gsub("[\t\n\r]+"; " "))
    ]
  | @tsv
]]
-- The transcript for a new workspace's prompt, without internal notes.
local MESSAGES = [[
  [.data[] | select((.isInternalNote | not) and .deletedAt == null and (.message // "") != "")]
  | .[-100:][]
  | "\(.senderName // .senderType): \(.message)\n"
]]
local TRANSCRIPT_MAX = 8000 -- bytes kept from the end of a transcript

local convos, by_id, fetched_at, err = {}, {}, 0, nil
local workspace -- the ElloCharlie workspace's address, from /me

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
local function link(id)
  if not workspace then
    local out = get("/me", ".data.workspace.slug // empty")
    workspace = out and out:match("[^\n]+")
  end
  if not workspace then return nil end
  return APP .. "/" .. workspace .. "/helpdesk?conversation=" .. id
end

local function fetch()
  local out, e = get("/conversations?status=open&limit=200", CONVERSATIONS)
  if not out then return nil, e end
  local list, index = {}, {}
  for line in out:gmatch("[^\n]+") do
    local id, num, who, waiting, subject = line:match(
      "^([^\t]*)\t([^\t]*)\t([^\t]*)\t([^\t]*)\t?(.*)$")
    if id and id ~= "" and #list < SHOWN then
      local c = { id = id, num = num, who = who, waiting = waiting ~= "", subject = subject }
      list[#list + 1] = c
      index[id] = c
    end
  end
  return list, index
end

local function fit(text, room)
  if room < 2 then return "" end
  if (utf8.len(text) or #text) <= room then return text end
  return text:sub(1, (utf8.offset(text, room) or room) - 1) .. "…"
end

return {
  title = "SUPPORT",
  description = "Open ElloCharlie conversations; Enter starts a support workspace",
  interval = EVERY,

  render = function(ctx, width)
    if os.time() - fetched_at >= EVERY then
      fetched_at = os.time()
      local list, index = fetch()
      if list then
        convos, by_id, err = list, index, nil
      else
        err = index
      end
    end

    local lines = {}
    if err then lines[#lines + 1] = { { fit(err, width), "err" } } end
    for _, c in ipairs(convos) do
      local who = c.who ~= "" and fit(c.who, 16) or nil
      local head = c.num .. " " .. (who and who .. " " or "")
      local line = { id = c.id, { c.num, c.waiting and "attention" or "code" }, " " }
      if who then
        line[#line + 1] = { who, "thinking" }
        line[#line + 1] = " "
      end
      line[#line + 1] = fit(c.subject, width - (utf8.len(head) or #head))
      lines[#lines + 1] = line
    end
    if #lines == 0 then lines[1] = { { "no open conversations", "ok" } } end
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
        if c.who ~= "" then prompt = prompt .. " with " .. c.who end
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
        wsx.exec({ "xdg-open", url })
      end,
    },
  },
}

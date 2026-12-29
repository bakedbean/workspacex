# Manual test: synced workspaces between a Mac and a Linux machine

**Status: not run yet.** Fill in the table at the end when you run it.

The automated tests (`cargo test --test synced_workspaces`) simulate the
machines on one computer, with a fake ssh and a fake agent. This procedure
covers what they can't: two real machines and a real Claude conversation
that changes operating system. **Test 2 is the one nobody has ever done: a
Claude conversation from Linux, resumed on macOS.**

It uses a scratch repo, `sync-test`, but your real wsx on both machines.
Handovers stop only the agents of the workspace they are about.

## Setup

Sit at the Mac for its half of the test, in Terminal, iTerm or the like.
Don't drive the Mac over ssh: Claude on macOS answers "Not logged in" there.

1. Quit wsx on both machines, install the **same build** on both, and keep a
   copy of each database, since the new version upgrades it:

   ```
   cp ~/.local/state/wsx/state.db ~/state.db.before-sync-test
   ```

2. For hosting in both directions, turn on Remote Login on the Mac (System
   Settings > General > Sharing) and set up key-based ssh both ways. Then add
   the other machine on each, keeping the entries that are there. The steps
   below call them `linux` and `mac`:

   ```
   wsx config edit shared_hosts
   # on the Mac:    linux=you@linux-machine
   # on Linux:      mac=you@mac.local
   ```

3. Check ssh, PATH and version in both directions. Use the destinations from
   `shared_hosts`:

   ```
   ssh -o BatchMode=yes you@linux-machine "sh -lc 'wsx sync-host --protocol 3 info'"
   ssh -o BatchMode=yes you@mac.local "sh -lc 'wsx sync-host --protocol 3 info'"
   ```

   Expected: one line of JSON with the machine's name, and no password prompt.

4. On Linux, make the scratch repo:

   ```
   mkdir -p ~/src && cd ~/src && git init -b main sync-test && cd sync-test
   printf '.env\nbuild/\n' > .gitignore
   echo one > notes.txt; echo old > gone.txt
   git add -A && git commit -m init
   ```

   On the Mac, clone it:

   ```
   mkdir -p ~/src && cd ~/src && git clone you@linux-machine:src/sync-test
   ```

5. On **both**, give it the same origin (it doesn't have to exist; wsx only
   compares it), register it, and set what to carry and what to run:

   ```
   cd ~/src/sync-test
   git remote set-url origin https://example.invalid/sync-test.git ||
     git remote add origin https://example.invalid/sync-test.git
   wsx repo add ~/src/sync-test
   wsx repo set-sync-include sync-test .env
   wsx repo set-setup sync-test 'mkdir -p build && uname -s >> build/setup.txt'
   ```

6. On **both**, define this check. It prints the same on two machines when the
   workspace is in the same state:

   ```
   state() ( cd "$(wsx workspace path sync-test "$1")" &&
     git log -1 --format=%H && git status --porcelain &&
     { git diff --full-index --cached; git diff --full-index; cat new.txt .env; } |
       git hash-object --stdin )
   ```

7. Start `wsx` on both and leave it running.

## Hosted on Linux

### Test 1: turn sync on

On Linux, create the workspace and give it every kind of change:

```
wsx workspace create sync-test --name trip --agent claude
cd "$(wsx workspace path sync-test trip)"
echo two >> notes.txt && git commit -am second
echo three >> notes.txt && git add notes.txt && echo four >> notes.txt
git rm -q gone.txt; echo new > new.txt; echo SECRET=1 > .env
```

Attach to `trip` in wsx and tell Claude: `Remember the word pelican. Reply
only with ok, and don't touch any files.` Detach with `Ctrl-x d`, press `Y`
on the row, then `y`.

Expected:
- "sync is on for trip; <linux> hosts it", then the badge `synced`.
- The agent was not restarted.
- `state trip` prints a commit, `MM notes.txt`, `D  gone.txt`,
  `?? new.txt` and a hash. Keep this output.

Also turn it on from the other machine: create a second workspace on Linux,
then on the Mac press `H`, open `linux`, and press `Y` and `y` on it.

Expected: the list says that sync is on and marks the row with `⇄`. After
`Esc`, the workspace has a `⇄` row on the Mac's dashboard, and Linux's
dashboard shows it as `synced`. Nothing was picked up.

### Test 2: a Linux conversation resumed on macOS

At the Mac, in its own terminal:

1. Within 30 seconds the dashboard shows `⇄ trip` with the badge
   `on <linux>`. Press `Enter`.
2. The prompt gives the age of the last sync and says the agent is done.
   Press `y`.
3. Within about 30 seconds it attaches to Claude.

Expected:
- **Claude shows the earlier conversation**, not a new session. It does not
  say "No conversation found" or "Not logged in".
- It gets a message that the workspace moved, with the old Linux path and the
  new Mac path.
- Ask: `Which word did I ask you to remember? Run pwd and uname -s.`
  It answers pelican, the Mac path, and `Darwin`.
- The session is the same file on both machines: this prints the same
  `<id>.jsonl` on each.

  ```
  ls ~/.claude/projects/*sync-test-trip*/
  ```

- `state trip` on the Mac prints what it printed on Linux, unless Claude
  changed a file.
- `cat build/setup.txt` in the worktree prints `Darwin` once.
- On Linux, the row says `on <mac>` and its agent has stopped.

If it fails, keep `~/.local/state/wsx/logs/wsx.log.<date>` from both machines,
the output of `claude --version` on both, and what Claude printed.

### Test 3: and back

On the Mac, in the worktree: `echo five >> notes.txt && git commit -am third
&& rm new.txt && echo mac > new.txt`. Ask Claude to remember a second word,
otter. Run `state trip`, then pick the workspace up on Linux as in test 2.

Expected:
- Claude knows both words, and gives the Linux path and `Linux`.
- `state trip` prints what it printed on the Mac.
- The Linux worktree has the same path as before.

### Test 4: when the turn ends

On Linux, tell Claude: `Run sleep 90, then say done.` While it runs, press
`Enter` on the row on the Mac.

Expected:
- The prompt says that the agent is in the middle of a turn, and offers
  `w`. Press it.
- The Mac waits for longer than 30 seconds without giving up. When Claude is
  done, the workspace moves, and the conversation ends with "done".

### Test 5: no dashboard, and diverged work

1. On the Mac, where `trip` is active now, quit wsx with `q`. Expected: it
   prints `syncing trip` and exits without an error.
2. Still on the Mac, make a change that isn't synced:

   ```
   cd "$(wsx workspace path sync-test trip)" && echo late >> notes.txt
   ```

3. On Linux, run `wsx workspace pickup sync-test trip`. Expected: after 30
   seconds it fails, says how old the last sync is, and names a
   `--take-over <epoch>` to add.
4. Run it again with that. Expected: `picked up sync-test/trip at …`, without
   the line `late`.
5. Start wsx on the Mac. Expected: the badge `diverged` within about 10
   seconds.
6. On Linux, find the saved work and check that it has the line `late`:

   ```
   cd ~/src/sync-test && git for-each-ref refs/wsx/sync
   git show <the ref with /diverged/ in it>:notes.txt
   ```

### Test 6: an edited inactive copy

`trip` is active on Linux. On the Mac, run `echo stray > stray.txt` in its
worktree, then press `Enter` on the row and `y`.

Expected:
- The prompt "edited here", with a ref. The file is still there, and `trip` is
  still active on Linux.
- After `r`, the workspace is picked up, `stray.txt` is gone, and
  `git show <ref>:stray.txt` on the Mac prints `stray`.

### Test 7: an unreachable host

On the Mac, change the `linux` entry in `shared_hosts` to `you@192.0.2.1`, an
address that never answers.

Expected, within a minute:
- A line above the list names `linux`. The badge of `trip` changes to
  `sync pending` with an age.
- Claude in `trip` keeps working.
- `wsx workspace sync on sync-test trip` fails, and names the host.

Put the entry back. Expected: `synced` again within a minute.

## Hosted on the Mac

### Test 8: the other direction

At the Mac, repeat tests 1 to 3 with a new workspace called `tour`, and the
machines swapped: create it and turn sync on at the Mac, pick it up on Linux,
then pick it up again at the Mac.

Expected: the same as before, and `wsx workspace sync list` on Linux says
`hosted mac` for `tour` and `hosted here` for `trip`.

In step 3 Claude again resumes on macOS a conversation continued on Linux,
this time with the Mac as the host.

## Archiving and turning sync off

### Test 9: send it back

`trip` is active on the Mac and hosted on Linux, and wsx runs on both. In its
worktree on the Mac, run `echo back >> notes.txt`, then `state trip` and keep
the output.

1. On the Mac, change the `linux` entry in `shared_hosts` to `you@192.0.2.1`
   as in test 7. Press `d` on `trip`, then `y`. Expected: the prompt asks to
   send it back to `linux` and remove this copy. Then an error names the host,
   and `trip` is still there and Claude still runs. Put the entry back.
2. Press `d` and `y` again. Expected:
   - The copy and its worktree are gone from the Mac. The row becomes `⇄ trip`
     with the badge `on <linux>` within a minute.
   - On Linux, `trip` becomes active within seconds, without a prompt and
     without Claude starting. `state trip` prints what it printed on the Mac.
   - When you open it on Linux, Claude continues the conversation.
3. Pick `trip` up on the Mac again, then quit wsx on Linux. On the Mac, run
   `wsx workspace archive sync-test trip`. Expected: `sent sync-test/trip back
   to linux and removed the copy here`. Open wsx on Linux: `trip` is restored
   within seconds, again without Claude starting.

### Test 10: archive for good, and sync off

1. Pick `trip` up on the Mac and then on Linux again, so that the Mac has an
   inactive copy. Archive it on Linux with `d`. Expected: the Mac's row turns
   to `stale copy` within a minute. `Enter`, then `y`, archives it.
2. At the Mac, press `Y` on `tour`, then `y`. Expected: "sync is off for tour".
   On Linux its row turns to `stale copy`. Archive that copy too.
3. `wsx workspace sync list` prints `no synced workspaces` on both, unless you
   sync others.

## Cleanup

On both machines, archive what is left of `trip` and `tour`, then:

```
wsx repo remove sync-test
rm -rf ~/src/sync-test ~/.local/state/wsx/worktrees/sync-test
ls -d ~/.claude/projects/*sync-test*     # look, then delete these too
ls ~/.local/state/wsx/sync/*             # what test 5 and 6 put aside; the same
rm ~/state.db.before-sync-test
```

Remove the `shared_hosts` entries, the ssh keys and Remote Login if you added
them only for this.

## Results

| Test | Result | Date, versions of macOS, Linux and Claude, notes |
| --- | --- | --- |
| 1 turn sync on | not run | |
| 2 Linux conversation resumed on macOS | not run | |
| 3 and back | not run | |
| 4 when the turn ends | not run | |
| 5 no dashboard, diverged work | not run | |
| 6 edited inactive copy | not run | |
| 7 unreachable host | not run | |
| 8 hosted on the Mac | not run | |
| 9 send it back | not run | |
| 10 archive for good, sync off | not run | |

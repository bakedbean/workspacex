//! Syncing a workspace between machines, with the built binary: each machine
//! is a state directory, a home and a clone of the same origin, and `ssh`
//! is a script that runs the command as the machine its destination names.

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use wsx::data::messages::MessageScope;
use wsx::data::store::{Store, Workspace};
use wsx::data::sync::WorkspaceSync;

const SESSION: &str = "31779d79-0e0b-42d1-afd4-67eab976c811";

fn sh(dir: &Path, script: &str) -> String {
    let out = Command::new("sh")
        .arg("-ec")
        .arg(script)
        .current_dir(dir)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{script}: {err}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

struct Net {
    tmp: tempfile::TempDir,
}

impl Net {
    fn new(machines: &[&str]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        sh(
            root,
            "git init -q -b main seed; cd seed; echo .env > .gitignore; echo 1 > f; \
             git add -A; git -c user.name=t -c user.email=t@t commit -qm init; cd ..; \
             git clone -q --bare seed o.git",
        );
        // sshd runs the command with the login shell; `sh -l` then reads
        // ~/.profile, which puts wsx on the PATH.
        let ssh = root.join("ssh");
        let script = format!(
            "#!/bin/sh\nfor a; do case $a in m@*) to=${{a#m@}};; esac; last=$a; done\n\
             cd '{root}'\necho \"$to $last\" >> log\n\
             [ -e \"$to/down\" ] && {{ echo 'No route to host' >&2; exit 255; }}\n\
             no=$(cat \"$to/refuse\" 2>/dev/null) && case $last in *\"$no\"*) exit 255;; esac\n\
             lose=$(cat \"$to/lose\" 2>/dev/null) || lose='no such words'\n\
             HOME='{root}'/$to XDG_STATE_HOME='{root}'/$to/state \
             XDG_CONFIG_HOME='{root}'/$to/config /bin/sh -c \"$last\"\n\
             rc=$?\ncase $last in *\"$lose\"*) rm \"$to/lose\"; exit 255;; esac\nexit $rc\n",
            root = root.display()
        );
        std::fs::write(&ssh, script).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        // An agent that notes how it was started and then stays.
        // wsx runs it with `--version` ahead of time on macOS.
        let agent = "#!/bin/sh\n[ \"$1\" = --version ] && exit\ncd \"$HOME\"\necho \"$@\" >> starts\necho $$ > pid.tmp\n\
                     mv pid.tmp pid\nexec sleep 300\n";
        std::fs::write(root.join("agent"), agent).unwrap();
        std::fs::set_permissions(root.join("agent"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let bin = Path::new(env!("CARGO_BIN_EXE_wsx")).parent().unwrap();
        let net = Self { tmp };
        for m in machines {
            // The repo has another name and place on each machine.
            sh(
                net.root(),
                &format!("mkdir -p {m}/src {m}/run {m}/tmux; git clone -q o.git '{m}/src/its {m}'"),
            );
            std::fs::write(
                net.root().join(m).join(".profile"),
                format!("PATH='{}':$PATH\n", bin.display()),
            )
            .unwrap();
            let src = net.repo(m);
            net.ok(m, &["repo", "add", src.to_str().unwrap()]);
            let hosts: String = machines
                .iter()
                .filter(|o| *o != m)
                .map(|o| format!("{o}=m@{o}\n"))
                .collect();
            net.ok(m, &["config", "set", "shared_hosts", &hosts]);
        }
        net
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn repo(&self, m: &str) -> PathBuf {
        self.root().join(m).join("src").join(format!("its {m}"))
    }

    /// Run wsx on machine `m`: whether it succeeded, stdout and stderr.
    fn wsx(&self, m: &str, args: &[&str]) -> (bool, String, String) {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wsx"));
        for (k, _) in std::env::vars() {
            if k.starts_with("WSX_") {
                cmd.env_remove(k);
            }
        }
        let out = cmd
            .args(args)
            .current_dir(self.root())
            .envs(self.env(m))
            .output()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status.success(), text(&out.stdout), text(&out.stderr))
    }

    /// What makes a process one of machine `m`, away from the wsx, tmux and
    /// agents of whoever runs the tests.
    fn env(&self, m: &str) -> Vec<(&'static str, PathBuf)> {
        let home = self.root().join(m);
        vec![
            ("XDG_STATE_HOME", home.join("state")),
            ("XDG_CONFIG_HOME", home.join("config")),
            ("XDG_RUNTIME_DIR", home.join("run")),
            ("TMUX_TMPDIR", home.join("tmux")),
            ("WSX_SSH_BIN", self.root().join("ssh")),
            ("WSX_CLAUDE_BIN", self.root().join("agent")),
            ("HOME", home),
        ]
    }

    /// Start the dashboard on `m`.
    fn dashboard(&self, m: &str) -> Dashboard {
        let size = portable_pty::PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        };
        let pty = portable_pty::native_pty_system().openpty(size).unwrap();
        let mut cmd = portable_pty::CommandBuilder::new(env!("CARGO_BIN_EXE_wsx"));
        for (k, _) in std::env::vars() {
            if k.starts_with("WSX_") || k == "TMUX" {
                cmd.env_remove(k);
            }
        }
        cmd.cwd(self.root());
        cmd.env("TERM", "xterm-256color");
        for (k, v) in self.env(m) {
            cmd.env(k, v);
        }
        let child = pty.slave.spawn_command(cmd).unwrap();
        let mut out = pty.master.try_clone_reader().unwrap();
        let keys = Arc::new(Mutex::new(pty.master.take_writer().unwrap()));
        // Like any terminal, answer the query for its attributes. wsx sends
        // one as it starts, and on macOS its timeout doesn't work on a tty.
        let terminal = keys.clone();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(size.rows, size.cols, 0)));
        let drawn = screen.clone();
        std::thread::spawn(move || {
            const QUERY: &[u8] = b"\x1b[c";
            let (mut seen, mut chunk) = (Vec::new(), [0; 4096]);
            while let Ok(n @ 1..) = out.read(&mut chunk) {
                drawn.lock().unwrap().process(&chunk[..n]);
                seen.extend_from_slice(&chunk[..n]);
                if seen.windows(QUERY.len()).any(|w| w == QUERY) {
                    let mut terminal = terminal.lock().unwrap();
                    let _ = terminal.write_all(b"\x1b[?62c");
                    let _ = terminal.flush();
                    seen.clear();
                }
                // Only the start of a query cut in two still matters.
                seen.drain(..seen.len().saturating_sub(QUERY.len() - 1));
            }
        });
        let dash = Dashboard {
            child,
            keys,
            screen,
            _pty: pty.master,
        };
        let run = self.root().join(m).join("run");
        until("the dashboard", || {
            sh(&run, "find . -name 'tui-*.sock'").contains("sock")
        });
        dash
    }

    fn pickup(&self, m: &str, slug: &str, more: &[&str]) -> (bool, String, String) {
        let repo = format!("its {m}");
        let args = ["workspace", "pickup", &repo, slug];
        self.wsx(m, &[&args[..], more].concat())
    }

    fn picked_up(&self, m: &str, slug: &str, more: &[&str]) -> String {
        let (ok, out, err) = self.pickup(m, slug, more);
        assert!(ok, "pickup on {m}: {out}{err}");
        out
    }

    fn link(&self, m: &str, slug: &str) -> WorkspaceSync {
        let id = self.workspace(m, slug).id;
        self.store(m).workspace_sync(id).unwrap().unwrap()
    }

    /// Where Claude keeps the conversation of `slug` on `m`.
    fn talk(&self, m: &str, slug: &str) -> PathBuf {
        let path = std::fs::canonicalize(self.workspace(m, slug).worktree_path).unwrap();
        let encoded: String = path
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = self.root().join(m).join(".claude/projects").join(encoded);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(format!("{SESSION}.jsonl"))
    }

    /// Give `slug` on `m` a conversation.
    fn converse(&self, m: &str, slug: &str, text: &str) {
        std::fs::write(self.talk(m, slug), text).unwrap();
        let store = self.store(m);
        let agent = &store.workspace_agents(self.workspace(m, slug).id).unwrap()[0];
        store.set_instance_agent_session(agent.id, SESSION).unwrap();
    }

    /// Commits, staged and unstaged changes and untracked files of `slug`.
    fn state(&self, m: &str, slug: &str) -> String {
        sh(
            &self.workspace(m, slug).worktree_path,
            "git log --format=%H; git status --porcelain; git diff --cached; git diff; \
             for f in $(git ls-files -o --exclude-standard | sort); do echo $f; cat $f; done",
        )
    }

    /// Wait for the agent on `m` to start, and return its pid.
    fn agent(&self, m: &str) -> i32 {
        let pid = self.root().join(m).join("pid");
        until("the agent", || pid.exists());
        std::fs::read_to_string(pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    fn ok(&self, m: &str, args: &[&str]) -> String {
        let (ok, out, err) = self.wsx(m, args);
        assert!(ok, "{m}: {args:?}: {out}{err}");
        out
    }

    fn fails(&self, m: &str, args: &[&str]) -> String {
        let (ok, out, err) = self.wsx(m, args);
        assert!(!ok, "{m}: {args:?}: {out}");
        err
    }

    fn create(&self, m: &str, slug: &str, more: &[&str]) {
        let repo = format!("its {m}");
        let args = [
            "workspace",
            "create",
            &repo,
            "--name",
            slug,
            "--agent",
            "claude",
        ];
        self.ok(m, &[&args[..], more].concat());
    }

    fn sync(&self, m: &str, op: &str, slug: &str) -> (bool, String, String) {
        self.wsx(m, &["workspace", "sync", op, &format!("its {m}"), slug])
    }

    fn store(&self, m: &str) -> Store {
        Store::open(&self.root().join(m).join("state/wsx/state.db")).unwrap()
    }

    fn workspace(&self, m: &str, slug: &str) -> Workspace {
        let all = self.store(m).all_workspaces().unwrap();
        all.into_iter().find(|w| w.name == slug).unwrap()
    }

    fn list(&self, m: &str) -> serde_json::Value {
        let out = self.ok(m, &["workspace", "sync", "list", "--json"]);
        serde_json::from_str(&out).unwrap()
    }

    /// The files in the bundle `host` holds.
    fn bundle(&self, host: &str, uuid: &str) -> String {
        let dir = self.root().join(host).join("state/wsx/sync").join(uuid);
        sh(&dir, "for t in *.tar; do tar tf $t; done")
    }

    /// Take the workspace over on `m` from `host`, as a pickup will, giving
    /// it a local copy named `slug`.
    fn take_over(&self, m: &str, host: &str, slug: &str) -> WorkspaceSync {
        let listed = &self.list(m)["workspaces"][0];
        let uuid = listed["uuid"].as_str().unwrap().to_string();
        let store = self.store(m);
        let id = store.machine_id().unwrap();
        let epoch = listed["epoch"].to_string();
        let claimed = self.ok(
            host,
            &[
                "sync-host",
                "claim",
                &uuid,
                "--machine",
                &id,
                "--name",
                m,
                "--force",
                &epoch,
            ],
        );
        let claimed: serde_json::Value = serde_json::from_str(&claimed).unwrap();
        assert_eq!(claimed["outcome"], "claimed");
        self.create(m, slug, &[]);
        let sync = WorkspaceSync::active(
            self.workspace(m, slug).id,
            uuid,
            Some(host.into()),
            claimed["epoch"].as_i64().unwrap(),
        );
        store.put_workspace_sync(&sync).unwrap();
        sync
    }
}

struct Dashboard {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    keys: Arc<Mutex<Box<dyn Write + Send>>>,
    screen: Arc<Mutex<vt100::Parser>>,
    _pty: Box<dyn portable_pty::MasterPty + Send>,
}

impl Dashboard {
    fn press(&self, keys: &str) {
        let mut to = self.keys.lock().unwrap();
        to.write_all(keys.as_bytes()).unwrap();
        to.flush().unwrap();
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    /// Wait until the screen shows `text`.
    fn shows(&self, text: &str) {
        for _ in 0..400 {
            if self.text().contains(text) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("{text:?} was never shown:\n{}", self.text());
    }

    /// Quit as a user does, letting it finish.
    fn quit(mut self) {
        self.press("q");
        until("wsx to quit", || self.child.try_wait().unwrap().is_some());
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    panic!("timed out waiting for {what}");
}

fn alive(pid: i32) -> bool {
    // One that exited but wasn't reaped yet is a `Z`.
    let ps = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&ps.stdout).trim().to_string();
    !stat.is_empty() && !stat.starts_with('Z')
}

const GIT: &str = "git -c user.name=t -c user.email=t@t";

#[test]
fn on_list_and_off() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &[]);
    let ws = net.workspace("a", "feat");
    sh(
        &ws.worktree_path,
        "echo 2 >> f; echo new > untracked; echo s3cret > .env",
    );
    net.ok("a", &["repo", "set-sync-include", "its a", ".env"]);

    let (ok, out, err) = net.sync("a", "on", "feat");
    assert!(ok, "{err}");
    assert!(out.contains("ssh access"), "{out}");
    assert!(net.sync("a", "on", "feat").1.contains("already on"));

    let here = &net.list("a")["workspaces"][0];
    assert_eq!(here["slug"], "feat");
    assert_eq!(here["repo"], "its a");
    assert_eq!(here["active_here"], true);
    assert_eq!(here["host"], serde_json::Value::Null);
    let there = &net.list("b")["workspaces"][0];
    assert_eq!(there["repo"], "its b", "matched by origin");
    assert_eq!(there["host"], "a");
    assert_eq!(there["active_here"], false);
    assert_eq!(there["epoch"], 1);
    assert_eq!(there["work"], here["work"]);
    let line = net.ok("b", &["workspace", "sync", "list"]);
    assert!(
        line.starts_with("its b\tfeat\thosted a\tactive on "),
        "{line}"
    );

    // The secret is in the bundle, and not in any git object.
    let uuid = here["uuid"].as_str().unwrap();
    assert!(net.bundle("a", uuid).contains("include/.env"));
    let work = here["work"].as_str().unwrap();
    let files = sh(&net.repo("a"), &format!("git ls-tree --name-only {work}"));
    assert_eq!(files, ".gitignore\nf\nuntracked");

    let (ok, _, err) = net.sync("a", "off", "feat");
    assert!(ok, "{err}");
    assert_eq!(net.list("a")["workspaces"], serde_json::json!([]));
    assert_eq!(sh(&net.repo("a"), "git for-each-ref refs/wsx"), "");
    let dir = net.root().join("a/state/wsx/sync").join(uuid);
    assert!(!dir.exists());
    assert!(net.sync("a", "off", "feat").2.contains("not synced"));
    assert!(ws.worktree_path.join("untracked").exists());
}

#[test]
fn a_sync_reaches_the_host_over_ssh() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    let sync = net.take_over("b", "a", "copy");

    // Not hosted on b, and no longer active on a.
    let err = net.sync("b", "off", "copy").2;
    assert!(err.contains("hosted on a; turn sync off there"), "{err}");
    let err = net.sync("a", "off", "feat").2;
    assert!(err.contains("active on b"), "{err}");

    let ws = net.workspace("b", "copy");
    sh(&ws.worktree_path, "echo from-b > g; echo k > .env");
    net.ok("b", &["repo", "set-sync-include", "its b", ".env"]);
    let store = net.store("b");
    let agent = &store.workspace_agents(ws.id).unwrap()[0];
    store.set_instance_agent_session(agent.id, SESSION).unwrap();
    let encoded: String = std::fs::canonicalize(&ws.worktree_path)
        .unwrap()
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let talks = net.root().join("b/.claude/projects").join(encoded);
    std::fs::create_dir_all(&talks).unwrap();
    std::fs::write(talks.join(format!("{SESSION}.jsonl")), "talk").unwrap();

    let (ok, out, err) = net.sync("b", "on", "copy");
    assert!(ok, "{err}");
    assert!(out.contains("hosted on a"), "{out}");
    let row = &net.list("a")["workspaces"][0];
    assert_eq!(row["slug"], "copy");
    assert_eq!(row["epoch"], 2);
    let work = row["work"].as_str().unwrap();
    assert_eq!(
        sh(&net.repo("a"), &format!("git show {work}:g")),
        "from-b",
        "b's new file is in a's repo"
    );
    assert_eq!(
        sh(
            &net.repo("a"),
            "git for-each-ref --format='%(refname)' refs/wsx"
        ),
        format!("refs/wsx/sync/{0}/head\nrefs/wsx/sync/{0}/work", sync.uuid)
    );
    let files = net.bundle("a", &sync.uuid);
    assert!(
        files.contains(&format!("transcripts/{SESSION}.jsonl")),
        "{files}"
    );
    assert!(files.contains("include/.env"), "{files}");

    // The machine it was taken from can't overwrite that; its work is kept.
    let old = net.workspace("a", "feat");
    sh(&old.worktree_path, "echo from-a > g");
    let err = net.sync("a", "on", "feat").2;
    assert!(err.contains("picked up on another machine"), "{err}");
    assert_eq!(net.list("a")["workspaces"][0]["work"], *work);
    let diverged = sh(
        &net.repo("a"),
        "git show $(git for-each-ref --format='%(refname)' refs/wsx | grep diverged):g",
    );
    assert_eq!(diverged, "from-a");
}

#[test]
fn a_host_that_does_not_answer_is_named_and_not_replaced() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    let sync = net.take_over("b", "a", "copy");
    std::fs::write(net.root().join("a/down"), "").unwrap();

    let err = net.sync("b", "on", "copy").2;
    assert!(
        err.contains("host a (m@a): can't reach it: No route to host"),
        "{err}"
    );
    let ws = net.workspace("b", "copy");
    assert_eq!(
        net.store("b").workspace_sync(ws.id).unwrap(),
        Some(sync.clone())
    );
    let list = net.list("b");
    assert_eq!(list["workspaces"], serde_json::json!([]));
    assert_eq!(list["failed"][0]["host"], "a");

    // Removing it says it is gone for good: b hosts under a new identity.
    net.ok("b", &["config", "set", "shared_hosts", ""]);
    let (ok, _, err) = net.sync("b", "on", "copy");
    assert!(ok, "{err}");
    let now = net.store("b").workspace_sync(ws.id).unwrap().unwrap();
    assert_eq!((now.host, now.epoch), (None, 1));
    assert_ne!(now.uuid, sync.uuid);
}

#[test]
fn a_host_without_the_workspace_is_not_replaced_until_sync_is_turned_off() {
    let net = Net::new(&["a", "b", "c"]);
    net.create("a", "feat", &["--sync"]);
    let sync = net.take_over("b", "a", "copy");
    // `a` now names another machine, while the real host still has it.
    net.ok("b", &["config", "set", "shared_hosts", "a=m@c"]);
    let err = net.sync("b", "on", "copy").2;
    assert!(err.contains("a doesn't host copy"), "{err}");
    let link = || {
        let id = net.workspace("b", "copy").id;
        net.store("b").workspace_sync(id).unwrap()
    };
    assert_eq!(link(), Some(sync));
    let (ok, _, err) = net.sync("b", "off", "copy");
    assert!(ok, "{err}");
    assert_eq!(link(), None);
    assert!(net.sync("b", "on", "copy").0);
}

#[test]
fn a_tracked_file_in_sync_include_is_refused_before_it_is_stored() {
    let net = Net::new(&["a"]);
    net.create("a", "feat", &[]);
    let ws = net.workspace("a", "feat");
    sh(
        &ws.worktree_path,
        "mkdir conf; echo template > conf/.env; git add -f conf/.env; \
         git -c user.name=t -c user.email=t@t commit -qm conf; echo s3cret > conf/.env",
    );
    net.ok("a", &["repo", "set-sync-include", "its a", "conf"]);
    let err = net.sync("a", "on", "feat").2;
    assert!(err.contains("conf/.env is in sync_include"), "{err}");
    let blob = sh(&ws.worktree_path, "git hash-object conf/.env");
    let check = format!("git cat-file -e {blob} 2>/dev/null && echo stored || echo absent");
    assert_eq!(sh(&ws.worktree_path, &check), "absent");
}

#[test]
fn sync_on_that_fails_leaves_nothing_behind() {
    let net = Net::new(&["a"]);
    net.create("a", "feat", &[]);
    let ws = net.workspace("a", "feat");
    // Listed but not ignored: a snapshot would put it in git.
    net.ok("a", &["repo", "set-sync-include", "its a", "secrets"]);
    sh(&ws.worktree_path, "mkdir secrets; echo x > secrets/key");
    let err = net.sync("a", "on", "feat").2;
    assert!(
        err.contains("secrets/key") && err.contains(".gitignore"),
        "{err}"
    );
    assert_eq!(net.store("a").workspace_sync(ws.id).unwrap(), None);
    assert_eq!(net.list("a")["workspaces"], serde_json::json!([]));
    assert_eq!(sh(&net.repo("a"), "git for-each-ref refs/wsx"), "");

    // Without an origin no other machine could tell which repo this is.
    sh(&net.repo("a"), "git remote remove origin");
    let err = net.fails("a", &["workspace", "sync", "on", "its a", "feat"]);
    assert!(err.contains("origin"), "{err}");
}

#[test]
fn there_and_back_again() {
    let net = Net::new(&["a", "b"]);
    net.ok(
        "b",
        &["repo", "set-setup", "its b", "echo ran >> $HOME/setup"],
    );
    for m in ["a", "b"] {
        net.ok(
            m,
            &["repo", "set-sync-include", &format!("its {m}"), ".env"],
        );
    }
    net.create("a", "feat", &["--sync"]);
    let ws = net.workspace("a", "feat");
    sh(
        &ws.worktree_path,
        &format!(
            "echo 2 >> f; {GIT} commit -qam two; echo 3 >> f; git add f; echo 4 >> f; \
             echo new > untracked; echo s3cret > .env"
        ),
    );
    net.converse("a", "feat", "hello\n");
    net.store("a").add_workspace_tag(ws.id, "urgent").unwrap();
    let ws = net.workspace("a", "feat");

    let dash = net.dashboard("a");
    net.ok(
        "a",
        &[
            "agent",
            "send",
            "--workspace",
            "its a/feat",
            "primary",
            "hi",
        ],
    );
    let agent = net.agent("a");
    let state = net.state("a", "feat");

    let out = net.picked_up("b", "feat", &[]);
    assert!(out.contains("picked up its b/feat at "), "{out}");
    assert_eq!(net.state("b", "feat"), state);
    let there = net.workspace("b", "feat");
    assert_eq!(there.branch, ws.branch);
    assert_eq!(there.tags, ws.tags);
    assert_eq!(sh(&there.worktree_path, "cat .env"), "s3cret");
    assert_eq!(sh(net.root(), "cat b/setup"), "ran");
    let talk = net.talk("b", "feat");
    assert_eq!(std::fs::read_to_string(&talk).unwrap(), "hello\n");

    // Nothing runs on a anymore, and nothing starts: not for a message
    // either, which waits there.
    assert!(!alive(agent));
    assert!(!net.link("a", "feat").active);
    std::fs::remove_file(net.root().join("a/pid")).unwrap();
    net.ok(
        "a",
        &[
            "agent",
            "send",
            "--workspace",
            "its a/feat",
            "primary",
            "late",
        ],
    );
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(!net.root().join("a/pid").exists());

    // On b the agent carries on where it was, and is told that it moved.
    let there_dash = net.dashboard("b");
    let agent = net.agent("b");
    let starts = std::fs::read_to_string(net.root().join("b/starts")).unwrap();
    assert!(starts.contains(&format!("--resume {SESSION}")), "{starts}");
    let store = net.store("b");
    let inst = store.primary_instance_id(there.id).unwrap().unwrap();
    let mail = store
        .list_messages(MessageScope::To(inst), false, 9)
        .unwrap();
    let mail: String = mail.into_iter().map(|m| m.body).collect();
    assert!(
        mail.contains("just moved here from another machine"),
        "{mail}"
    );
    sh(
        &there.worktree_path,
        &format!("{GIT} commit -qam three; echo 5 >> f; rm untracked; echo k > .env"),
    );
    std::fs::write(&talk, "hello\nagain\n").unwrap();
    let state = net.state("b", "feat");

    net.picked_up("a", "feat", &[]);
    assert!(!alive(agent));
    assert_eq!(net.state("a", "feat"), state);
    let back = net.workspace("a", "feat");
    assert_eq!((back.id, &back.worktree_path), (ws.id, &ws.worktree_path));
    assert_eq!(sh(&ws.worktree_path, "cat .env"), "k");
    let talk = std::fs::read_to_string(net.talk("a", "feat")).unwrap();
    assert_eq!(talk, "hello\nagain\n");
    assert!(net.link("a", "feat").active && !net.link("b", "feat").active);
    // The dashboard there takes it up again.
    net.agent("a");
    drop((dash, there_dash));
}

#[test]
fn between_two_machines_that_do_not_host_it() {
    let net = Net::new(&["a", "b", "c"]);
    net.create("a", "feat", &["--sync"]);
    // a isn't running wsx: its last sync is all there is.
    net.picked_up("b", "feat", &["--take-over", "1"]);
    sh(
        &net.workspace("b", "feat").worktree_path,
        "echo b >> f; git add f; echo u > u",
    );
    let state = net.state("b", "feat");
    let _dash = net.dashboard("b");
    // The host takes b's last sync, but b never hears so.
    std::fs::write(net.root().join("a/lose"), "--release").unwrap();
    net.picked_up("c", "feat", &["--host", "a"]);
    assert!(!net.root().join("a/lose").exists(), "it was lost");
    assert_eq!(net.state("c", "feat"), state);
    until("b to let go", || !net.link("b", "feat").active);
    let b = net.link("b", "feat");
    assert_eq!(b.diverged, None);
    assert_eq!(
        sh(
            &net.repo("a"),
            "git for-each-ref refs/wsx | grep -c diverged || :"
        ),
        "0"
    );
}

#[test]
fn quitting_sends_the_last_state() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    let first = net.list("a")["workspaces"][0]["work"].clone();
    let dash = net.dashboard("a");
    until("a first sync", || net.link("a", "feat").sent.is_some());
    std::thread::sleep(std::time::Duration::from_secs(2));
    sh(
        &net.workspace("a", "feat").worktree_path,
        "echo late > late",
    );
    dash.quit();
    let row = net.list("a")["workspaces"][0].clone();
    assert_ne!(row["work"], first);
    let show = format!("git show {}:late", row["work"].as_str().unwrap());
    assert_eq!(sh(&net.repo("a"), &show), "late");
    assert!(net.link("a", "feat").active, "still a's");
}

#[test]
fn edits_to_an_inactive_copy_are_saved_and_stop_the_pickup() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    net.picked_up("b", "feat", &["--take-over", "1"]);
    let there = net.workspace("b", "feat");
    sh(&there.worktree_path, "echo b > g");
    assert!(net.sync("b", "on", "feat").0);
    // a learns that it lost the workspace; then somebody edits it anyway.
    assert!(!net.sync("a", "on", "feat").0);
    let here = net.workspace("a", "feat");
    sh(&here.worktree_path, "echo edited > f");

    let epoch = net.link("b", "feat").epoch.to_string();
    let (ok, _, err) = net.pickup("a", "feat", &["--take-over", &epoch]);
    assert!(!ok && err.contains("was edited while"), "{err}");
    assert_eq!(sh(&here.worktree_path, "cat f; ls g || :"), "edited");
    let saved = err.split("saved as ").nth(1).unwrap().split(' ').next();
    let saved = saved.unwrap().to_string();
    assert_eq!(sh(&net.repo("a"), &format!("git show {saved}:f")), "edited");
    assert!(net.sync("b", "on", "feat").0, "b was left alone");

    let args = ["--take-over", &epoch, "--replace-edits"];
    net.picked_up("a", "feat", &args);
    assert_eq!(sh(&here.worktree_path, "cat f g"), "1\nb");
    assert_eq!(sh(&net.repo("a"), &format!("git show {saved}:f")), "edited");
}

#[test]
fn a_machine_that_was_taken_over_saves_its_work_and_stops() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    let ws = net.workspace("a", "feat");
    let (ok, _, err) = net.pickup("b", "feat", &["--take-over", "7"]);
    assert!(!ok && err.contains(" now, at epoch 1"), "{err}");
    sh(&ws.worktree_path, "echo only here > g");
    net.picked_up("b", "feat", &["--take-over", "1"]);
    assert!(!net.workspace("b", "feat").worktree_path.join("g").exists());

    let _dash = net.dashboard("a");
    until("a to notice", || !net.link("a", "feat").active);
    let saved = net.link("a", "feat").diverged.unwrap();
    let show = format!("git show {saved}:g");
    assert_eq!(sh(&net.repo("a"), &show), "only here");
    assert_eq!(sh(&ws.worktree_path, "cat g"), "only here");
    let row = &net.list("a")["workspaces"][0];
    assert_eq!(
        (&row["epoch"], &row["active_here"]),
        (&2.into(), &false.into())
    );
}

#[test]
fn a_taken_name_gets_a_number_that_stays_here() {
    let net = Net::new(&["a", "b"]);
    net.create("b", "feat", &[]);
    sh(
        &net.workspace("b", "feat").worktree_path,
        &format!("echo other > o; git add o; {GIT} commit -qm other"),
    );
    net.create("a", "feat", &["--sync"]);
    let out = net.picked_up("b", "feat", &["--take-over", "1", "--host", "a"]);
    assert!(out.contains("its name was taken here"), "{out}");
    let copy = net.workspace("b", "feat-2");
    assert_eq!(
        copy.branch,
        format!("{}-2", net.workspace("a", "feat").branch)
    );
    let head = sh(&copy.worktree_path, "git branch --show-current");
    assert_eq!(head, copy.branch);

    assert!(net.sync("b", "on", "feat-2").0);
    assert_eq!(net.list("a")["workspaces"][0]["slug"], "feat");
    net.picked_up("a", "feat", &["--take-over", "2"]);
    assert_eq!(net.workspace("a", "feat").branch, "feat");
}

#[test]
fn a_pickup_that_was_cut_short_can_be_run_again() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    net.converse("a", "feat", "hello\n");
    let ws = net.workspace("a", "feat");
    sh(
        &ws.worktree_path,
        "echo 2 >> f; git add f; echo 3 >> f; echo n > n",
    );
    assert!(net.sync("a", "on", "feat").0);
    let state = net.state("a", "feat");

    // The host names b as active, and then can't be reached.
    std::fs::write(net.root().join("a/refuse"), "bundle").unwrap();
    assert!(!net.pickup("b", "feat", &["--take-over", "1"]).0);
    assert_eq!(net.list("a")["workspaces"][0]["epoch"], 2);
    std::fs::remove_file(net.root().join("a/refuse")).unwrap();
    // Next something is in the way of a transcript.
    let taken = net.root().join("b/.claude");
    std::fs::write(&taken, "").unwrap();
    let (ok, _, err) = net.pickup("b", "feat", &[]);
    assert!(!ok, "{err}");
    assert!(!net.link("b", "feat").active, "no agent may start yet");
    std::fs::remove_file(&taken).unwrap();

    net.picked_up("b", "feat", &[]);
    assert_eq!(net.state("b", "feat"), state);
    assert!(net.link("b", "feat").active);
    let talk = std::fs::read_to_string(net.talk("b", "feat")).unwrap();
    assert_eq!(talk, "hello\n");
    let (ok, _, err) = net.pickup("b", "feat", &[]);
    assert!(!ok && err.contains("already active here"), "{err}");
}

#[test]
fn archiving_a_copy_and_the_workspace() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    let ws = net.workspace("a", "feat");
    net.picked_up("b", "feat", &["--take-over", "1"]);
    let archive = |m: &str| net.wsx(m, &["workspace", "archive", &format!("its {m}"), "feat"]);

    // Active on b, so its host can't archive it.
    let (ok, _, err) = archive("a");
    assert!(!ok && err.contains("pick it up here first"), "{err}");
    assert!(ws.worktree_path.exists());

    net.picked_up("a", "feat", &["--take-over", "2"]);
    let err = net.sync("b", "on", "feat").2;
    assert!(err.contains("nothing was done here since"), "{err}");
    let (ok, _, err) = archive("b");
    assert!(ok, "only the copy: {err}");
    assert!(net.sync("a", "on", "feat").0);
    net.picked_up("b", "feat", &["--take-over", "3"]);
    net.picked_up("a", "feat", &["--take-over", "4"]);

    let (ok, _, err) = archive("a");
    assert!(ok, "{err}");
    assert!(!ws.worktree_path.exists());
    assert_eq!(sh(&net.repo("a"), "git for-each-ref refs/wsx"), "");
    let uuid = net.link("b", "feat").uuid;
    assert!(!net.root().join("a/state/wsx/sync").join(uuid).exists());
    assert_eq!(net.list("a")["workspaces"], serde_json::json!([]));
    // b still has a copy, and is told what became of it.
    let line = net.ok("b", &["workspace", "sync", "list"]);
    assert!(line.contains("archived"), "{line}");
    let _dash = net.dashboard("b");
    until("b to notice", || !net.link("b", "feat").active);
    let (ok, _, err) = net.pickup("b", "feat", &[]);
    assert!(!ok && err.contains("was archived"), "{err}");
    assert!(archive("b").0);
    assert_eq!(net.list("b")["workspaces"], serde_json::json!([]));
}

/// The copy goes only once its host has the state, and the host restores that
/// by itself, without starting an agent.
#[test]
fn archiving_an_active_copy_sends_it_back() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    net.picked_up("b", "feat", &["--take-over", "1"]);
    let there = net.workspace("b", "feat");
    sh(
        &there.worktree_path,
        &format!("echo 2 >> f; {GIT} commit -qam two; echo 3 >> f; git add f; echo n > n"),
    );
    net.converse("b", "feat", "hello\n");
    let state = net.state("b", "feat");
    let archive = ["workspace", "archive", "its b", "feat"];

    // Unreachable from the start, and lost before the last step.
    std::fs::write(net.root().join("a/down"), "").unwrap();
    let err = net.fails("b", &archive);
    assert!(
        err.contains("back to a") && err.contains("No route"),
        "{err}"
    );
    std::fs::remove_file(net.root().join("a/down")).unwrap();
    std::fs::write(net.root().join("a/refuse"), "--return").unwrap();
    let err = net.fails("b", &archive);
    assert!(err.contains("still active here"), "{err}");
    assert!(net.link("b", "feat").usable());
    assert_eq!(net.state("b", "feat"), state);
    std::fs::remove_file(net.root().join("a/refuse")).unwrap();

    let out = net.ok("b", &archive);
    assert!(out.contains("sent its b/feat back to a"), "{out}");
    assert!(!there.worktree_path.exists());
    assert!(net.store("b").all_workspaces().unwrap().is_empty());
    let row = &net.list("a")["workspaces"][0];
    assert!(row["active"].is_null(), "wsx isn't open there yet: {row}");

    let dash = net.dashboard("a");
    until("a to restore it", || net.link("a", "feat").resting);
    assert_eq!(net.state("a", "feat"), state);
    assert_eq!(net.list("a")["workspaces"][0]["active_here"], true);
    // Not for the messages waiting there either, nor after a restart.
    let send = [
        "agent",
        "send",
        "--workspace",
        "its a/feat",
        "primary",
        "hi",
    ];
    net.ok("a", &send);
    std::thread::sleep(std::time::Duration::from_secs(3));
    dash.quit();
    let dash = net.dashboard("a");
    dash.shows("feat");
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(!net.root().join("a/pid").exists(), "no agent yet");

    dash.press("j");
    dash.press("\r");
    net.agent("a");
    let starts = std::fs::read_to_string(net.root().join("a/starts")).unwrap();
    assert!(starts.contains(&format!("--resume {SESSION}")), "{starts}");
}

/// Two dashboards: `d` on the active one is all it takes.
#[test]
fn archiving_from_one_dashboard_returns_it_to_another() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    let there = net.dashboard("a");
    there.shows("synced");
    net.picked_up("b", "feat", &[]);
    let copy = net.workspace("b", "feat").worktree_path;
    let here = net.dashboard("b");
    let agent = net.agent("b");
    sh(&copy, "echo b > g");
    here.press("j");
    let archive = || {
        here.press("d");
        here.shows("Send 'feat' back to a and remove this copy?");
        here.press("y");
    };

    std::fs::write(net.root().join("a/down"), "").unwrap();
    archive();
    here.shows("feat was not archived: can't send feat back to a");
    assert!(copy.join("g").exists() && net.link("b", "feat").usable());
    assert!(alive(agent), "it failed before the agent was stopped");
    std::fs::remove_file(net.root().join("a/down")).unwrap();
    // Right before another key it would be read as Alt.
    here.press("\x1b");
    until("the error to close", || {
        !here.text().contains("was not archived")
    });

    archive();
    until("a to restore it", || net.link("a", "feat").resting);
    until("b's copy to go", || {
        net.store("b").all_workspaces().unwrap().is_empty()
    });
    assert!(!alive(agent) && !copy.exists());
    let back = net.workspace("a", "feat").worktree_path;
    assert_eq!(sh(&back, "cat g"), "b");
    there.shows("synced");
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(!net.root().join("a/pid").exists(), "no agent yet");
    let text = there.text();
    assert!(
        text.contains("feat") && !text.contains("picked up"),
        "{text}"
    );
}

#[test]
fn a_workspace_sent_back_does_not_replace_edits_there() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    let dash = net.dashboard("a");
    dash.shows("synced");
    net.picked_up("b", "feat", &[]);
    let here = net.workspace("a", "feat").worktree_path;
    sh(&here, "echo edited > f");
    sh(&net.workspace("b", "feat").worktree_path, "echo from-b > g");
    net.ok("b", &["workspace", "archive", "its b", "feat"]);
    dash.shows("free to pick up");
    until("a to notice the edits", || {
        !net.store("a").hosted_syncs().unwrap()[0].returned
    });
    assert_eq!(sh(&here, "cat f; ls"), "edited\nf");
    assert!(!net.link("a", "feat").active);

    let (ok, _, err) = net.pickup("a", "feat", &[]);
    assert!(!ok && err.contains("was edited while"), "{err}");
    net.picked_up("a", "feat", &["--replace-edits"]);
    assert_eq!(sh(&here, "cat f g"), "1\nfrom-b");
}

#[test]
fn a_machine_that_is_faster_than_the_host_keeps_what_was_sent_back() {
    let net = Net::new(&["a", "b", "c"]);
    net.create("a", "feat", &["--sync"]);
    net.picked_up("b", "feat", &["--take-over", "1"]);
    net.ok("b", &["workspace", "archive", "its b", "feat"]);
    net.picked_up("c", "feat", &["--host", "a"]);
    let _dash = net.dashboard("a");
    until("a to notice", || !net.link("a", "feat").active);
    std::thread::sleep(std::time::Duration::from_secs(3));
    let row = &net.list("a")["workspaces"][0];
    assert_eq!(
        (&row["epoch"], &row["returned"]),
        (&3.into(), &false.into())
    );
    assert!(net.link("c", "feat").usable() && !net.link("a", "feat").active);
}

#[test]
fn a_copy_that_was_sent_back_but_not_removed_can_be_archived_again() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    net.picked_up("b", "feat", &["--take-over", "1"]);
    let copy = net.workspace("b", "feat").worktree_path;
    let archive = ["workspace", "archive", "its b", "feat"];
    sh(&copy, "echo b > g; chmod a-w .");
    net.fails("b", &archive);
    sh(&copy, "chmod u+w .");
    assert!(!net.link("b", "feat").active, "a has it");
    let out = net.ok("b", &archive);
    assert!(out.contains("archived workspace its b/feat"), "{out}");
    assert!(!copy.exists());

    // Two on one machine restore it once.
    let _both = (net.dashboard("a"), net.dashboard("a"));
    until("a to restore it", || net.link("a", "feat").resting);
    let back = net.workspace("a", "feat").worktree_path;
    assert_eq!(sh(&back, "cat g"), "b");
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert_eq!(net.list("a")["workspaces"][0]["epoch"], 3);
}

#[test]
fn a_restore_that_failed_is_tried_again_when_wsx_opens_next() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    net.picked_up("b", "feat", &["--take-over", "1"]);
    net.converse("b", "feat", "hello\n");
    net.ok("b", &["workspace", "archive", "its b", "feat"]);
    // In the way of the transcript, which comes after the claim.
    let taken = net.root().join("a/.claude");
    std::fs::write(&taken, "").unwrap();
    let dash = net.dashboard("a");
    dash.shows("pickup unfinished");
    // The badge is there from the claim on, before the attempt has failed.
    let logs = net.root().join("a/state/wsx/logs");
    until("the restore to fail", || {
        sh(&logs, "cat *").contains("was not restored")
    });
    std::fs::remove_file(&taken).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3));
    assert!(!net.link("a", "feat").active, "once is enough");
    dash.quit();

    let _dash = net.dashboard("a");
    until("a to restore it", || net.link("a", "feat").resting);
    let talk = std::fs::read_to_string(net.talk("a", "feat")).unwrap();
    assert_eq!(talk, "hello\n");
    assert_eq!(net.list("a")["workspaces"][0]["epoch"], 3);
}

/// `a` had claimed it, but any machine must be able to have it now.
#[test]
fn a_copy_edited_after_a_failed_restore_leaves_the_workspace_free() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    net.picked_up("b", "feat", &["--take-over", "1"]);
    net.converse("b", "feat", "hello\n");
    net.ok("b", &["workspace", "archive", "its b", "feat"]);
    let taken = net.root().join("a/.claude");
    std::fs::write(&taken, "").unwrap();
    let dash = net.dashboard("a");
    let logs = net.root().join("a/state/wsx/logs");
    until("the restore to fail", || {
        sh(&logs, "cat *").contains("was not restored")
    });
    dash.quit();
    std::fs::remove_file(&taken).unwrap();
    let here = net.workspace("a", "feat").worktree_path;
    sh(&here, "echo edited > f");

    let _dash = net.dashboard("a");
    until("a to let go", || {
        net.list("a")["workspaces"][0]["active"].is_null()
    });
    assert_eq!(sh(&here, "cat f"), "edited");
    net.picked_up("b", "feat", &[]);
}

/// The final sync never arrives, and meanwhile another machine takes over
/// from the one before it, which has the same code but not all of the talk.
#[test]
fn a_take_over_is_not_taken_for_an_accepted_return() {
    let net = Net::new(&["a", "b", "c"]);
    net.create("a", "feat", &["--sync"]);
    net.picked_up("b", "feat", &["--take-over", "1"]);
    net.converse("b", "feat", "hello\n");
    let copy = net.workspace("b", "feat").worktree_path;
    // Runs in place of the commit on a, once.
    let ssh = net.root().join("ssh");
    let real = net.root().join("real-ssh");
    std::fs::rename(&ssh, &real).unwrap();
    let id = net.store("c").machine_id().unwrap();
    let uuid = net.link("b", "feat").uuid;
    let talk = net.talk("b", "feat");
    std::fs::write(
        &ssh,
        format!(
            "#!/bin/sh\ncase \"$*\" in *--return*)\n\
             '{real}' m@a \"'{wsx}' sync-host claim {uuid} --machine {id} --name c --force 2\" >&2\n\
             echo again >> '{talk}'; exit 255;; esac\nexec '{real}' \"$@\"\n",
            wsx = env!("CARGO_BIN_EXE_wsx"),
            real = real.display(),
            talk = talk.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    net.fails("b", &["workspace", "archive", "its b", "feat"]);
    assert_eq!(net.list("a")["workspaces"][0]["epoch"], 3, "c has it");
    assert!(copy.exists() && talk.exists());
}

/// `b` still thinks it is active, as no wsx ran there since.
#[test]
fn a_copy_of_an_archived_workspace_goes_unless_it_has_work_of_its_own() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &["--sync"]);
    net.picked_up("b", "feat", &["--take-over", "1"]);
    let copy = net.workspace("b", "feat").worktree_path;
    sh(&copy, "echo only here > g");
    net.picked_up("a", "feat", &["--take-over", "2"]);
    net.ok("a", &["workspace", "archive", "its a", "feat"]);
    assert!(net.link("b", "feat").active);

    let archive = ["workspace", "archive", "its b", "feat"];
    let err = net.fails("b", &archive);
    let saved = err.split("saved as ").nth(1).unwrap().split('.').next();
    let show = format!("git show {}:g", saved.unwrap());
    assert_eq!(sh(&net.repo("b"), &show), "only here");
    assert!(copy.exists());
    net.ok("b", &archive);
    assert!(!copy.exists());
}

/// Turned on, seen and picked up without a command.
#[test]
fn from_one_dashboard_to_another() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &[]);
    let there = net.dashboard("a");
    there.shows("feat");
    // From the repo's header to the workspace.
    there.press("j");
    there.press("Y");
    there.shows("Turn sync on for feat?");
    there.press("y");
    there.shows("sync is on for feat");
    there.press("\x1b");
    there.shows("synced");

    // Both machines go by the name of the one the tests run on.
    let listed = net.list("b");
    let name = listed["workspaces"][0]["active"]["name"].as_str().unwrap();
    let name: String = name.chars().take(12).collect();
    let here = net.dashboard("b");
    here.shows("⇄ feat");
    here.shows(&format!("on {name}"));
    here.press("j");
    here.press("\r");
    here.shows(&format!("feat is active on {name}"));
    here.shows("Pick it up here?");
    here.press("y");
    net.agent("b");
    assert!(net.link("b", "feat").active);
    assert!(!net.link("a", "feat").active);
    there.shows(&format!("on {name}"));
}

/// Turned on at its host from another machine's list of the host's
/// workspaces. It shows on the dashboard there, and isn't picked up.
#[test]
fn turned_on_from_another_machine() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &[]);
    let here = net.dashboard("b");
    here.press("H");
    here.shows("m@a");
    here.press("\r");
    here.shows("not shared");
    assert!(!here.text().contains('⇄'), "{}", here.text());
    here.press("Y");
    here.shows("Turn sync on for its a/feat on a?");
    here.press("y");
    here.shows("sync is on for its a/feat; pick it up from the dashboard");
    here.press("\x1b");
    here.shows("⇄ feat");

    // As if it was done there.
    let link = net.link("a", "feat");
    assert!(link.active && link.host.is_none());
    let row = &net.list("b")["workspaces"][0];
    assert_eq!(row["host"], "a");
    assert_eq!(row["active_here"], false);
    assert!(net.store("b").all_workspaces().unwrap().is_empty());

    here.press("H");
    here.shows("m@a");
    here.press("\r");
    here.shows("not shared  ⇄ ");
}

#[test]
fn a_dashboard_names_the_host_it_cannot_reach() {
    let net = Net::new(&["a", "b"]);
    net.create("a", "feat", &[]);
    assert!(net.sync("a", "on", "feat").0);
    let here = net.dashboard("b");
    here.shows("⇄ feat");
    std::fs::write(net.root().join("a/down"), "").unwrap();
    here.press("j");
    here.press("\r");
    here.shows("feat can't be picked up: host a (m@a)");
    drop(here);
    net.dashboard("b").shows("synced workspaces: host a (m@a)");
}

//! Syncing a workspace between machines, with the built binary: each machine
//! is a state directory, a home and a clone of the same origin, and `ssh`
//! is a script that runs the command as the machine its destination names.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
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
             HOME='{root}'/$to XDG_STATE_HOME='{root}'/$to/state \
             XDG_CONFIG_HOME='{root}'/$to/config exec /bin/sh -c \"$last\"\n",
            root = root.display()
        );
        std::fs::write(&ssh, script).unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let bin = Path::new(env!("CARGO_BIN_EXE_wsx")).parent().unwrap();
        let net = Self { tmp };
        for m in machines {
            // The repo has another name and place on each machine.
            sh(
                net.root(),
                &format!("mkdir -p {m}/src; git clone -q o.git '{m}/src/its {m}'"),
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
        let home = self.root().join(m);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wsx"));
        for (k, _) in std::env::vars() {
            if k.starts_with("WSX_") {
                cmd.env_remove(k);
            }
        }
        let out = cmd
            .args(args)
            .current_dir(self.root())
            .env("HOME", &home)
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("WSX_SSH_BIN", self.root().join("ssh"))
            .output()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status.success(), text(&out.stdout), text(&out.stderr))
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
        let sync = WorkspaceSync {
            workspace_id: self.workspace(m, slug).id,
            uuid,
            host: Some(host.into()),
            epoch: claimed["epoch"].as_i64().unwrap(),
            active: true,
            left: None,
        };
        store.put_workspace_sync(&sync).unwrap();
        sync
    }
}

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

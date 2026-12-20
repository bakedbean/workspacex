//! The `--host` side of `workspace create` and `agent send`: the same two
//! handoff steps, run over ssh against a machine from `shared_hosts`.

use super::action::MessageBody;
use super::resolve::resolve_current_workspace;
use crate::commands::shared::CreatedWorkspaceRecord;
use crate::commands::shared_hosts::{self, RemoteCreate, SharedHost};
use crate::data::store::Store;
use crate::error::{Error, Result};
use crate::pty::session::AgentKind;

fn lookup(store: &Store, name: &str) -> Result<SharedHost> {
    if let Some(h) = shared_hosts::lookup(store, name)? {
        return Ok(h);
    }
    let names: Vec<_> = shared_hosts::list(store)?
        .into_iter()
        .map(|h| h.name)
        .collect();
    Err(Error::UserInput(if names.is_empty() {
        format!(
            "no shared host named '{name}'. none configured \
             (add one with: wsx config edit shared_hosts)"
        )
    } else {
        format!(
            "no shared host named '{name}'. available: {}",
            names.join(", ")
        )
    }))
}

/// Create a workspace on `host` and have its dashboard start the agents in
/// tmux. Yolo mode and agent kind are inherited from the workspace this runs
/// in, as for a local create. Succeeds when the workspace exists, even if its
/// setup or agents failed, so a handoff can still queue its brief.
pub(in crate::cli) async fn create(
    store: &Store,
    host: &str,
    repo: String,
    name: Option<String>,
    yolo: bool,
    agent: Option<&str>,
) -> Result<()> {
    let host = lookup(store, host)?;
    // Repos are registered per machine, so the name may differ there.
    let repos = shared_hosts::fetch_remote_repos(&host.dest).await?;
    if !repos.contains(&repo) {
        return Err(Error::UserInput(format!(
            "no repo named '{repo}' on {}. available: {}",
            host.name,
            repos.join(", ")
        )));
    }
    let parent = resolve_current_workspace(store).ok();
    let req = RemoteCreate {
        repo,
        name,
        // With neither a flag nor a parent, the host's own default applies.
        agent: match agent {
            Some(_) => Some(AgentKind::from_str_or_default(agent)),
            None => parent.as_ref().map(|p| p.agent),
        },
        yolo: yolo || parent.as_ref().is_some_and(|p| p.yolo),
    };
    let created = shared_hosts::create_remote(&host.dest, &req).await?;
    let (report, warnings) = create_report(&host, &req, &created);
    println!("{report}");
    for w in warnings {
        eprintln!("warning: {w}");
    }
    Ok(())
}

fn create_report(
    host: &SharedHost,
    req: &RemoteCreate,
    created: &CreatedWorkspaceRecord,
) -> (String, Vec<String>) {
    let rec = &created.record;
    let mut report = format!(
        "created workspace {}/{} on {} at {}",
        rec.repo, rec.workspace, host.name, rec.worktree_path
    );
    if req.yolo {
        report.push_str("\nyolo: on");
    }
    if let Some(agent) = req.agent {
        report.push_str(&format!("\nagent: {}", agent.display_name()));
    }
    report.push_str(&format!(
        "\nattach from here: press H on the dashboard and pick {}",
        host.name
    ));
    let mut warnings = Vec::new();
    if let Some(code) = created.setup_exit_code {
        let log = created
            .setup_log
            .as_deref()
            .map(|l| format!(" (log on {}: {l})", host.name))
            .unwrap_or_default();
        warnings.push(format!("setup script exited with code {code}{log}"));
    }
    if let Some(e) = &created.start_error {
        warnings.push(format!(
            "the workspace exists, but its agents didn't start: {e}"
        ));
    }
    (report, warnings)
}

/// Queue a message for an agent on `host`.
pub(in crate::cli) async fn send(
    store: &Store,
    host: &str,
    target: &str,
    body: &MessageBody,
    workspace: &str,
) -> Result<()> {
    let host = lookup(store, host)?;
    let body = with_origin(
        origin(store).as_deref(),
        &crate::mobile::host_name(),
        &super::mail::read_body(body)?,
    );
    let sent = shared_hosts::agent_send_remote(&host.dest, workspace, target, &body).await?;
    println!("{} on {}", sent.queued, host.name);
    if !sent.warning.is_empty() {
        eprintln!("from {}: {}", host.name, sent.warning);
    }
    Ok(())
}

/// `<repo>/<slug> <label>` of the sending agent, or just the workspace when a
/// plain shell sends.
fn origin(store: &Store) -> Option<String> {
    let me = super::mail::current_agent(store).ok();
    let ws = match &me {
        Some(a) => a.workspace_id,
        None => resolve_current_workspace(store).ok()?.id,
    };
    let ws = crate::app::messaging::workspace_ref(store, ws)?;
    Some(match me {
        Some(a) => format!("{ws} {}", a.label()),
        None => ws,
    })
}

/// The host's store doesn't know the sender, so its delivery banner can't
/// name one or offer a reply. Say both in the body instead.
fn with_origin(origin: Option<&str>, machine: &str, body: &str) -> String {
    let from = origin.map(|o| format!("{o} on ")).unwrap_or_default();
    format!(
        "[sent over ssh from {from}{machine}; `wsx agent reply` can't reach the sender]\n{body}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{CliAction, run_cli};
    use crate::test_support::EnvGuard;

    const RECORD: &str = r#"{"repo":"r","workspace":"new-slug","branch":"wsx/new-slug","worktree_path":"/h/new-slug","shared":true,"agents":[]"#;

    struct Fx {
        tmp: tempfile::TempDir,
        dirs: crate::config::Dirs,
        _env: EnvGuard,
    }

    impl Fx {
        /// Run as the agent of a yolo codex workspace `r/origin`, against a
        /// fake ssh that logs its last argument and stdin. `create` is the
        /// shell that answers `workspace create`.
        fn new(create: &str) -> Self {
            use crate::data::store::NewWorkspace;
            let tmp = tempfile::tempdir().unwrap();
            let dirs = crate::config::Dirs::for_test(tmp.path());
            let store = Store::open(&dirs.db_path()).unwrap();
            store.set_setting("shared_hosts", "mini=me@mini").unwrap();
            let repo = store
                .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
                .unwrap();
            let ws = store
                .insert_workspace(&NewWorkspace {
                    repo_id: repo,
                    name: "origin",
                    branch: "wsx/origin",
                    worktree_path: std::path::Path::new("/tmp/r/origin"),
                    yolo: true,
                    agent: AgentKind::Codex,
                    shared: false,
                })
                .unwrap();
            let me = store.add_primary_agent(ws, AgentKind::Codex, 1).unwrap();

            let ssh = tmp.path().join("ssh");
            let script = format!(
                "#!/bin/sh\nfor a; do last=$a; done\necho \"$last\" >> '{log}'\n\
                 case \"$last\" in\n\
                 *'repo list'*) echo '[{{\"name\":\"r\"}},{{\"name\":\"other\"}}]';;\n\
                 *'workspace create'*) {create};;\n\
                 *'agent send'*) cat > '{stdin}'; echo 'queued message #7'; echo 'no dashboard' >&2;;\n\
                 esac\n",
                log = tmp.path().join("log").display(),
                stdin = tmp.path().join("stdin").display(),
            );
            std::fs::write(&ssh, script).unwrap();
            std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            let mut env = EnvGuard::new();
            env.set("WSX_SSH_BIN", ssh.to_str().unwrap());
            env.set("WSX_WORKSPACE_ID", ws.0.to_string());
            env.set("WSX_AGENT_INSTANCE_ID", me.id.0.to_string());
            Self {
                tmp,
                dirs,
                _env: env,
            }
        }

        fn read(&self, f: &str) -> String {
            std::fs::read_to_string(self.tmp.path().join(f)).unwrap_or_default()
        }

        async fn create(&self, host: &str, repo: &str) -> Result<()> {
            let action = CliAction::HostWorkspaceCreate {
                host: host.into(),
                repo: repo.into(),
                name: Some("new-slug".into()),
                yolo: false,
                agent: None,
            };
            run_cli(action, &self.dirs).await
        }
    }

    #[tokio::test]
    async fn create_inherits_yolo_and_agent_from_the_calling_workspace() {
        let fx = Fx::new(&format!("echo '{RECORD}}}'"));
        fx.create("mini", "r").await.unwrap();
        let log = fx.read("log");
        assert!(
            log.contains(
                "wsx workspace create r --name new-slug --agent codex --yolo --start --json"
            ),
            "{log}"
        );
    }

    #[tokio::test]
    async fn create_succeeds_when_only_the_agents_failed_to_start() {
        let fx = Fx::new(&format!(
            "echo '{RECORD},\"start_error\":\"no dashboard\"}}'; exit 1"
        ));
        fx.create("mini", "r").await.unwrap();
    }

    #[tokio::test]
    async fn create_fails_when_the_host_refuses() {
        let fx = Fx::new("echo 'error: name taken' >&2; exit 1");
        let e = fx.create("mini", "r").await.unwrap_err().to_string();
        assert!(e.contains("name taken"), "{e}");
    }

    #[tokio::test]
    async fn create_names_the_alternatives_for_an_unknown_host_or_repo() {
        let fx = Fx::new("exit 9");
        let e = fx.create("maxi", "r").await.unwrap_err().to_string();
        assert!(e.contains("available: mini"), "{e}");
        let e = fx.create("mini", "nope").await.unwrap_err().to_string();
        assert!(e.contains("available: r, other"), "{e}");
        assert!(!fx.read("log").contains("workspace create"));
    }

    #[tokio::test]
    async fn send_carries_the_body_verbatim_on_stdin_and_names_the_sender() {
        let fx = Fx::new("exit 9");
        let body = "TASK: don't `run` $(this)\n\"quoted\"";
        let send = |target: &str| CliAction::HostAgentSend {
            host: "mini".into(),
            target: target.into(),
            body: MessageBody::Inline(body.into()),
            workspace: "r/new-slug".into(),
        };
        run_cli(send("primary"), &fx.dirs).await.unwrap();
        let log = fx.read("log");
        assert!(
            log.contains("wsx agent send --workspace r/new-slug primary -"),
            "{log}"
        );
        let got = fx.read("stdin");
        let (head, rest) = got.split_once('\n').unwrap();
        assert!(
            head.starts_with("[sent over ssh from r/origin codex on "),
            "{head}"
        );
        assert_eq!(rest, body);

        run_cli(send("codex#2"), &fx.dirs).await.unwrap();
        assert!(run_cli(send("--file"), &fx.dirs).await.is_err());
        assert_eq!(fx.read("log").lines().count(), 2);
    }

    /// Replace the fake ssh with one that runs the command the way sshd does
    /// (`$SHELL -c`), against a fake `wsx` that logs each argument on a line.
    fn real_shells(fx: &mut Fx, wsx: &str) {
        let dir = fx.tmp.path().display();
        std::fs::create_dir(fx.tmp.path().join("bin")).unwrap();
        let write = |p: &str, s: String| {
            let p = fx.tmp.path().join(p);
            std::fs::write(&p, s).unwrap();
            std::fs::set_permissions(&p, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
        };
        // `sh -l` reads ~/.profile, which is what puts wsx on the PATH.
        write(".profile", format!("PATH='{dir}/bin':$PATH\n"));
        write(
            "bin/wsx",
            format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{dir}/args'\n{wsx}\n"),
        );
        write(
            "ssh",
            format!("#!/bin/sh\nfor a; do last=$a; done\nHOME='{dir}' exec /bin/sh -c \"$last\"\n"),
        );
    }

    fn send_to(workspace: &str, body: &str) -> CliAction {
        CliAction::HostAgentSend {
            host: "mini".into(),
            target: "claude#2".into(),
            body: MessageBody::Inline(body.into()),
            workspace: workspace.into(),
        }
    }

    #[tokio::test]
    async fn names_survive_both_shells() {
        let mut fx = Fx::new("");
        let repo = r#"it's $(touch pwned) "a" `b`; c"#;
        let list = serde_json::json!([{ "name": repo }]);
        std::fs::write(fx.tmp.path().join("list"), list.to_string()).unwrap();
        let list = fx.tmp.path().join("list");
        real_shells(
            &mut fx,
            &format!(
                "case $1 in repo) cat '{}';; workspace) echo '{RECORD}}}';; agent) cat;; esac",
                list.display()
            ),
        );
        fx.create("mini", repo).await.unwrap();
        run_cli(send_to(&format!("{repo}/w"), "hi"), &fx.dirs)
            .await
            .unwrap();
        let args = fx.read("args");
        assert!(
            args.contains(&format!("workspace\ncreate\n{repo}\n--name\nnew-slug\n")),
            "{args}"
        );
        assert!(
            args.contains(&format!(
                "agent\nsend\n--workspace\n{repo}/w\nclaude#2\n-\n"
            )),
            "{args}"
        );
    }

    #[tokio::test]
    async fn a_body_the_host_did_not_read_whole_is_an_error() {
        let mut fx = Fx::new("");
        real_shells(&mut fx, "exec 0<&-; echo 'queued message #7'");
        let big = "x".repeat(1 << 20);
        let e = run_cli(send_to("r/w", &big), &fx.dirs)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("check before resending"), "{e}");
    }

    #[tokio::test]
    async fn a_host_that_prints_before_reading_does_not_deadlock() {
        let mut fx = Fx::new("");
        let got = fx.tmp.path().join("got");
        real_shells(
            &mut fx,
            &format!(
                "head -c 1000000 /dev/zero >&2; cat > '{}'; echo queued",
                got.display()
            ),
        );
        let big = "x".repeat(1 << 20);
        run_cli(send_to("r/w", &big), &fx.dirs).await.unwrap();
        assert!(fx.read("got").ends_with(&big));
    }
}

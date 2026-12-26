//! Tests for the `cli` module.
//!
//! Declared from `mod.rs` as a file module so the production code and its
//! ~130 tests are not interleaved in one buffer.

use super::*;
use crate::cli::action::TagOp;
use crate::cli::parse::config::known_setting_key;
use crate::cli::resolve::{self, *};
use crate::config::settings::{
    bell_pattern_validate_and_normalize, usage_window_validate_and_normalize,
};
use crate::error::{Error, Result};

fn parse(args: &[&str]) -> Result<CliAction> {
    let mut v = vec!["wsx".to_string()];
    v.extend(args.iter().map(|s| s.to_string()));
    parse_args(v)
}

#[test]
fn parses_agent_send_with_workspace_flag() {
    match parse(&[
        "agent",
        "send",
        "--workspace",
        "backend/add-widgets",
        "primary",
        "do",
        "the",
        "thing",
    ])
    .unwrap()
    {
        CliAction::AgentSend {
            target,
            body,
            workspace,
        } => {
            assert_eq!(target, "primary");
            assert_eq!(body, MessageBody::Inline("do the thing".into()));
            assert_eq!(workspace.as_deref(), Some("backend/add-widgets"));
        }
        other => panic!("expected AgentSend, got {other:?}"),
    }
}

#[test]
fn workspace_create_host_takes_only_what_a_host_can_honor() {
    match parse(&[
        "workspace",
        "create",
        "r",
        "--name",
        "a-b",
        "--host",
        "mini",
    ])
    .unwrap()
    {
        CliAction::HostWorkspaceCreate {
            host, repo, name, ..
        } => assert_eq!(
            (host.as_str(), repo.as_str(), name.as_deref()),
            ("mini", "r", Some("a-b"))
        ),
        other => panic!("expected HostWorkspaceCreate, got {other:?}"),
    }
    for extra in [
        &["--continues", "x"][..],
        &["--stack-on", "x"],
        &["--prompt", "x"],
        &["--start", "--json"],
    ] {
        let argv = [&["workspace", "create", "r", "--host", "mini"][..], extra].concat();
        let e = parse(&argv).unwrap_err().to_string();
        assert!(e.contains("can't be combined with --host"), "{e}");
    }
}

#[test]
fn agent_send_host_needs_a_workspace() {
    let argv = ["agent", "send", "--host", "mini", "primary", "hi"];
    let e = parse(&argv).unwrap_err().to_string();
    assert!(e.contains("--host needs --workspace"), "{e}");
    let argv = [
        "agent",
        "send",
        "--host",
        "mini",
        "--workspace",
        "r/w",
        "primary",
        "-",
    ];
    match parse(&argv).unwrap() {
        CliAction::HostAgentSend {
            host,
            target,
            body,
            workspace,
        } => {
            assert_eq!(
                (host.as_str(), target.as_str(), workspace.as_str()),
                ("mini", "primary", "r/w")
            );
            assert_eq!(body, MessageBody::Stdin);
        }
        other => panic!("expected HostAgentSend, got {other:?}"),
    }
}

#[test]
fn agent_send_flags_are_recognised_until_the_first_message_word() {
    let got = |argv: &[&str]| match parse(argv).unwrap() {
        CliAction::AgentSend {
            target,
            body,
            workspace,
        } => (target, body, workspace),
        other => panic!("expected AgentSend, got {other:?}"),
    };
    let file = || MessageBody::File("/p/brief.md".into());
    let ws = || Some("r/w".to_string());
    // Flags before or after the label mean the same thing: an agent that
    // writes `send primary --file brief.md` must not send the flag as text.
    for argv in [
        &[
            "agent",
            "send",
            "--workspace",
            "r/w",
            "--file",
            "/p/brief.md",
            "primary",
        ][..],
        &[
            "agent",
            "send",
            "primary",
            "--workspace",
            "r/w",
            "--file",
            "/p/brief.md",
        ][..],
        &[
            "agent",
            "send",
            "--workspace",
            "r/w",
            "primary",
            "--file",
            "/p/brief.md",
        ][..],
        &[
            "agent",
            "send",
            "--file",
            "/p/brief.md",
            "primary",
            "--workspace",
            "r/w",
        ][..],
    ] {
        assert_eq!(got(argv), ("primary".into(), file(), ws()), "{argv:?}");
    }
    assert_eq!(
        got(&[
            "agent",
            "send",
            "primary",
            "--workspace",
            "r/w",
            "hi",
            "there"
        ]),
        (
            "primary".into(),
            MessageBody::Inline("hi there".into()),
            ws()
        )
    );
    assert_eq!(
        got(&["agent", "send", "primary", "--file", "-"]),
        ("primary".into(), MessageBody::Stdin, None)
    );
    // A repeated flag is last-wins, even split across the label.
    assert_eq!(
        got(&[
            "agent",
            "send",
            "--workspace",
            "r/old",
            "primary",
            "--workspace",
            "r/w",
            "hi"
        ]),
        ("primary".into(), MessageBody::Inline("hi".into()), ws())
    );
    // Any other `--word` starts the body, which is kept verbatim.
    assert_eq!(
        got(&["agent", "send", "claude", "--verbose", "is", "broken"]),
        (
            "claude".into(),
            MessageBody::Inline("--verbose is broken".into()),
            None
        )
    );
}

#[test]
fn agent_send_refuses_a_flag_stranded_in_the_message() {
    // Once the body has started a flag is no longer parsed. Sending it as
    // text would leave the sender believing a file went out, so refuse.
    for argv in [
        &["agent", "send", "primary", "see", "--file", "/p/brief.md"][..],
        &["agent", "send", "primary", "hi", "--workspace", "r/w"][..],
        &["agent", "send", "primary", "--verbose", "--file", "x"][..],
    ] {
        let err = parse(argv).unwrap_err().to_string();
        assert!(
            err.contains("must come before the message"),
            "{argv:?}: {err}"
        );
    }
    // A flag missing its value after the label is an error, which also
    // makes a body of exactly `--file` unsendable inline (stdin/file only).
    assert!(parse(&["agent", "send", "primary", "--file"]).is_err());
    assert!(parse(&["agent", "send", "primary", "--workspace"]).is_err());
    assert!(parse(&["agent", "reply", "561", "--file"]).is_err());
    // `--` is not an end-of-options marker: it starts the body, so a later
    // option word is still stranded.
    assert!(parse(&["agent", "send", "primary", "--", "--file", "x"]).is_err());
    // A flag name inside a quoted (single-word) message is just text.
    match parse(&["agent", "send", "primary", "pass --file <path>"]).unwrap() {
        CliAction::AgentSend { body, .. } => {
            assert_eq!(body, MessageBody::Inline("pass --file <path>".into()))
        }
        other => panic!("expected AgentSend, got {other:?}"),
    }
}

#[test]
fn agent_send_rejects_incomplete_invocations() {
    assert!(parse(&["agent", "send", "--workspace"]).is_err()); // flag needs a value
    assert!(parse(&["agent", "send", "--workspace", "backend/x"]).is_err()); // no label
    assert!(parse(&["agent", "send", "--workspace", "backend/x", "primary"]).is_err()); // no body
}

fn seed_spec_store() -> crate::data::store::Store {
    use crate::data::store::{NewWorkspace, Store};
    let store = Store::open_in_memory().unwrap();
    // A repo name containing a space exercises the split-on-LAST-slash rule.
    let repo = store
        .add_repo(std::path::Path::new("/tmp/mb"), "meals backend", "wsx")
        .unwrap();
    store
        .insert_workspace(&NewWorkspace {
            repo_id: repo,
            name: "api-fix",
            branch: "wsx/api-fix",
            worktree_path: std::path::Path::new("/tmp/mb/api-fix"),
            yolo: false,
            agent: crate::pty::session::AgentKind::Claude,
            shared: false,
        })
        .unwrap();
    store
}

#[test]
fn workspace_spec_splits_on_the_last_slash() {
    let store = seed_spec_store();
    let ws = resolve_workspace_spec(&store, "meals backend/api-fix").unwrap();
    assert_eq!(ws.name, "api-fix");
}

#[test]
fn workspace_spec_errors_name_the_valid_alternatives() {
    let store = seed_spec_store();

    let e = resolve_workspace_spec(&store, "noslug")
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("<repo>/<slug>"),
        "must show the expected form: {e}"
    );

    let e = resolve_workspace_spec(&store, "/api-fix")
        .unwrap_err()
        .to_string();
    assert!(e.contains("<repo>/<slug>"), "empty repo is malformed: {e}");

    let e = resolve_workspace_spec(&store, "meals backend/")
        .unwrap_err()
        .to_string();
    assert!(e.contains("<repo>/<slug>"), "empty slug is malformed: {e}");

    let e = resolve_workspace_spec(&store, "nope/api-fix")
        .unwrap_err()
        .to_string();
    assert!(e.contains("meals backend"), "must list known repos: {e}");

    let e = resolve_workspace_spec(&store, "meals backend/nope")
        .unwrap_err()
        .to_string();
    assert!(e.contains("api-fix"), "must list known slugs: {e}");
}

/// Dispatch-arm coverage for `wsx agent send --workspace`: the target
/// workspace, its label resolution, and the `enqueue_message` argument
/// order are the one seam nothing else in the branch exercises.
#[tokio::test]
async fn agent_send_dispatch_targets_the_other_workspaces_primary() {
    use crate::config::Dirs;
    use crate::data::store::{NewWorkspace, Store};
    use crate::pty::session::AgentKind;
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());

    // Seed two workspaces directly against the DB file `run_cli` will
    // open, so we can assert the queued row lands against the TARGET,
    // not the sender's own (origin) workspace.
    let (origin_primary, target_ws, target_primary) = {
        let store = Store::open(&dirs.db_path()).unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let origin = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "origin",
                branch: "wsx/origin",
                worktree_path: std::path::Path::new("/tmp/r/origin"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let origin_primary = store
            .add_primary_agent(origin, AgentKind::Claude, 1)
            .unwrap();

        let target = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "target",
                branch: "wsx/target",
                worktree_path: std::path::Path::new("/tmp/r/target"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        let target_primary = store
            .add_primary_agent(target, AgentKind::Claude, 1)
            .unwrap();
        (origin_primary.id, target, target_primary.id)
    };

    let mut env = EnvGuard::new();
    // Point the "is a TUI running" check at an empty scratch dir so the
    // dispatch's stderr warning path is deterministic regardless of the
    // ambient environment (this process may itself be running under a
    // live wsx dashboard).
    env.set("XDG_RUNTIME_DIR", tmp.path());
    // The target's binary must resolve, or the send refuses to queue.
    stub_agent_binaries(&mut env);
    // Target resolution must come entirely from `workspace`, not from
    // the sender's own identity, so leave the sender unset.
    env.remove("WSX_AGENT_INSTANCE_ID");

    let action = CliAction::AgentSend {
        target: "primary".to_string(),
        body: MessageBody::Inline("do the thing".into()),
        workspace: Some("r/target".to_string()),
    };
    run_cli(action, &dirs).await.unwrap();

    let store = Store::open(&dirs.db_path()).unwrap();
    let queued = store.undelivered_messages().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(
        queued[0].workspace_id, target_ws,
        "must queue against the TARGET workspace"
    );
    assert_eq!(
        queued[0].target_agent_id, target_primary,
        "must resolve `primary` against the TARGET workspace, not the origin"
    );
    assert_ne!(
        queued[0].target_agent_id, origin_primary,
        "must not resolve `primary` against the origin workspace"
    );
    assert_eq!(queued[0].body, "do the thing");
}

/// The unknown-label error must offer `primary` alongside the concrete
/// labels, so a sender mid-task recovers with one retry instead of a
/// separate `wsx agent list --workspace` — and `primary` is the label that
/// works whatever kind the target runs.
#[tokio::test]
async fn agent_send_unknown_label_error_offers_the_primary_alias() {
    use crate::config::Dirs;
    use crate::data::store::{NewWorkspace, Store};
    use crate::pty::session::AgentKind;
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    {
        let store = Store::open(&dirs.db_path()).unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "target",
                branch: "wsx/target",
                worktree_path: std::path::Path::new("/tmp/r/target"),
                yolo: false,
                agent: AgentKind::Hermes,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Hermes, 1).unwrap();
    }

    let mut env = EnvGuard::new();
    env.set("XDG_RUNTIME_DIR", tmp.path());
    env.remove("WSX_AGENT_INSTANCE_ID");

    // Guess the wrong kind label against a hermes-primary workspace —
    // the exact case a sender hits when it cannot enumerate the target.
    let action = CliAction::AgentSend {
        target: "claude".to_string(),
        body: MessageBody::Inline("do the thing".into()),
        workspace: Some("r/target".to_string()),
    };
    let err = run_cli(action, &dirs).await.unwrap_err().to_string();
    assert!(
        err.contains("hermes"),
        "must list the concrete labels that exist: {err}"
    );
    assert!(
        err.contains("primary"),
        "must offer the primary alias as a recovery path: {err}"
    );
    // Nothing is queued when resolution fails.
    let store = Store::open(&dirs.db_path()).unwrap();
    assert!(store.undelivered_messages().unwrap().is_empty());
}

#[test]
fn agent_send_reads_the_body_from_a_file_or_stdin() {
    match parse(&["agent", "send", "--file", "/tmp/brief.md", "claude"]).unwrap() {
        CliAction::AgentSend { target, body, .. } => {
            assert_eq!(target, "claude");
            assert_eq!(body, MessageBody::File("/tmp/brief.md".into()));
        }
        other => panic!("expected AgentSend, got {other:?}"),
    }
    // `--file -` and a lone `-` body both mean stdin.
    for argv in [
        &["agent", "send", "--file", "-", "claude"][..],
        &["agent", "send", "claude", "-"][..],
    ] {
        match parse(argv).unwrap() {
            CliAction::AgentSend { body, .. } => assert_eq!(body, MessageBody::Stdin),
            other => panic!("expected AgentSend, got {other:?}"),
        }
    }
    // `-` inside a longer inline body is just text.
    match parse(&["agent", "send", "claude", "a", "-", "b"]).unwrap() {
        CliAction::AgentSend { body, .. } => {
            assert_eq!(body, MessageBody::Inline("a - b".into()))
        }
        other => panic!("expected AgentSend, got {other:?}"),
    }
    // A file body and an inline body are mutually exclusive.
    assert!(parse(&["agent", "send", "--file", "x", "claude", "hi"]).is_err());
    assert!(parse(&["agent", "send", "--file"]).is_err());
    assert!(parse(&["agent", "send", "--file", "x"]).is_err()); // no label
}

#[test]
fn parses_agent_messages_flags() {
    let got = |argv: &[&str]| match parse(argv).unwrap() {
        CliAction::AgentMessages {
            view,
            undelivered,
            limit,
            id,
            json: false,
        } => (view, undelivered, limit, id),
        other => panic!("expected AgentMessages, got {other:?}"),
    };
    assert_eq!(
        got(&["agent", "messages"]),
        (MessagesView::Inbox, false, DEFAULT_MESSAGES_LIMIT, None)
    );
    assert_eq!(
        got(&[
            "agent",
            "messages",
            "--sent",
            "--undelivered",
            "--limit",
            "5"
        ]),
        (MessagesView::Sent, true, 5, None)
    );
    assert_eq!(
        got(&["agent", "messages", "--all"]).0,
        MessagesView::Workspace
    );
    assert_eq!(got(&["agent", "messages", "--id", "561"]).3, Some(561));
    assert_eq!(got(&["agent", "messages", "--id", "#561"]).3, Some(561));
    assert!(parse(&["agent", "messages", "--sent", "--all"]).is_err());
    assert!(parse(&["agent", "messages", "--limit", "x"]).is_err());
    assert!(parse(&["agent", "messages", "--id"]).is_err());
    assert!(parse(&["agent", "messages", "stray"]).is_err());
}

#[test]
fn parses_agent_whoami() {
    assert!(matches!(
        parse(&["agent", "whoami"]).unwrap(),
        CliAction::AgentWhoami
    ));
    assert!(parse(&["agent", "whoami", "extra"]).is_err());
}

#[test]
fn parses_agent_reply_with_and_without_a_message_id() {
    let got = |argv: &[&str]| match parse(argv).unwrap() {
        CliAction::AgentReply { to, body } => (to, body),
        other => panic!("expected AgentReply, got {other:?}"),
    };
    assert_eq!(
        got(&["agent", "reply", "561", "looks", "good"]),
        (Some(561), MessageBody::Inline("looks good".into()))
    );
    assert_eq!(
        got(&["agent", "reply", "#561", "ok"]),
        (Some(561), MessageBody::Inline("ok".into()))
    );
    // No id: reply to the latest message received.
    assert_eq!(
        got(&["agent", "reply", "looks", "good"]),
        (None, MessageBody::Inline("looks good".into()))
    );
    // A lone number is the body, not an id with a missing body.
    assert_eq!(
        got(&["agent", "reply", "42"]),
        (None, MessageBody::Inline("42".into()))
    );
    assert_eq!(
        got(&["agent", "reply", "--file", "r.md", "561"]),
        (Some(561), MessageBody::File("r.md".into()))
    );
    assert_eq!(
        got(&["agent", "reply", "--file", "r.md"]),
        (None, MessageBody::File("r.md".into()))
    );
    assert_eq!(
        got(&["agent", "reply", "561", "-"]),
        (Some(561), MessageBody::Stdin)
    );
    assert!(parse(&["agent", "reply"]).is_err());
    assert!(parse(&["agent", "reply", "--file", "r.md", "561", "extra"]).is_err());
}

#[test]
fn agent_reply_flags_are_recognised_until_the_first_message_word() {
    let got = |argv: &[&str]| match parse(argv).unwrap() {
        CliAction::AgentReply { to, body } => (to, body),
        other => panic!("expected AgentReply, got {other:?}"),
    };
    let file = || MessageBody::File("r.md".into());
    // `--file` before or after the message id.
    assert_eq!(
        got(&["agent", "reply", "--file", "r.md", "561"]),
        (Some(561), file())
    );
    assert_eq!(
        got(&["agent", "reply", "561", "--file", "r.md"]),
        (Some(561), file())
    );
    assert_eq!(
        got(&["agent", "reply", "#561", "--file", "-"]),
        (Some(561), MessageBody::Stdin)
    );
    // Any other `--word` starts the body verbatim.
    assert_eq!(
        got(&["agent", "reply", "561", "--json", "works"]),
        (Some(561), MessageBody::Inline("--json works".into()))
    );
    // A `--file` stranded in an inline body is refused, not sent as text.
    for argv in [
        &["agent", "reply", "looks", "good", "--file", "r.md"][..],
        &["agent", "reply", "561", "see", "--file", "r.md"][..],
    ] {
        let err = parse(argv).unwrap_err().to_string();
        assert!(
            err.contains("must come before the message"),
            "{argv:?}: {err}"
        );
    }
    // `--workspace` isn't a reply flag, so it's ordinary text there.
    assert_eq!(
        got(&["agent", "reply", "561", "try", "--workspace", "r/w"]),
        (Some(561), MessageBody::Inline("try --workspace r/w".into()))
    );
}

#[test]
fn parses_agent_wait_flags() {
    let got = |argv: &[&str]| match parse(argv).unwrap() {
        CliAction::AgentWait {
            from,
            after,
            timeout_secs,
            done: None,
        } => (from, after, timeout_secs),
        other => panic!("expected AgentWait, got {other:?}"),
    };
    assert_eq!(
        got(&["agent", "wait"]),
        (None, None, DEFAULT_WAIT_TIMEOUT_SECS)
    );
    assert_eq!(
        got(&[
            "agent",
            "wait",
            "--from",
            "claude#2",
            "--after",
            "#560",
            "--timeout",
            "0"
        ]),
        (Some("claude#2".to_string()), Some(560), 0)
    );
    assert!(parse(&["agent", "wait", "--timeout", "soon"]).is_err());
    assert!(parse(&["agent", "wait", "--from"]).is_err());
    assert!(parse(&["agent", "wait", "claude"]).is_err());
}

/// Point every agent kind's `WSX_<AGENT>_BIN` at an existing binary.
/// `agent send` refuses a target whose binary isn't installed, and CI has
/// none of the real agents on PATH.
fn stub_agent_binaries(env: &mut crate::test_support::EnvGuard) {
    for var in [
        "WSX_CLAUDE_BIN",
        "WSX_PI_BIN",
        "WSX_HERMES_BIN",
        "WSX_CODEX_BIN",
        "WSX_OMP_BIN",
    ] {
        env.set(var, crate::test_support::true_path());
    }
}

/// Two workspaces in repo `r`, `origin` and `target`, each with a claude
/// primary, seeded into the DB `run_cli` will open.
struct MailFixture {
    _tmp: tempfile::TempDir,
    dirs: crate::config::Dirs,
    origin_ws: crate::data::store::WorkspaceId,
    origin: crate::data::store::AgentInstanceId,
    target_ws: crate::data::store::WorkspaceId,
    target: crate::data::store::AgentInstanceId,
}

impl MailFixture {
    fn new() -> Self {
        use crate::data::store::{NewWorkspace, Store};
        use crate::pty::session::AgentKind;
        let tmp = tempfile::tempdir().unwrap();
        let dirs = crate::config::Dirs::for_test(tmp.path());
        let store = Store::open(&dirs.db_path()).unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let mk = |name: &str| {
            let ws = store
                .insert_workspace(&NewWorkspace {
                    repo_id: repo,
                    name,
                    branch: &format!("wsx/{name}"),
                    worktree_path: &std::path::Path::new("/tmp/r").join(name),
                    yolo: false,
                    agent: AgentKind::Claude,
                    shared: false,
                })
                .unwrap();
            let p = store.add_primary_agent(ws, AgentKind::Claude, 1).unwrap();
            (ws, p.id)
        };
        let (origin_ws, origin) = mk("origin");
        let (target_ws, target) = mk("target");
        Self {
            _tmp: tmp,
            dirs,
            origin_ws,
            origin,
            target_ws,
            target,
        }
    }

    fn store(&self) -> crate::data::store::Store {
        crate::data::store::Store::open(&self.dirs.db_path()).unwrap()
    }

    /// An EnvGuard acting as agent `me` (or as a plain shell when `None`),
    /// with the TUI-liveness probe pointed at an empty dir.
    fn env_as(
        &self,
        me: Option<crate::data::store::AgentInstanceId>,
    ) -> crate::test_support::EnvGuard {
        let mut env = crate::test_support::EnvGuard::new();
        env.set("XDG_RUNTIME_DIR", self._tmp.path());
        stub_agent_binaries(&mut env);
        env.remove("WSX_WORKSPACE_ID");
        match me {
            Some(id) => env.set("WSX_AGENT_INSTANCE_ID", id.0.to_string()),
            None => env.remove("WSX_AGENT_INSTANCE_ID"),
        }
        env
    }
}

#[tokio::test]
async fn agent_send_file_body_is_queued_verbatim() {
    let fx = MailFixture::new();
    let _env = fx.env_as(Some(fx.origin));
    let brief = fx._tmp.path().join("brief.md");
    std::fs::write(
        &brief,
        "TASK: run `cargo test`\n$(not expanded) \"quoted\"\n",
    )
    .unwrap();
    run_cli(
        CliAction::AgentSend {
            target: "primary".into(),
            body: MessageBody::File(brief),
            workspace: Some("r/target".into()),
        },
        &fx.dirs,
    )
    .await
    .unwrap();
    let queued = fx.store().undelivered_messages().unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(
        queued[0].body,
        "TASK: run `cargo test`\n$(not expanded) \"quoted\""
    );
    assert_eq!(queued[0].target_agent_id, fx.target);
    assert_eq!(queued[0].from_agent_id, Some(fx.origin));
}

#[tokio::test]
async fn agent_send_refuses_an_empty_body() {
    let fx = MailFixture::new();
    let _env = fx.env_as(Some(fx.origin));
    let empty = fx._tmp.path().join("empty.md");
    std::fs::write(&empty, "\n  \n").unwrap();
    for body in [MessageBody::File(empty), MessageBody::Inline(" ".into())] {
        let err = run_cli(
            CliAction::AgentSend {
                target: "primary".into(),
                body,
                workspace: Some("r/target".into()),
            },
            &fx.dirs,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("empty"), "{err}");
    }
    assert!(fx.store().undelivered_messages().unwrap().is_empty());
}

/// Agents paste `$WSX_AGENT_INSTANCE_ID` into briefs; a numeric target is
/// that id, resolved globally with no `--workspace`.
#[tokio::test]
async fn agent_send_accepts_a_numeric_instance_id() {
    let fx = MailFixture::new();
    let _env = fx.env_as(Some(fx.origin));
    run_cli(
        CliAction::AgentSend {
            target: fx.target.0.to_string(),
            body: MessageBody::Inline("hi".into()),
            workspace: None,
        },
        &fx.dirs,
    )
    .await
    .unwrap();
    let queued = fx.store().undelivered_messages().unwrap();
    assert_eq!(queued[0].target_agent_id, fx.target);
    assert_eq!(queued[0].workspace_id, fx.target_ws);

    // A contradicting --workspace is an error, not a silent reroute.
    let err = run_cli(
        CliAction::AgentSend {
            target: fx.target.0.to_string(),
            body: MessageBody::Inline("hi".into()),
            workspace: Some("r/origin".into()),
        },
        &fx.dirs,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("r/target"), "{err}");
    let err = run_cli(
        CliAction::AgentSend {
            target: "999999".into(),
            body: MessageBody::Inline("hi".into()),
            workspace: None,
        },
        &fx.dirs,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("no agent instance 999999"), "{err}");
}

#[tokio::test]
async fn agent_messages_needs_an_identity_except_with_all() {
    let fx = MailFixture::new();
    let _env = fx.env_as(None);
    let err = run_cli(
        CliAction::AgentMessages {
            view: MessagesView::Inbox,
            undelivered: false,
            limit: 20,
            id: None,
            json: false,
        },
        &fx.dirs,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("--all"),
        "must point at the workspace-wide view: {err}"
    );
    drop(_env);

    let _env = fx.env_as(Some(fx.target));
    let id = fx
        .store()
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "hello")
        .unwrap();
    for (view, id) in [
        (MessagesView::Inbox, None),
        (MessagesView::Sent, None),
        (MessagesView::Workspace, None),
        (MessagesView::Inbox, Some(id)),
    ] {
        run_cli(
            CliAction::AgentMessages {
                view,
                undelivered: false,
                limit: 20,
                id,
                json: false,
            },
            &fx.dirs,
        )
        .await
        .unwrap();
    }
    let err = run_cli(
        CliAction::AgentMessages {
            view: MessagesView::Inbox,
            undelivered: false,
            limit: 20,
            id: Some(id + 100),
            json: false,
        },
        &fx.dirs,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("no message"), "{err}");
}

#[test]
fn agent_messages_rows_qualify_cross_workspace_parties() {
    let fx = MailFixture::new();
    let store = fx.store();
    let id = store
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "hé")
        .unwrap();
    let m = store.message_by_id(id).unwrap().unwrap();
    let row = crate::cli::mail::listing_row(&store, &m, fx.target_ws);
    let cols: Vec<&str> = row.split('\t').collect();
    assert_eq!(cols[0], id.to_string());
    assert_eq!(
        cols[1], "r/origin claude",
        "sender lives elsewhere: qualified"
    );
    assert_eq!(cols[2], "claude", "recipient is local: bare label");
    assert_eq!(cols[3], "3", "byte length, not char count");
    assert!(
        cols[4].ends_with('Z'),
        "created is UTC ISO-8601: {}",
        cols[4]
    );
    assert_eq!(cols[5], "queued");
    assert_eq!(
        cols.len(),
        crate::cli::mail::LISTING_HEADER.split('\t').count()
    );

    let full = crate::cli::mail::full_message(&store, &m, fx.origin_ws);
    assert!(full.starts_with(&format!(
        "message #{id}\nfrom: claude\nto: r/target claude\n"
    )));
    assert!(full.ends_with("\n\nhé"));
}

#[tokio::test]
async fn agent_whoami_requires_an_agent_identity() {
    let fx = MailFixture::new();
    {
        let _env = fx.env_as(Some(fx.origin));
        run_cli(CliAction::AgentWhoami, &fx.dirs).await.unwrap();
    }
    let _env = fx.env_as(None);
    let err = run_cli(CliAction::AgentWhoami, &fx.dirs)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("WSX_AGENT_INSTANCE_ID"), "{err}");
}

/// The handoff case: origin's agent briefed target's primary. Target replies
/// without knowing the sender's label or workspace.
#[tokio::test]
async fn agent_reply_routes_to_a_cross_workspace_sender() {
    let fx = MailFixture::new();
    let first = fx
        .store()
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "brief")
        .unwrap();
    let latest = fx
        .store()
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "follow-up")
        .unwrap();
    let _env = fx.env_as(Some(fx.target));
    for (to, body) in [(None, "re latest"), (Some(first), "re first")] {
        run_cli(
            CliAction::AgentReply {
                to,
                body: MessageBody::Inline(body.into()),
            },
            &fx.dirs,
        )
        .await
        .unwrap();
    }
    let replies = fx
        .store()
        .list_messages(
            crate::data::messages::MessageScope::To(fx.origin),
            false,
            10,
        )
        .unwrap();
    assert_eq!(replies.len(), 2);
    for r in &replies {
        assert_eq!(
            r.workspace_id, fx.origin_ws,
            "queued in the SENDER's workspace"
        );
        assert_eq!(r.from_agent_id, Some(fx.target));
    }
    assert_eq!(replies[0].body, "re latest");
    assert!(latest > first);
}

/// With no id, `reply` answers the newest message received, whoever sent it.
#[tokio::test]
async fn agent_reply_without_an_id_answers_the_newest_sender() {
    let fx = MailFixture::new();
    let store = fx.store();
    let peer = store
        .add_workspace_agent(fx.target_ws, crate::pty::session::AgentKind::Codex)
        .unwrap();
    store
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "older")
        .unwrap();
    store
        .enqueue_message(fx.target_ws, fx.target, Some(peer.id), "newer")
        .unwrap();
    let _env = fx.env_as(Some(fx.target));
    run_cli(
        CliAction::AgentReply {
            to: None,
            body: MessageBody::Inline("ack".into()),
        },
        &fx.dirs,
    )
    .await
    .unwrap();
    let to_peer = store
        .list_messages(crate::data::messages::MessageScope::To(peer.id), false, 10)
        .unwrap();
    assert_eq!(to_peer.len(), 1);
    assert_eq!(to_peer[0].body, "ack");
    assert!(
        store
            .list_messages(
                crate::data::messages::MessageScope::To(fx.origin),
                false,
                10
            )
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn agent_reply_refuses_mail_it_cannot_answer() {
    let fx = MailFixture::new();
    let not_mine = fx
        .store()
        .enqueue_message(fx.origin_ws, fx.origin, Some(fx.target), "x")
        .unwrap();
    let from_cli = fx
        .store()
        .enqueue_message(fx.target_ws, fx.target, None, "x")
        .unwrap();
    let _env = fx.env_as(Some(fx.target));
    for (to, needle) in [
        (Some(not_mine), "not to you"),
        (Some(from_cli), "no one to reply to"),
        (Some(from_cli + 100), "no message"),
    ] {
        let err = run_cli(
            CliAction::AgentReply {
                to,
                body: MessageBody::Inline("hi".into()),
            },
            &fx.dirs,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains(needle), "{needle}: {err}");
    }
}

#[tokio::test]
async fn agent_wait_returns_mail_without_marking_it_delivered() {
    let fx = MailFixture::new();
    let _env = fx.env_as(Some(fx.target));
    // Already queued before the wait starts: still unread, so it counts.
    let queued = fx
        .store()
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "early")
        .unwrap();
    let store = fx.store();
    let got = crate::cli::mail::wait_for_message(&store, fx.target, None, None, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.id, queued);
    assert!(
        store
            .message_by_id(queued)
            .unwrap()
            .unwrap()
            .delivered_at
            .is_none(),
        "wait is a read; the dashboard stays the only deliverer"
    );

    // --after skips it; --from filters by sender.
    assert!(
        crate::cli::mail::wait_for_message(&store, fx.target, None, Some(queued), 1)
            .await
            .unwrap()
            .is_none()
    );
    let other = store
        .add_workspace_agent(fx.target_ws, crate::pty::session::AgentKind::Codex)
        .unwrap();
    let from_codex = store
        .enqueue_message(fx.target_ws, fx.target, Some(other.id), "codex says")
        .unwrap();
    let got = crate::cli::mail::wait_for_message(&store, fx.target, Some(other.id), None, 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.id, from_codex);

    // A message that lands mid-wait is picked up by the poll.
    let dirs_db = fx.dirs.db_path();
    let (ws, target, origin) = (fx.target_ws, fx.target, fx.origin);
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        crate::data::store::Store::open(&dirs_db)
            .unwrap()
            .enqueue_message(ws, target, Some(origin), "late")
            .unwrap()
    });
    let got = crate::cli::mail::wait_for_message(&store, fx.target, None, Some(from_codex), 5)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.id, writer.join().unwrap());
    assert_eq!(got.body, "late");

    // The CLI arm turns a timeout into an error naming the filter.
    let err = run_cli(
        CliAction::AgentWait {
            from: Some("r/origin claude".into()),
            after: Some(got.id),
            timeout_secs: 1,
            done: None,
        },
        &fx.dirs,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("no message from r/origin claude after 1s"),
        "{err}"
    );
    assert!(
        err.contains(&format!(
            "wsx agent wait --from 'r/origin claude' --after {}",
            got.id
        )),
        "the retry hint keeps the filters: {err}"
    );
    let err = run_cli(
        CliAction::AgentWait {
            from: Some("nobody".into()),
            after: None,
            timeout_secs: 1,
            done: None,
        },
        &fx.dirs,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("--from: no agent 'nobody'"), "{err}");
}

#[test]
fn misuse_is_tagged_with_group() {
    match parse(&["agent", "send"]) {
        Err(Error::Usage {
            group: Some("agent"),
            ..
        }) => {}
        other => panic!("expected agent-tagged Usage, got {other:?}"),
    }
}

#[test]
fn unknown_command_is_untagged_usage() {
    match parse(&["bogus"]) {
        Err(Error::Usage { group: None, .. }) => {}
        other => panic!("expected untagged Usage, got {other:?}"),
    }
}

#[test]
fn parses_top_level_help_forms() {
    for f in ["--help", "-h", "help"] {
        assert!(matches!(
            parse(&[f]).unwrap(),
            CliAction::Help(HelpTopic::Root)
        ));
    }
}

#[test]
fn parses_version_forms() {
    for f in ["--version", "-V"] {
        assert!(matches!(parse(&[f]).unwrap(), CliAction::Version));
    }
}

#[test]
fn bare_wsx_is_tui() {
    assert!(matches!(parse(&[]).unwrap(), CliAction::Tui { .. }));
}

#[test]
fn parses_select_launch_flag() {
    match parse(&["--select", "meals backend/api-fix"]) {
        Ok(CliAction::Tui {
            select: Some((repo, slug)),
        }) => {
            assert_eq!(repo, "meals backend");
            assert_eq!(slug, "api-fix");
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert!(matches!(parse(&[]), Ok(CliAction::Tui { select: None })));
    assert!(parse(&["--select"]).is_err());
    assert!(parse(&["--select", "no-slash"]).is_err());
}

#[test]
fn parses_group_help_forms() {
    let want = |a: CliAction| matches!(a, CliAction::Help(HelpTopic::Group("agent")));
    assert!(want(parse(&["agent", "--help"]).unwrap()));
    assert!(want(parse(&["agent", "-h"]).unwrap()));
    assert!(want(parse(&["help", "agent"]).unwrap()));
}

#[test]
fn dashed_help_flag_triggers_group_help_anywhere() {
    let want = |a: CliAction| matches!(a, CliAction::Help(HelpTopic::Group("agent")));
    // After a valid subcommand, a dashed flag still surfaces group help.
    assert!(want(parse(&["agent", "send", "--help"]).unwrap()));
    assert!(want(parse(&["agent", "send", "-h"]).unwrap()));
}

/// The ordering settings the dashboard reads must be reachable from
/// `wsx config set`, or "configurable" is only true for hand-edited SQL.
#[test]
fn dashboard_ordering_settings_are_settable_from_the_cli() {
    for key in [
        "dashboard_sort_mode",
        "dashboard_blocked_pin_max_age_secs",
        "top_bar_show_tags",
    ] {
        match parse(&["config", "set", key, "x"]).unwrap() {
            CliAction::ConfigSet { key: k, .. } => assert_eq!(k, key),
            other => panic!("expected ConfigSet for {key}, got {other:?}"),
        }
    }
}

/// The per-state bell patterns are read by `app::bell` but were never in the
/// settings allowlist, so `wsx config set notification_bell_question off`
/// was rejected as an unknown key.
#[test]
fn per_state_bell_settings_are_settable_from_the_cli() {
    for key in [
        "notification_bell_question",
        "notification_bell_complete",
        "notification_bell_permission",
        "notification_bell_stalled",
    ] {
        match parse(&["config", "set", key, "off"]).unwrap() {
            CliAction::ConfigSet { key: k, .. } => assert_eq!(k, key),
            other => panic!("expected ConfigSet for {key}, got {other:?}"),
        }
    }
}

#[test]
fn bare_help_is_a_subcommand_not_a_value() {
    // `help` in the subcommand slot → group help.
    assert!(matches!(
        parse(&["repo", "help"]).unwrap(),
        CliAction::Help(HelpTopic::Group("repo"))
    ));
    // `help` as an argument VALUE must NOT trigger help.
    match parse(&["repo", "remove", "help"]).unwrap() {
        CliAction::RepoRemove { name } => assert_eq!(name, "help"),
        other => panic!("expected RepoRemove {{ name: \"help\" }}, got {other:?}"),
    }
    match parse(&["config", "set", "editor_cmd", "help"]).unwrap() {
        CliAction::ConfigSet {
            key,
            source: ValueSource::Literal(v),
        } => {
            assert_eq!(key, "editor_cmd");
            assert_eq!(v, "help");
        }
        other => panic!("expected ConfigSet value \"help\", got {other:?}"),
    }
    match parse(&["agent", "send", "claude", "help"]).unwrap() {
        CliAction::AgentSend {
            target,
            body,
            workspace,
        } => {
            assert_eq!(target, "claude");
            assert_eq!(body, MessageBody::Inline("help".into()));
            assert_eq!(workspace, None);
        }
        other => panic!("expected AgentSend prompt \"help\", got {other:?}"),
    }
}

#[test]
fn help_for_unknown_group_falls_back_to_root() {
    assert!(matches!(
        parse(&["help", "bogus"]).unwrap(),
        CliAction::Help(HelpTopic::Root)
    ));
}

#[test]
fn group_name_resolves_known_and_unknown() {
    assert_eq!(group_name("agent"), Some("agent"));
    assert_eq!(group_name("workspace"), Some("workspace"));
    assert_eq!(group_name("bogus"), None);
}

#[test]
fn root_help_lists_every_group() {
    let h = render_root_help();
    for g in GROUPS {
        assert!(h.contains(g.name), "root help missing group {}", g.name);
    }
    assert!(h.contains("launches the TUI"));
}

#[test]
fn agent_group_help_lists_its_commands() {
    let h = render_group_help("agent");
    assert!(h.contains("list"));
    assert!(h.contains("add <kind>"));
    assert!(h.contains("send [--workspace <repo>/<slug>"));
    for cmd in ["reply ", "messages ", "wait ", "whoami"] {
        assert!(h.contains(cmd), "agent help must list `{cmd}`: {h}");
    }
}

#[test]
fn usage_error_has_message_then_group_block() {
    let s = render_usage_error(Some("agent"), "missing arguments");
    assert!(s.starts_with("error: missing arguments"));
    assert!(s.contains("send [--workspace <repo>/<slug>"));
}

#[test]
fn parses_config_set_literal() {
    let a = parse(&["config", "set", "branch_prefix", "bakedbean"]).unwrap();
    match a {
        CliAction::ConfigSet {
            key,
            source: ValueSource::Literal(v),
        } => {
            assert_eq!(key, "branch_prefix");
            assert_eq!(v, "bakedbean");
        }
        _ => panic!("wrong action"),
    }
}

#[test]
fn parses_config_set_file_reference() {
    let a = parse(&["config", "set", "custom_instructions", "@/tmp/foo.md"]).unwrap();
    match a {
        CliAction::ConfigSet {
            key,
            source: ValueSource::File(p),
        } => {
            assert_eq!(key, "custom_instructions");
            assert_eq!(p, std::path::PathBuf::from("/tmp/foo.md"));
        }
        _ => panic!("wrong action"),
    }
}

#[test]
fn rejects_unknown_setting_key() {
    assert!(parse(&["config", "set", "nope", "val"]).is_err());
    assert!(parse(&["config", "get", "nope"]).is_err());
}

#[test]
fn unknown_setting_key_is_tagged_config_usage() {
    match parse(&["config", "set", "nope", "x"]) {
        Err(Error::Usage {
            group: Some("config"),
            msg,
        }) => {
            assert_eq!(msg, "unknown setting key: nope");
        }
        other => panic!("expected config-tagged Usage, got {other:?}"),
    }
    // get and edit forms too
    assert!(matches!(
        parse(&["config", "get", "nope"]),
        Err(Error::Usage {
            group: Some("config"),
            ..
        })
    ));
    assert!(matches!(
        parse(&["config", "edit", "nope"]),
        Err(Error::Usage {
            group: Some("config"),
            ..
        })
    ));
}

#[test]
fn accepts_usage_graph_window() {
    assert!(known_setting_key("usage_graph_window"));
}

#[test]
fn accepts_bar_theme() {
    assert!(known_setting_key("bar_theme"));
}

/// `app::bell` silently falls back to the state default on an unknown
/// pattern, so `config set` has to be the place a typo is caught.
#[test]
fn bell_pattern_validate_accepts_known_patterns() {
    for v in ["off", "false", "0", "single", "double", "triple"] {
        assert_eq!(bell_pattern_validate_and_normalize(v).unwrap(), v);
    }
    assert_eq!(
        bell_pattern_validate_and_normalize("  Double\n").unwrap(),
        "double"
    );
}

#[test]
fn bell_pattern_validate_rejects_unknown_patterns() {
    for v in ["quadruple", "on", "1", ""] {
        assert!(
            bell_pattern_validate_and_normalize(v).is_err(),
            "expected {v:?} to be rejected"
        );
    }
}

#[test]
fn usage_window_validate_accepts_canonical_tokens() {
    assert_eq!(usage_window_validate_and_normalize("24h").unwrap(), "24h");
    assert_eq!(usage_window_validate_and_normalize("1w").unwrap(), "1w");
    assert_eq!(usage_window_validate_and_normalize("1mo").unwrap(), "1mo");
}

#[test]
fn usage_window_validate_trims_whitespace() {
    assert_eq!(usage_window_validate_and_normalize(" 1w\n").unwrap(), "1w");
}

#[test]
fn usage_window_validate_rejects_garbage() {
    assert!(usage_window_validate_and_normalize("week").is_err());
    assert!(usage_window_validate_and_normalize("").is_err());
    assert!(usage_window_validate_and_normalize("1d").is_err());
}

#[test]
fn accepts_diff_cmd() {
    assert!(known_setting_key("diff_cmd"));
}

#[test]
fn accepts_lazygit_cmd() {
    assert!(known_setting_key("lazygit_cmd"));
}

#[test]
fn rejects_removed_chronox_cmd() {
    assert!(!known_setting_key("chronox_cmd"));
}

#[test]
fn accepts_mcp_mirror() {
    assert!(known_setting_key("mcp_mirror"));
}

#[test]
fn accepts_remote_control_settings() {
    assert!(known_setting_key("remote_control"));
    assert!(known_setting_key("remote_control_sandbox"));
}

#[test]
fn parses_repo_set_prefix() {
    let a = parse(&["repo", "set-prefix", "myrepo", "bakedbean"]).unwrap();
    match a {
        CliAction::RepoSetPrefix { name, prefix } => {
            assert_eq!(name, "myrepo");
            assert_eq!(prefix, "bakedbean");
        }
        _ => panic!("wrong action"),
    }
}

#[test]
fn parses_repo_set_setup_literal() {
    let a = parse(&["repo", "set-setup", "demo", "bun install"]).unwrap();
    match a {
        CliAction::RepoSetSetup {
            name,
            source: ValueSource::Literal(v),
        } => {
            assert_eq!(name, "demo");
            assert_eq!(v, "bun install");
        }
        _ => panic!("wrong action"),
    }
}

#[test]
fn parses_repo_set_setup_file_reference() {
    let a = parse(&["repo", "set-setup", "demo", "@./setup.sh"]).unwrap();
    match a {
        CliAction::RepoSetSetup {
            name,
            source: ValueSource::File(p),
        } => {
            assert_eq!(name, "demo");
            assert_eq!(p, std::path::PathBuf::from("./setup.sh"));
        }
        _ => panic!("wrong action"),
    }
}

#[test]
fn parses_repo_set_archive_literal() {
    let a = parse(&["repo", "set-archive", "demo", "rm -rf node_modules"]).unwrap();
    match a {
        CliAction::RepoSetArchive {
            name,
            source: ValueSource::Literal(v),
        } => {
            assert_eq!(name, "demo");
            assert_eq!(v, "rm -rf node_modules");
        }
        _ => panic!("wrong action"),
    }
}

#[test]
fn parses_repo_edit_setup_and_edit_archive() {
    match parse(&["repo", "edit-setup", "demo"]).unwrap() {
        CliAction::RepoEditSetup { name } => assert_eq!(name, "demo"),
        _ => panic!("wrong action"),
    }
    match parse(&["repo", "edit-archive", "demo"]).unwrap() {
        CliAction::RepoEditArchive { name } => assert_eq!(name, "demo"),
        _ => panic!("wrong action"),
    }
}

#[test]
fn config_set_accepts_pinned_commands_key() {
    let a = parse(&["config", "set", "pinned_commands", "/feedback"]).unwrap();
    match a {
        CliAction::ConfigSet { key, .. } => assert_eq!(key, "pinned_commands"),
        other => panic!("unexpected action: {other:?}"),
    }
}

#[test]
fn config_set_accepts_prompt_tags_key() {
    let a = parse(&["config", "set", "prompt_tags", "context=3"]).unwrap();
    match a {
        CliAction::ConfigSet { key, .. } => assert_eq!(key, "prompt_tags"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parse_repo_set_pinned_commands_literal() {
    let a = parse(&["repo", "set-pinned-commands", "demo", "PR=/pull-request"]).unwrap();
    match a {
        CliAction::RepoSetPinnedCommands {
            name,
            source: ValueSource::Literal(v),
        } => {
            assert_eq!(name, "demo");
            assert_eq!(v, "PR=/pull-request");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parse_repo_set_pinned_commands_at_file() {
    let a = parse(&["repo", "set-pinned-commands", "demo", "@./pinned.txt"]).unwrap();
    match a {
        CliAction::RepoSetPinnedCommands {
            name,
            source: ValueSource::File(p),
        } => {
            assert_eq!(name, "demo");
            assert_eq!(p, std::path::PathBuf::from("./pinned.txt"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parse_repo_edit_pinned_commands() {
    match parse(&["repo", "edit-pinned-commands", "demo"]).unwrap() {
        CliAction::RepoEditPinnedCommands { name } => assert_eq!(name, "demo"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parse_repo_set_related_repos_literal() {
    let a = parse(&["repo", "set-related-repos", "backend", "frontend,marketing"]).unwrap();
    match a {
        CliAction::RepoSetRelatedRepos { name, source } => {
            assert_eq!(name, "backend");
            assert!(matches!(source, ValueSource::Literal(ref s) if s == "frontend,marketing"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parse_repo_set_related_repos_at_file() {
    let a = parse(&["repo", "set-related-repos", "backend", "@./related.txt"]).unwrap();
    match a {
        CliAction::RepoSetRelatedRepos { source, .. } => {
            assert!(matches!(source, ValueSource::File(_)));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_repo_set_name() {
    let a = parse(&["repo", "set-name", "myrepo", "my-new-name"]).unwrap();
    match a {
        CliAction::RepoSetName { name, new_name } => {
            assert_eq!(name, "myrepo");
            assert_eq!(new_name, "my-new-name");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_repo_set_path() {
    let a = parse(&["repo", "set-path", "myrepo", "/srv/mono"]).unwrap();
    match a {
        CliAction::RepoSetPath { name, path } => {
            assert_eq!(name, "myrepo");
            assert_eq!(path, std::path::PathBuf::from("/srv/mono"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[tokio::test]
async fn repo_set_sync_include_stores_paths_and_refuses_ones_outside() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = crate::config::Dirs::for_test(tmp.path());
    let store = crate::data::store::Store::open(&dirs.db_path()).unwrap();
    let id = store
        .add_repo(std::path::Path::new("/tmp/r"), "demo", "")
        .unwrap();
    let set = |v: &str| parse(&["repo", "set-sync-include", "demo", v]).unwrap();
    run_cli(set(".env, conf/local"), &dirs).await.unwrap();
    assert_eq!(store.repo_sync_include(id).unwrap(), [".env", "conf/local"]);
    for bad in ["../x", "/etc/passwd", ".git/config"] {
        assert!(run_cli(set(bad), &dirs).await.is_err(), "{bad}");
    }
    run_cli(set(""), &dirs).await.unwrap();
    assert!(store.repo_sync_include(id).unwrap().is_empty());
}

#[test]
fn parse_repo_set_path_requires_path() {
    assert!(parse(&["repo", "set-path", "myrepo"]).is_err());
}

#[test]
fn parse_repo_edit_related_repos() {
    match parse(&["repo", "edit-related-repos", "backend"]).unwrap() {
        CliAction::RepoEditRelatedRepos { name } => assert_eq!(name, "backend"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_remote_list_no_args() {
    match parse(&["remote"]).unwrap() {
        CliAction::RemoteList => {}
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_remote_run_with_name() {
    match parse(&["remote", "ebenmini"]).unwrap() {
        CliAction::RemoteRun { name } => assert_eq!(name, "ebenmini"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn accepts_remotes_setting_key() {
    assert!(known_setting_key("remotes"));
}

#[test]
fn accepts_shared_hosts_setting_key() {
    assert!(known_setting_key("shared_hosts"));
}

#[test]
fn parses_shared_list_json() {
    match parse(&["shared", "list", "--json"]).unwrap() {
        CliAction::SharedList { json, all, .. } => assert!(json && !all),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_shared_list_all() {
    match parse(&["shared", "list", "--json", "--all"]).unwrap() {
        CliAction::SharedList { json, all, .. } => assert!(json && all),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_shared_list_only() {
    match parse(&["shared", "list", "--json", "--all", "--only", "r/w"]).unwrap() {
        CliAction::SharedList { only, .. } => {
            assert_eq!(only, Some(("r".to_string(), "w".to_string())));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn rejects_shared_list_only_without_a_slash() {
    assert!(parse(&["shared", "list", "--only", "rw"]).is_err());
    assert!(parse(&["shared", "list", "--only"]).is_err());
}

#[test]
fn parses_shared_list_without_json() {
    match parse(&["shared", "list"]).unwrap() {
        CliAction::SharedList { json, all, .. } => assert!(!json && !all),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_shared_list_rejects_unknown_arg() {
    assert!(parse(&["shared", "list", "--bogus"]).is_err());
}

#[test]
fn parses_shared_rejects_unknown_subcommand() {
    assert!(parse(&["shared", "bogus"]).is_err());
    assert!(parse(&["shared"]).is_err());
}

#[test]
fn parses_repo_list_json() {
    assert!(matches!(
        parse(&["repo", "list"]).unwrap(),
        CliAction::RepoList { json: false }
    ));
    assert!(matches!(
        parse(&["repo", "list", "--json"]).unwrap(),
        CliAction::RepoList { json: true }
    ));
    assert!(parse(&["repo", "list", "--bogus"]).is_err());
}

#[test]
fn parses_repo_set_base_branch_literal() {
    match parse(&["repo", "set-base-branch", "demo", "origin/main"]).unwrap() {
        CliAction::RepoSetBaseBranch { name, value } => {
            assert_eq!(name, "demo");
            assert_eq!(value, "origin/main");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_create_minimal() {
    match parse(&["workspace", "create", "backend"]).unwrap() {
        CliAction::WorkspaceCreate {
            repo,
            name,
            yolo,
            shared,
            agent: None,
            prompt,
            start: false,
            json: false,
            continues: None,
            stack_on: None,
            at: None,
            sync: false,
        } => {
            assert_eq!(repo, "backend");
            assert!(name.is_none());
            assert!(!yolo);
            assert!(!shared);
            assert!(prompt.is_none());
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_create_with_name_and_yolo() {
    match parse(&[
        "workspace",
        "create",
        "backend",
        "--name",
        "add-widgets",
        "--yolo",
    ])
    .unwrap()
    {
        CliAction::WorkspaceCreate {
            repo,
            name,
            yolo,
            shared,
            agent: None,
            prompt: None,
            ..
        } => {
            assert_eq!(repo, "backend");
            assert_eq!(name.as_deref(), Some("add-widgets"));
            assert!(yolo);
            assert!(!shared);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// The phone flow: one command creates the workspace AND seeds its
/// agent, so the only thing typed on a phone keyboard is the prompt.
#[test]
fn parses_workspace_create_with_prompt() {
    match parse(&[
        "workspace",
        "create",
        "backend",
        "--prompt",
        "fix the flaky tests",
    ])
    .unwrap()
    {
        CliAction::WorkspaceCreate { repo, prompt, .. } => {
            assert_eq!(repo, "backend");
            assert_eq!(prompt.as_deref(), Some("fix the flaky tests"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// `--prompt` composes with every other create flag — the phone flow
/// still wants `--yolo` and an explicit `--name` sometimes.
#[test]
fn parses_workspace_create_prompt_alongside_other_flags() {
    match parse(&[
        "workspace",
        "create",
        "backend",
        "--name",
        "flaky-tests",
        "--yolo",
        "--agent",
        "claude",
        "--prompt",
        "fix the flaky tests",
    ])
    .unwrap()
    {
        CliAction::WorkspaceCreate {
            repo,
            name,
            yolo,
            shared,
            agent,
            prompt,
            ..
        } => {
            assert_eq!(repo, "backend");
            assert_eq!(name.as_deref(), Some("flaky-tests"));
            assert!(yolo);
            assert!(!shared);
            assert_eq!(agent.as_deref(), Some("claude"));
            assert_eq!(prompt.as_deref(), Some("fix the flaky tests"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

/// A bare `--prompt` must be a usage error rather than silently
/// creating an unseeded workspace the sender believes is running.
#[test]
fn parses_workspace_create_rejects_prompt_without_value() {
    assert!(parse(&["workspace", "create", "backend", "--prompt"]).is_err());
}

#[test]
fn parses_workspace_create_with_shared() {
    let a = parse(&["workspace", "create", "myrepo", "--shared"]).unwrap();
    match a {
        CliAction::WorkspaceCreate { repo, shared, .. } => {
            assert_eq!(repo, "myrepo");
            assert!(shared);
        }
        other => panic!("wrong action: {other:?}"),
    }
}

/// `--start` is what a remote host's picker runs; it implies `--shared`,
/// since only a shared workspace can be started for someone to attach to.
#[test]
fn parses_workspace_create_start_implies_shared() {
    match parse(&["workspace", "create", "myrepo", "--start", "--json"]).unwrap() {
        CliAction::WorkspaceCreate {
            shared,
            start,
            json,
            ..
        } => assert!(shared && start && json),
        other => panic!("wrong action: {other:?}"),
    }
}

#[test]
fn parses_workspace_create_rejects_json_without_start() {
    assert!(parse(&["workspace", "create", "myrepo", "--shared", "--json"]).is_err());
}

#[test]
fn parses_workspace_create_rejects_unknown_arg() {
    assert!(parse(&["workspace", "create", "backend", "--bogus"]).is_err());
}

/// The recovery hint has to be pasteable verbatim, so it must carry the
/// real prompt — not a placeholder — and survive the two things that
/// routinely break a hand-built command line: spaces in a repo name and
/// arbitrary text in a prompt.
#[test]
fn retry_hint_resends_the_actual_prompt() {
    let hint = retry_send_hint("backend", "add-widgets", "fix the flaky tests");
    assert!(
        hint.contains("fix the flaky tests"),
        "must carry the real prompt, not a placeholder: {hint}"
    );
    assert!(
        !hint.contains("\"...\""),
        "a placeholder makes the hint unusable: {hint}"
    );
    assert!(hint.contains("--workspace"), "{hint}");
    assert!(hint.contains("primary"), "{hint}");
}

#[test]
fn retry_hint_quotes_spaces_and_metacharacters() {
    // Repo names may contain spaces — `resolve_workspace_spec` splits on
    // the LAST slash for exactly this reason.
    let spaced = retry_send_hint("meals backend", "add-widgets", "do it");
    assert!(
        spaced.contains("'meals backend/add-widgets'"),
        "a spaced repo name must stay one argument: {spaced}"
    );

    // A prompt is arbitrary text; quotes and shell metacharacters in it
    // must not escape into the command.
    let nasty = retry_send_hint("r", "w", "it's $HOME; rm -rf /");
    let parsed = shlex::split(&nasty).expect("hint must be valid shell");
    assert_eq!(
        parsed.last().map(String::as_str),
        Some("it's $HOME; rm -rf /"),
        "the prompt must round-trip as a single literal argument: {nasty}"
    );
    assert_eq!(
        parsed,
        vec![
            "wsx",
            "agent",
            "send",
            "--workspace",
            "r/w",
            "primary",
            "it's $HOME; rm -rf /"
        ],
        "the hint must parse as exactly the intended argv"
    );
}

fn init_git_repo() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let r = |args: &[&str]| {
        assert!(
            std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    r(&["init", "-q", "-b", "main"]);
    r(&["config", "user.email", "t@e"]);
    r(&["config", "user.name", "t"]);
    r(&["commit", "--allow-empty", "-q", "-m", "init"]);
    dir
}

/// `--prompt` must queue against the workspace it just created, aimed at
/// the primary agent seeded at birth. This is the whole phone flow: the
/// dashboard spawns that agent on demand when it drains the inbox, so a
/// message on the wrong target (or no message at all) is a workspace that
/// silently never starts.
#[tokio::test]
async fn workspace_create_with_prompt_queues_it_to_the_new_primary() {
    use crate::config::Dirs;
    use crate::data::store::Store;
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    let repo_dir = init_git_repo();
    {
        let store = Store::open(&dirs.db_path()).unwrap();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
    }

    let mut env = EnvGuard::new();
    // Point the "is a TUI running" check at an empty scratch dir so the
    // no-dashboard warning path is deterministic regardless of whether
    // this process is itself running under a live wsx dashboard.
    env.set("XDG_RUNTIME_DIR", tmp.path());
    stub_agent_binaries(&mut env);
    env.remove("WSX_AGENT_INSTANCE_ID");

    run_cli(
        CliAction::WorkspaceCreate {
            repo: "demo".to_string(),
            name: Some("seeded".to_string()),
            yolo: false,
            shared: false,
            agent: None,
            prompt: Some("fix the flaky tests".to_string()),
            start: false,
            json: false,
            continues: None,
            stack_on: None,
            at: None,
            sync: false,
        },
        &dirs,
    )
    .await
    .unwrap();

    let store = Store::open(&dirs.db_path()).unwrap();
    let ws = store
        .repos()
        .unwrap()
        .into_iter()
        .flat_map(|r| store.workspaces(r.id).unwrap())
        .find(|w| w.name == "seeded")
        .expect("workspace must exist");
    let primary = store
        .primary_instance_id(ws.id)
        .unwrap()
        .expect("create seeds a primary agent at birth");

    let queued = store.undelivered_messages().unwrap();
    assert_eq!(queued.len(), 1, "exactly one seeded prompt");
    assert_eq!(queued[0].workspace_id, ws.id);
    assert_eq!(
        queued[0].target_agent_id, primary,
        "must target the new workspace's primary agent"
    );
    assert_eq!(queued[0].body, "fix the flaky tests");
}

fn create_with_prompt(name: &str, prompt: &str) -> CliAction {
    CliAction::WorkspaceCreate {
        repo: "demo".to_string(),
        name: Some(name.to_string()),
        yolo: false,
        shared: false,
        agent: None,
        prompt: Some(prompt.to_string()),
        start: false,
        json: false,
        continues: None,
        stack_on: None,
        at: None,
        sync: false,
    }
}

/// The dashboard reads the queue from its own connection while the CLI is
/// still running setup, so the prompt must already be there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_create_queues_the_prompt_before_setup_finishes() {
    use crate::config::Dirs;
    use crate::data::store::{SetupStatus, Store};
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    let repo_dir = init_git_repo();
    let gate = tmp.path().join("gate");
    {
        let store = Store::open(&dirs.db_path()).unwrap();
        let id = crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
        let script = format!("while [ ! -f '{}' ]; do sleep 0.05; done", gate.display());
        store.set_repo_setup_script(id, Some(&script)).unwrap();
    }
    let mut env = EnvGuard::new();
    env.set("XDG_RUNTIME_DIR", tmp.path());
    stub_agent_binaries(&mut env);
    env.remove("WSX_AGENT_INSTANCE_ID");

    let db = dirs.db_path();
    let watcher = tokio::spawn(async move {
        let store = Store::open(&db).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let running = |store: &Store| {
            store.repos().unwrap().iter().any(|r| {
                let rows = store.workspaces(r.id).unwrap();
                rows.iter().any(|w| w.setup_status == SetupStatus::Running)
            })
        };
        while !running(&store) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(running(&store), "setup never started");
        let bodies: Vec<String> = store
            .undelivered_messages()
            .unwrap()
            .into_iter()
            .map(|m| m.body)
            .collect();
        std::fs::write(&gate, "").unwrap();
        bodies
    });
    run_cli(create_with_prompt("early", "start now"), &dirs)
        .await
        .unwrap();
    assert_eq!(watcher.await.unwrap(), ["start now"]);
}

/// An agent the dashboard can't start gets no prompt, but the workspace is
/// still created (the warning carries a retry command).
#[tokio::test]
async fn workspace_create_with_a_missing_agent_creates_without_the_prompt() {
    use crate::config::Dirs;
    use crate::data::store::Store;
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    let repo_dir = init_git_repo();
    {
        let store = Store::open(&dirs.db_path()).unwrap();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
    }
    let mut env = EnvGuard::new();
    env.set("XDG_RUNTIME_DIR", tmp.path());
    env.set("WSX_CLAUDE_BIN", "/nonexistent/wsx-test-bin-does-not-exist");
    env.remove("WSX_AGENT_INSTANCE_ID");

    run_cli(create_with_prompt("noagent", "hello"), &dirs)
        .await
        .unwrap();
    let store = Store::open(&dirs.db_path()).unwrap();
    let names: Vec<String> = store
        .repos()
        .unwrap()
        .into_iter()
        .flat_map(|r| store.workspaces(r.id).unwrap())
        .map(|w| w.name)
        .collect();
    assert_eq!(names, ["noagent"]);
    assert!(store.undelivered_messages().unwrap().is_empty());
}

/// Without `--prompt`, create must not invent an inbox message —
/// otherwise every plain `workspace create` would wake an agent.
#[tokio::test]
async fn workspace_create_without_prompt_queues_nothing() {
    use crate::config::Dirs;
    use crate::data::store::Store;
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    let repo_dir = init_git_repo();
    {
        let store = Store::open(&dirs.db_path()).unwrap();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
    }

    let mut env = EnvGuard::new();
    env.set("XDG_RUNTIME_DIR", tmp.path());
    env.remove("WSX_AGENT_INSTANCE_ID");

    run_cli(
        CliAction::WorkspaceCreate {
            repo: "demo".to_string(),
            name: Some("quiet".to_string()),
            yolo: false,
            shared: false,
            agent: None,
            prompt: None,
            start: false,
            json: false,
            continues: None,
            stack_on: None,
            at: None,
            sync: false,
        },
        &dirs,
    )
    .await
    .unwrap();

    let store = Store::open(&dirs.db_path()).unwrap();
    assert!(
        store.undelivered_messages().unwrap().is_empty(),
        "a create without --prompt must leave the inbox untouched"
    );
}

use crate::pty::session::AgentKind;

fn parent_ws(yolo: bool, agent: AgentKind) -> crate::data::store::Workspace {
    use crate::data::store::{RepoId, SetupStatus, Workspace, WorkspaceId, WorkspaceState};
    Workspace {
        id: WorkspaceId(1),
        repo_id: RepoId(1),
        name: "parent".into(),
        branch: "x/parent".into(),
        worktree_path: std::path::PathBuf::from("/tmp/p"),
        state: WorkspaceState::Ready,
        setup_status: SetupStatus::Ok,
        created_at: 0,
        yolo,
        agent,
        shared: false,
        name_color: None,
        tags: Vec::new(),
    }
}

#[test]
fn create_flags_without_parent_keep_todays_defaults() {
    assert_eq!(
        effective_create_flags(false, None, None, AgentKind::Claude),
        (false, AgentKind::Claude)
    );
    assert_eq!(
        effective_create_flags(true, Some("pi"), None, AgentKind::Claude),
        (true, AgentKind::Pi)
    );
}

#[test]
fn create_flags_without_parent_fall_back_to_coding_agent_setting() {
    assert_eq!(
        effective_create_flags(false, None, None, AgentKind::Codex),
        (false, AgentKind::Codex)
    );
}

#[test]
fn create_flags_inherit_yolo_and_agent_from_parent() {
    let parent = parent_ws(true, AgentKind::Pi);
    assert_eq!(
        effective_create_flags(false, None, Some(&parent), AgentKind::Claude),
        (true, AgentKind::Pi)
    );
}

#[test]
fn create_flags_parent_agent_beats_coding_agent_setting() {
    let parent = parent_ws(false, AgentKind::Pi);
    assert_eq!(
        effective_create_flags(false, None, Some(&parent), AgentKind::Codex),
        (false, AgentKind::Pi)
    );
}

#[test]
fn create_flags_explicit_agent_beats_parent() {
    let parent = parent_ws(false, AgentKind::Pi);
    assert_eq!(
        effective_create_flags(false, Some("codex"), Some(&parent), AgentKind::Claude),
        (false, AgentKind::Codex)
    );
}

#[test]
fn create_flags_explicit_yolo_ors_with_parent() {
    let parent = parent_ws(false, AgentKind::Claude);
    assert_eq!(
        effective_create_flags(true, None, Some(&parent), AgentKind::Claude),
        (true, AgentKind::Claude)
    );
}

#[test]
fn create_flags_non_yolo_claude_parent_matches_defaults() {
    let parent = parent_ws(false, AgentKind::Claude);
    assert_eq!(
        effective_create_flags(false, None, Some(&parent), AgentKind::Claude),
        (false, AgentKind::Claude)
    );
}

#[test]
fn parses_workspace_list_no_filter() {
    match parse(&["workspace", "list"]).unwrap() {
        CliAction::WorkspaceList { repo, json: false } => assert!(repo.is_none()),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_list_with_repo_filter() {
    match parse(&["workspace", "list", "backend"]).unwrap() {
        CliAction::WorkspaceList { repo, json: false } => {
            assert_eq!(repo.as_deref(), Some("backend"))
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_path() {
    match parse(&["workspace", "path", "backend", "add-widgets"]).unwrap() {
        CliAction::WorkspacePath { repo, name } => {
            assert_eq!(repo, "backend");
            assert_eq!(name, "add-widgets");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_rename() {
    match parse(&["workspace", "rename", "backend", "old-slug", "new-slug"]).unwrap() {
        CliAction::WorkspaceRename {
            repo,
            name,
            new_name,
        } => {
            assert_eq!(repo, "backend");
            assert_eq!(name, "old-slug");
            assert_eq!(new_name, "new-slug");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_archive_minimal() {
    match parse(&["workspace", "archive", "backend", "add-widgets"]).unwrap() {
        CliAction::WorkspaceArchive {
            repo,
            name,
            keep_worktree,
            force_delete_branch,
        } => {
            assert_eq!(repo, "backend");
            assert_eq!(name, "add-widgets");
            assert!(!keep_worktree);
            assert!(!force_delete_branch);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_archive_with_flags() {
    match parse(&[
        "workspace",
        "archive",
        "backend",
        "add-widgets",
        "--keep-worktree",
        "--force-delete-branch",
    ])
    .unwrap()
    {
        CliAction::WorkspaceArchive {
            keep_worktree,
            force_delete_branch,
            ..
        } => {
            assert!(keep_worktree);
            assert!(force_delete_branch);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_share() {
    match parse(&["workspace", "share", "backend", "add-widgets"]).unwrap() {
        CliAction::WorkspaceShare {
            repo,
            name,
            shared,
            restart,
            json,
        } => {
            assert_eq!(repo, "backend");
            assert_eq!(name, "add-widgets");
            assert!(shared && !restart && !json);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_unshare() {
    match parse(&["workspace", "unshare", "backend", "add-widgets"]).unwrap() {
        CliAction::WorkspaceShare {
            repo, name, shared, ..
        } => {
            assert_eq!(repo, "backend");
            assert_eq!(name, "add-widgets");
            assert!(!shared);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_share_restart_json() {
    match parse(&["workspace", "share", "r", "w", "--restart", "--json"]).unwrap() {
        CliAction::WorkspaceShare {
            shared,
            restart,
            json,
            ..
        } => assert!(shared && restart && json),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_workspace_share_rejects_bad_flags() {
    // --json alone would print nothing machine-readable.
    assert!(parse(&["workspace", "share", "r", "w", "--json"]).is_err());
    assert!(parse(&["workspace", "share", "r", "w", "--bogus"]).is_err());
    // Restarting is a share-only notion.
    assert!(parse(&["workspace", "unshare", "r", "w", "--restart"]).is_err());
}

#[test]
fn parses_workspace_rejects_unknown_subcommand() {
    assert!(parse(&["workspace", "bogus"]).is_err());
}

#[test]
fn parses_setup_install_skill() {
    match parse(&["setup", "install-skill"]).unwrap() {
        CliAction::SetupInstallSkill => {}
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_setup_rejects_unknown_subcommand() {
    assert!(parse(&["setup", "bogus"]).is_err());
    assert!(parse(&["setup"]).is_err());
}

#[test]
fn parses_repo_set_base_branch_empty_value() {
    match parse(&["repo", "set-base-branch", "demo", ""]).unwrap() {
        CliAction::RepoSetBaseBranch { name, value } => {
            assert_eq!(name, "demo");
            assert_eq!(value, "");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn detail_bar_config_seed_returns_pretty_default_when_empty() {
    let seed = crate::config::settings::detail_bar_config_seed_for_empty();
    // Sanity: round-trips to default config.
    let parsed: crate::config::detail_bar_config::DetailBarConfig =
        serde_json::from_str(&seed).unwrap();
    assert_eq!(
        parsed,
        crate::config::detail_bar_config::DetailBarConfig::default()
    );
    // Pretty-printed: contains newlines.
    assert!(seed.contains('\n'));
}

#[test]
fn detail_bar_config_validate_rejects_malformed() {
    let result = crate::config::settings::detail_bar_config_validate_and_normalize("{not json");
    assert!(result.is_err());
}

#[test]
fn detail_bar_config_validate_clamps_out_of_range() {
    let json = r#"{"height": {"percent": 200}}"#;
    let normalized =
        crate::config::settings::detail_bar_config_validate_and_normalize(json).unwrap();
    let parsed: crate::config::detail_bar_config::DetailBarConfig =
        serde_json::from_str(&normalized).unwrap();
    assert_eq!(parsed.height.percent, 80);
}

#[test]
fn detail_bar_config_validate_accepts_partial() {
    let json = r#"{"visible": false}"#;
    let normalized =
        crate::config::settings::detail_bar_config_validate_and_normalize(json).unwrap();
    let parsed: crate::config::detail_bar_config::DetailBarConfig =
        serde_json::from_str(&normalized).unwrap();
    assert!(!parsed.visible);
    assert_eq!(parsed.height.percent, 30);
}

#[test]
fn detail_bar_config_default_seed_round_trips() {
    use crate::config::detail_bar_config::DetailBarConfig;
    let seed =
        serde_json::to_string_pretty(&DetailBarConfig::default()).expect("serialize default");
    let parsed: DetailBarConfig =
        serde_json::from_str(&seed).expect("seed must parse with new schema");
    assert_eq!(parsed, DetailBarConfig::default());
    // Spot-check: a single row uses `containers`, not `sections`.
    assert!(seed.contains("\"containers\""));
    assert!(!seed.contains("\"sections\""));
}

#[test]
fn process_doctrine_is_a_known_setting() {
    assert!(known_setting_key("process_doctrine"));
    assert!(known_setting_key("process_doctrine_extra"));
}

#[test]
fn parses_agent_send_joins_prompt() {
    match parse(&["agent", "send", "claude#2", "hello", "there"]).unwrap() {
        CliAction::AgentSend {
            target,
            body,
            workspace,
        } => {
            assert_eq!(target, "claude#2");
            assert_eq!(body, MessageBody::Inline("hello there".into()));
            assert_eq!(workspace, None, "no flag → current workspace");
        }
        other => panic!("expected AgentSend, got {other:?}"),
    }
}

#[test]
fn workspace_create_accepts_every_agent_kind() {
    use crate::pty::session::AgentKind;
    for k in AgentKind::ALL {
        let name = k.display_name();
        assert!(
            parse(&["workspace", "create", "myrepo", "--agent", name]).is_ok(),
            "--agent {name} must be accepted"
        );
    }
    assert!(parse(&["workspace", "create", "myrepo", "--agent", "bogus"]).is_err());
}

#[test]
fn parses_agent_list_and_add() {
    assert!(matches!(
        parse(&["agent", "list"]).unwrap(),
        CliAction::AgentList {
            workspace: None,
            json: false
        }
    ));
    assert!(matches!(
        parse(&["agent", "add", "codex"]).unwrap(),
        CliAction::AgentAdd { .. }
    ));
    assert!(parse(&["agent", "add", "bogus"]).is_err());
}

#[test]
fn detail_bar_config_validate_truncates_too_many_containers() {
    let raw = serde_json::json!({
        "containers": [
            ["a"], ["b"], ["c"], ["d"], ["e"], ["f"]
        ]
    })
    .to_string();
    let normalized = crate::config::settings::detail_bar_config_validate_and_normalize(&raw)
        .expect("valid JSON should normalize");
    // Truncation happens inside sanitize(); the normalized blob
    // should round-trip to exactly 4 containers.
    let parsed: crate::config::detail_bar_config::DetailBarConfig =
        serde_json::from_str(&normalized).expect("re-parse normalized");
    assert_eq!(parsed.rows[0].len(), 4);
}

#[test]
fn report_cli_error_formats_usage_block() {
    let e = Error::Usage {
        group: Some("agent"),
        msg: "agent send needs <label> <message...>".into(),
    };
    let s = report_cli_error(&e);
    assert!(s.starts_with("error: agent send needs"));
    assert!(s.contains("send [--workspace <repo>/<slug>"));
}

#[test]
fn report_cli_error_falls_back_for_other_errors() {
    let e = Error::UserInput("unknown setting key: nope".into());
    let s = report_cli_error(&e);
    assert!(s.contains("unknown setting key: nope"));
}

#[test]
fn unknown_subcommand_messages_are_clean() {
    // No Debug-formatted Option (`None` / `Some("..")`) leaking into user text.
    let missing = match parse(&["workspace"]) {
        Err(e) => e.to_string(),
        _ => panic!("expected error"),
    };
    assert_eq!(missing, "missing workspace command");
    let unknown = match parse(&["workspace", "bogus"]) {
        Err(e) => e.to_string(),
        _ => panic!("expected error"),
    };
    assert_eq!(unknown, "unknown workspace command: bogus");
    assert!(!missing.contains("None"));
    assert!(!unknown.contains("Some("));
}

#[test]
fn registry_matches_dispatched_groups() {
    // Every group the dispatcher accepts must have a help entry, and every
    // help entry must be a real group. Update BOTH when adding a command group.
    let dispatched = [
        "new",
        "mobile",
        "workspace",
        "agent",
        "repo",
        "config",
        "remote",
        "shared",
        "setup",
        "status",
        "recap",
        "series",
        "stack",
        "context",
        "waybar",
        "desktop",
        "menubar",
        "theme",
    ];
    let registry: Vec<&str> = GROUPS.iter().map(|g| g.name).collect();
    for d in dispatched {
        assert!(
            registry.contains(&d),
            "group `{d}` dispatched but missing from GROUPS"
        );
    }
    for r in &registry {
        assert!(
            dispatched.contains(r),
            "group `{r}` in GROUPS but not dispatched"
        );
    }
}

#[test]
fn parses_status_set_with_message() {
    let a = parse_args(
        [
            "wsx",
            "status",
            "set",
            "blocked",
            "--message",
            "need a decision",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    )
    .unwrap();
    match a {
        CliAction::StatusSet { state, message, .. } => {
            assert_eq!(state, "blocked");
            assert_eq!(message.as_deref(), Some("need a decision"));
        }
        other => panic!("expected StatusSet, got {other:?}"),
    }
}

#[test]
fn parses_status_set_without_message() {
    let a = parse_args(
        ["wsx", "status", "set", "working"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    )
    .unwrap();
    match a {
        CliAction::StatusSet { state, message, .. } => {
            assert_eq!(state, "working");
            assert_eq!(message, None);
        }
        other => panic!("expected StatusSet, got {other:?}"),
    }
}

#[test]
fn parses_status_clear_and_from_hook() {
    assert!(matches!(
        parse_args(
            ["wsx", "status", "clear"]
                .iter()
                .map(|s| s.to_string())
                .collect()
        )
        .unwrap(),
        CliAction::StatusClear
    ));
    assert!(matches!(
        parse_args(
            ["wsx", "status", "from-hook"]
                .iter()
                .map(|s| s.to_string())
                .collect()
        )
        .unwrap(),
        CliAction::StatusFromHook { agent: None }
    ));
    match parse_args(
        ["wsx", "status", "from-hook", "--agent", "claude"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    )
    .unwrap()
    {
        CliAction::StatusFromHook { agent } => assert_eq!(agent.as_deref(), Some("claude")),
        other => panic!("expected StatusFromHook, got {other:?}"),
    }
}

#[test]
fn parse_status_from_notify_captures_agent_and_payload() {
    match parse_args(
        [
            "wsx",
            "status",
            "from-notify",
            "--agent",
            "codex",
            "{\"type\":\"agent-turn-complete\"}",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    )
    .unwrap()
    {
        CliAction::StatusFromNotify { agent, payload } => {
            assert_eq!(agent.as_deref(), Some("codex"));
            assert_eq!(
                payload.as_deref(),
                Some("{\"type\":\"agent-turn-complete\"}")
            );
        }
        other => panic!("expected StatusFromNotify, got {other:?}"),
    }
}

#[test]
fn parse_status_from_notify_with_no_args_is_all_none() {
    match parse_args(
        ["wsx", "status", "from-notify"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    )
    .unwrap()
    {
        CliAction::StatusFromNotify { agent, payload } => {
            assert!(agent.is_none());
            assert!(payload.is_none());
        }
        other => panic!("expected StatusFromNotify, got {other:?}"),
    }
}

/// A status hook exits 0 even when the store cannot be opened (on a slow
/// disk: "database is locked"), so it never shows as an error in the agent's
/// chat. Any other command still reports the failure.
#[tokio::test]
async fn status_hooks_succeed_when_the_store_cannot_be_opened() {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = crate::config::Dirs::for_test(tmp.path());
    // A directory where the database file belongs makes every open fail.
    std::fs::create_dir_all(dirs.db_path()).unwrap();

    run_cli(CliAction::StatusFromHook { agent: None }, &dirs)
        .await
        .unwrap();
    run_cli(
        CliAction::StatusFromNotify {
            agent: Some("codex".into()),
            payload: Some(r#"{"type":"agent-turn-complete"}"#.into()),
        },
        &dirs,
    )
    .await
    .unwrap();
    assert!(
        run_cli(CliAction::RepoList { json: false }, &dirs)
            .await
            .is_err()
    );
}

#[test]
fn status_set_message_without_value_is_usage_error() {
    let err = parse_args(
        ["wsx", "status", "set", "working", "--message"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Usage { .. }), "got {err:?}");
}

#[test]
fn parses_status_set_with_recap_flags() {
    match parse(&[
        "status",
        "set",
        "working",
        "-m",
        "running tests",
        "--state",
        "tests running",
        "--next-short",
        "fix flake",
    ])
    .unwrap()
    {
        CliAction::StatusSet {
            state,
            message,
            recap,
        } => {
            assert_eq!(state, "working");
            assert_eq!(message.as_deref(), Some("running tests"));
            assert_eq!(recap.state.as_deref(), Some("tests running"));
            assert_eq!(recap.next_short.as_deref(), Some("fix flake"));
            assert_eq!(recap.goal, None);
        }
        other => panic!("expected StatusSet, got {other:?}"),
    }
    assert!(parse(&["status", "set", "working", "--goal"]).is_err());
    assert!(parse(&["status", "set", "working", "--bogus", "x"]).is_err());
}

/// A scratch `Dirs` whose DB holds one repo `r` with one workspace `ws`
/// (plus its primary agent), and an env pointing `resolve_current_workspace`
/// at it. The guard must outlive the `run_cli` calls.
fn seed_current_workspace() -> (
    tempfile::TempDir,
    crate::config::Dirs,
    crate::data::store::WorkspaceId,
    crate::test_support::EnvGuard,
) {
    use crate::data::store::{NewWorkspace, Store};
    use crate::pty::session::AgentKind;
    let tmp = tempfile::tempdir().unwrap();
    let dirs = crate::config::Dirs::for_test(tmp.path());
    let ws = {
        let store = Store::open(&dirs.db_path()).unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "ws",
                branch: "wsx/ws",
                worktree_path: std::path::Path::new("/tmp/r/ws"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Claude, 1).unwrap();
        ws
    };
    let mut env = crate::test_support::EnvGuard::new();
    env.set("WSX_WORKSPACE_ID", ws.0.to_string());
    env.set("XDG_RUNTIME_DIR", tmp.path());
    stub_agent_binaries(&mut env);
    env.remove("WSX_AGENT_INSTANCE_ID");
    (tmp, dirs, ws, env)
}

#[tokio::test]
async fn status_set_with_recap_flags_updates_both() {
    use crate::data::store::{ReportedState, Store};
    let (_tmp, dirs, ws, _env) = seed_current_workspace();
    {
        let store = Store::open(&dirs.db_path()).unwrap();
        store
            .set_workspace_recap(ws, Some("the goal"), Some("old"), None, None, None, None)
            .unwrap();
    }
    let action = parse(&[
        "status",
        "set",
        "blocked",
        "--message",
        "need a call",
        "--state",
        "new",
        "--state-short",
        "new-short",
    ])
    .unwrap();
    run_cli(action, &dirs).await.unwrap();

    let store = Store::open(&dirs.db_path()).unwrap();
    let status = store.workspace_status(ws).unwrap().unwrap();
    assert_eq!(status.state, ReportedState::Blocked);
    assert_eq!(status.message.as_deref(), Some("need a call"));
    let recap = store.workspace_recap(ws).unwrap().unwrap();
    assert_eq!(recap.state.as_deref(), Some("new"));
    assert_eq!(recap.state_short.as_deref(), Some("new-short"));
    assert_eq!(
        recap.goal.as_deref(),
        Some("the goal"),
        "fields not passed must be left alone, as with `recap set`"
    );
}

#[tokio::test]
async fn status_set_without_recap_flags_leaves_recap_absent() {
    use crate::data::store::Store;
    let (_tmp, dirs, ws, _env) = seed_current_workspace();
    run_cli(parse(&["status", "set", "working"]).unwrap(), &dirs)
        .await
        .unwrap();
    let store = Store::open(&dirs.db_path()).unwrap();
    assert!(store.workspace_recap(ws).unwrap().is_none());
}

#[test]
fn bare_status_and_recap_are_show_for_the_current_workspace() {
    assert!(matches!(
        parse(&["status"]).unwrap(),
        CliAction::StatusShow {
            workspace: None,
            json: false
        }
    ));
    assert!(matches!(
        parse(&["recap"]).unwrap(),
        CliAction::RecapShow {
            workspace: None,
            json: false
        }
    ));
}

#[tokio::test]
async fn bare_status_dispatches_against_the_current_workspace() {
    use crate::data::store::{ReportedState, Store};
    let (_tmp, dirs, ws, _env) = seed_current_workspace();
    // No status yet: a read, not an error.
    run_cli(parse(&["status"]).unwrap(), &dirs).await.unwrap();
    Store::open(&dirs.db_path())
        .unwrap()
        .set_workspace_status(ws, ReportedState::Working, Some("x"), "model")
        .unwrap();
    run_cli(parse(&["status"]).unwrap(), &dirs).await.unwrap();
    run_cli(parse(&["recap"]).unwrap(), &dirs).await.unwrap();
}

#[test]
fn status_from_hook_agent_without_value_is_usage_error() {
    let err = parse_args(
        ["wsx", "status", "from-hook", "--agent"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
    )
    .unwrap_err();
    assert!(matches!(err, Error::Usage { .. }), "got {err:?}");
}

#[test]
fn parses_recap_set_with_all_flags() {
    let a = parse(&[
        "recap",
        "set",
        "--goal",
        "fix auth",
        "--state",
        "tests failing",
        "--next",
        "debug",
    ])
    .unwrap();
    match a {
        CliAction::RecapSet {
            goal, state, next, ..
        } => {
            assert_eq!(goal.as_deref(), Some("fix auth"));
            assert_eq!(state.as_deref(), Some("tests failing"));
            assert_eq!(next.as_deref(), Some("debug"));
        }
        other => panic!("expected RecapSet, got {other:?}"),
    }
}

#[test]
fn parses_recap_set_partial() {
    let a = parse(&["recap", "set", "--state", "tests green"]).unwrap();
    match a {
        CliAction::RecapSet {
            goal, state, next, ..
        } => {
            assert_eq!(goal, None);
            assert_eq!(state.as_deref(), Some("tests green"));
            assert_eq!(next, None);
        }
        other => panic!("expected RecapSet, got {other:?}"),
    }
}

#[test]
fn recap_set_requires_at_least_one_flag() {
    assert!(parse(&["recap", "set"]).is_err());
}

#[test]
fn recap_set_rejects_unknown_flag() {
    assert!(parse(&["recap", "set", "--bogus", "x"]).is_err());
}

#[test]
fn parses_recap_set_short_forms() {
    let a = parse(&[
        "recap",
        "set",
        "--goal-short",
        "Audit V2 invoices, CV-04964",
        "--state-short",
        "3/12 done",
        "--next-short",
        "fix drift calc",
    ])
    .unwrap();
    match a {
        CliAction::RecapSet {
            goal,
            goal_short,
            state_short,
            next_short,
            ..
        } => {
            assert_eq!(goal, None);
            assert_eq!(goal_short.as_deref(), Some("Audit V2 invoices, CV-04964"));
            assert_eq!(state_short.as_deref(), Some("3/12 done"));
            assert_eq!(next_short.as_deref(), Some("fix drift calc"));
        }
        other => panic!("expected RecapSet, got {other:?}"),
    }
}

#[test]
fn recap_set_short_flag_alone_satisfies_at_least_one() {
    assert!(parse(&["recap", "set", "--goal-short", "x"]).is_ok());
}

#[test]
fn parses_recap_show_and_clear() {
    assert!(matches!(
        parse(&["recap", "show"]).unwrap(),
        CliAction::RecapShow {
            workspace: None,
            json: false
        }
    ));
    assert!(matches!(
        parse(&["recap", "clear"]).unwrap(),
        CliAction::RecapClear
    ));
}

#[test]
fn parses_context_show_and_write() {
    assert!(matches!(
        parse(&["context", "show"]).unwrap(),
        CliAction::ContextShow { workspace: None }
    ));
    assert!(matches!(
        parse(&["context", "write"]).unwrap(),
        CliAction::ContextWrite
    ));
}

#[test]
fn context_rejects_missing_unknown_and_trailing_args() {
    assert!(parse(&["context"]).is_err());
    assert!(parse(&["context", "bogus"]).is_err());
    assert!(parse(&["context", "show", "extra"]).is_err());
    assert!(parse(&["context", "write", "--workspace", "r/s"]).is_err());
}

#[test]
fn parses_waybar_commands() {
    assert!(matches!(
        parse(&["waybar", "status"]),
        Ok(CliAction::WaybarStatus)
    ));
    assert!(matches!(
        parse(&["waybar", "menu"]),
        Ok(CliAction::WaybarMenu)
    ));
    match parse(&["waybar", "jump", "meals backend", "api-fix"]) {
        Ok(CliAction::WaybarJump { repo, slug }) => {
            assert_eq!(repo, "meals backend");
            assert_eq!(slug, "api-fix");
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert!(parse(&["waybar", "jump", "onlyrepo"]).is_err());
    assert!(parse(&["waybar", "bogus"]).is_err());
    assert!(parse(&["waybar"]).is_err());
}

#[test]
fn parses_waybar_menu_entries_and_refresh_prs() {
    assert!(matches!(
        parse(&["waybar", "menu-entries"]),
        Ok(CliAction::WaybarMenuEntries)
    ));
    assert!(matches!(
        parse(&["waybar", "menu-entries", "--json"]),
        Ok(CliAction::WaybarMenuEntries)
    ));
    assert!(matches!(
        parse(&["waybar", "refresh-prs"]),
        Ok(CliAction::WaybarRefreshPrs)
    ));
}

#[test]
fn parses_setup_waybar() {
    assert!(matches!(
        parse(&["setup", "waybar"]),
        Ok(CliAction::SetupWaybar)
    ));
}

#[test]
fn parses_desktop_commands() {
    assert!(matches!(
        parse(&["desktop", "status"]),
        Ok(CliAction::DesktopStatus)
    ));
    match parse(&["desktop", "jump", "meals backend", "api-fix"]) {
        Ok(CliAction::DesktopJump { repo, slug }) => {
            assert_eq!(repo, "meals backend");
            assert_eq!(slug, "api-fix");
        }
        other => panic!("{other:?}"),
    }
    assert!(parse(&["desktop", "jump", "onlyrepo"]).is_err());
    assert!(parse(&["desktop", "bogus"]).is_err());
    assert!(parse(&["desktop"]).is_err());
}

#[test]
fn desktop_group_help_renders() {
    let h = render_group_help("desktop");
    assert!(h.contains("wsx desktop —"));
    assert!(h.contains("status"));
    assert!(h.contains("jump <repo> <slug>"));
}

#[test]
fn parses_setup_plasma() {
    assert!(matches!(
        parse(&["setup", "plasma"]),
        Ok(CliAction::SetupPlasma)
    ));
}

#[test]
fn waybar_group_help_renders() {
    let h = render_group_help("waybar");
    assert!(h.contains("wsx waybar —"));
    assert!(h.contains("status"));
    assert!(h.contains("jump <repo> <slug>"));
}

#[test]
fn parses_menubar_commands() {
    assert!(matches!(
        parse(&["menubar", "plugin"]),
        Ok(CliAction::MenubarPlugin)
    ));
    match parse(&["menubar", "jump", "meals backend", "api-fix"]) {
        Ok(CliAction::MenubarJump { repo, slug }) => {
            assert_eq!(repo, "meals backend");
            assert_eq!(slug, "api-fix");
        }
        other => panic!("{other:?}"),
    }
    match parse(&["menubar", "copy-path", "r", "s"]) {
        Ok(CliAction::MenubarCopyPath { repo, slug }) => {
            assert_eq!(repo, "r");
            assert_eq!(slug, "s");
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        parse(&["menubar", "refresh"]),
        Ok(CliAction::MenubarRefresh)
    ));
    assert!(parse(&["menubar", "jump", "onlyrepo"]).is_err());
    assert!(parse(&["menubar", "bogus"]).is_err());
    assert!(parse(&["menubar"]).is_err());
}

#[test]
fn parses_setup_menubar() {
    assert!(matches!(
        parse(&["setup", "menubar"]),
        Ok(CliAction::SetupMenubar)
    ));
}

#[test]
fn menubar_group_help_renders() {
    let h = render_group_help("menubar");
    assert!(h.contains("wsx menubar —"));
    assert!(h.contains("plugin"));
    assert!(h.contains("copy-path"));
}

#[test]
fn resolve_current_instance_requires_env_id_in_the_same_workspace() {
    use crate::data::store::{NewWorkspace, Store};
    use crate::pty::session::AgentKind;
    use crate::test_support::EnvGuard;

    let store = Store::open_in_memory().unwrap();
    let repo = store
        .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
        .unwrap();
    let mk = |name: &str| {
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name,
                branch: &format!("wsx/{name}"),
                worktree_path: std::path::Path::new("/tmp/r").join(name).as_path(),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, AgentKind::Claude, 1).unwrap();
        ws
    };
    let ws_a = mk("a");
    let ws_b = mk("b");
    let peer = store.add_workspace_agent(ws_a, AgentKind::Claude).unwrap();

    let mut env = EnvGuard::new();

    env.remove("WSX_AGENT_INSTANCE_ID");
    assert_eq!(
        resolve::resolve_current_instance(&store, ws_a, AgentKind::Claude),
        None
    );

    env.set("WSX_AGENT_INSTANCE_ID", peer.id.0.to_string());
    assert_eq!(
        resolve::resolve_current_instance(&store, ws_a, AgentKind::Claude),
        Some(peer.id),
        "a peer's hook attributes to the peer, never the primary"
    );
    assert_eq!(
        resolve::resolve_current_instance(&store, ws_b, AgentKind::Claude),
        None,
        "an instance attached elsewhere is not this workspace's"
    );

    assert_eq!(
        resolve::resolve_current_instance(&store, ws_a, AgentKind::Codex),
        None,
        "a hook speaking for another harness is not this instance's"
    );

    env.set("WSX_AGENT_INSTANCE_ID", "garbage");
    assert_eq!(
        resolve::resolve_current_instance(&store, ws_a, AgentKind::Claude),
        None
    );
    env.set("WSX_AGENT_INSTANCE_ID", "999999");
    assert_eq!(
        resolve::resolve_current_instance(&store, ws_a, AgentKind::Claude),
        None
    );
}

#[test]
fn parses_theme_subcommands() {
    assert!(matches!(
        parse(&["theme", "path"]).unwrap(),
        CliAction::ThemePath
    ));
    assert!(matches!(
        parse(&["theme", "init"]).unwrap(),
        CliAction::ThemeInit
    ));
    match parse(&["theme", "check"]).unwrap() {
        CliAction::ThemeCheck { path } => assert!(path.is_none()),
        other => panic!("{other:?}"),
    }
    match parse(&["theme", "check", "/tmp/t.toml"]).unwrap() {
        CliAction::ThemeCheck { path } => {
            assert_eq!(path.as_deref(), Some(std::path::Path::new("/tmp/t.toml")))
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn theme_usage_errors_are_tagged_with_the_group() {
    for args in [&["theme"][..], &["theme", "bogus"][..]] {
        match parse(args).unwrap_err() {
            Error::Usage { group, .. } => assert_eq!(group, Some("theme")),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn read_commands_take_an_optional_workspace_flag() {
    let spec = || Some("meals backend/api-fix".to_string());
    assert!(matches!(
        parse(&["agent", "list"]).unwrap(),
        CliAction::AgentList {
            workspace: None,
            json: false
        }
    ));
    assert!(matches!(
        parse(&["agent", "list", "--workspace", "meals backend/api-fix"]).unwrap(),
        CliAction::AgentList { workspace, json: false } if workspace == spec()
    ));
    assert!(matches!(
        parse(&["status", "show"]).unwrap(),
        CliAction::StatusShow {
            workspace: None,
            json: false
        }
    ));
    assert!(matches!(
        parse(&["status", "show", "--workspace", "meals backend/api-fix"]).unwrap(),
        CliAction::StatusShow { workspace, json: false } if workspace == spec()
    ));
    assert!(matches!(
        parse(&["recap", "show", "--workspace", "meals backend/api-fix"]).unwrap(),
        CliAction::RecapShow { workspace, json: false } if workspace == spec()
    ));
    assert!(matches!(
        parse(&["context", "show", "--workspace", "meals backend/api-fix"]).unwrap(),
        CliAction::ContextShow { workspace } if workspace == spec()
    ));
    assert!(matches!(
        parse(&["context", "show"]).unwrap(),
        CliAction::ContextShow { workspace: None }
    ));
}

#[test]
fn read_command_flags_reject_junk() {
    for args in [
        &["agent", "list", "--workspace"][..],
        &["status", "show", "extra"][..],
        &["recap", "show", "--wat"][..],
        &["context", "show", "--workspace"][..],
        &["context", "write", "--workspace", "r/w"][..],
    ] {
        assert!(
            matches!(parse(args), Err(Error::Usage { .. })),
            "{args:?} must be a usage error"
        );
    }
}

/// Seed `r/here` (primary claude + peer claude#2) and `r/there` (primary
/// codex) in the DB file `run_cli` opens.
fn seed_two_workspaces(
    dirs: &crate::config::Dirs,
) -> (
    crate::data::store::WorkspaceId,
    crate::data::store::AgentInstanceId,
    crate::data::store::AgentInstanceId,
) {
    use crate::data::store::{NewWorkspace, Store};
    use crate::pty::session::AgentKind;
    let store = Store::open(&dirs.db_path()).unwrap();
    let repo = store
        .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
        .unwrap();
    let mut ids = Vec::new();
    for (name, kind) in [("here", AgentKind::Claude), ("there", AgentKind::Codex)] {
        let ws = store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name,
                branch: &format!("wsx/{name}"),
                worktree_path: &std::path::PathBuf::from(format!("/tmp/r/{name}")),
                yolo: false,
                agent: kind,
                shared: false,
            })
            .unwrap();
        store.add_primary_agent(ws, kind, 1).unwrap();
        ids.push(ws);
    }
    let here = ids[0];
    let primary = store.primary_instance_id(here).unwrap().unwrap();
    let peer = store
        .add_workspace_agent(here, AgentKind::Claude)
        .unwrap()
        .id;
    (here, primary, peer)
}

/// `wsx status set` from a peer lands on the peer's own row, and its
/// `status clear` leaves the primary's alone — the overwrite this per-agent
/// schema exists to stop.
#[tokio::test]
async fn status_set_and_clear_are_attributed_to_the_calling_agent() {
    use crate::config::Dirs;
    use crate::data::store::{ReportedState, Store};
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    let (here, primary, peer) = seed_two_workspaces(&dirs);

    let mut env = EnvGuard::new();
    env.set("WSX_WORKSPACE_ID", here.0.to_string());
    env.set("WSX_AGENT_INSTANCE_ID", primary.0.to_string());
    let set = |state: &str| CliAction::StatusSet {
        state: state.to_string(),
        message: None,
        recap: Default::default(),
    };
    run_cli(set("working"), &dirs).await.unwrap();
    env.set("WSX_AGENT_INSTANCE_ID", peer.0.to_string());
    run_cli(set("done"), &dirs).await.unwrap();

    let store = Store::open(&dirs.db_path()).unwrap();
    let all = store.agent_statuses(here).unwrap();
    assert_eq!(all[&primary].state, ReportedState::Working);
    assert_eq!(all[&peer].state, ReportedState::Done);
    assert_eq!(
        store.workspace_status(here).unwrap().unwrap().state,
        ReportedState::Working,
        "a peer finishing must not mark the workspace done"
    );

    run_cli(CliAction::StatusClear, &dirs).await.unwrap();
    let all = store.agent_statuses(here).unwrap();
    assert!(!all.contains_key(&peer));
    assert!(
        all.contains_key(&primary),
        "clear from a peer is scoped to it"
    );

    // A shell with no agent identity clears the whole workspace.
    env.remove("WSX_AGENT_INSTANCE_ID");
    run_cli(CliAction::StatusClear, &dirs).await.unwrap();
    assert!(store.agent_statuses(here).unwrap().is_empty());
    assert!(store.workspace_status(here).unwrap().is_none());
}

/// Every read command resolves `--workspace` through the same spec resolver
/// as `agent send`, so a bad spec fails with the valid alternatives listed.
#[tokio::test]
async fn read_commands_resolve_another_workspace() {
    use crate::config::Dirs;
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    let (here, _, _) = seed_two_workspaces(&dirs);
    let mut env = EnvGuard::new();
    env.set("WSX_WORKSPACE_ID", here.0.to_string());

    let w = |s: &str| Some(s.to_string());
    for action in [
        CliAction::AgentList {
            workspace: w("r/there"),
            json: false,
        },
        CliAction::StatusShow {
            workspace: w("r/there"),
            json: false,
        },
        CliAction::RecapShow {
            workspace: w("r/there"),
            json: false,
        },
        CliAction::ContextShow {
            workspace: w("r/there"),
        },
    ] {
        run_cli(action, &dirs).await.unwrap();
    }
    let err = run_cli(
        CliAction::StatusShow {
            workspace: w("r/nope"),
            json: false,
        },
        &dirs,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("here") && err.contains("there"), "{err}");
}

#[test]
fn read_commands_take_json() {
    assert!(matches!(
        parse(&["agent", "list", "--json"]).unwrap(),
        CliAction::AgentList {
            workspace: None,
            json: true
        }
    ));
    assert!(matches!(
        parse(&["status", "show", "--json", "--workspace", "r/w"]).unwrap(),
        CliAction::StatusShow {
            workspace: Some(_),
            json: true
        }
    ));
    assert!(matches!(
        parse(&["recap", "show", "--workspace", "r/w", "--json"]).unwrap(),
        CliAction::RecapShow {
            workspace: Some(_),
            json: true
        }
    ));
    // `context show` renders markdown for humans; it has no JSON form.
    assert!(parse(&["context", "show", "--json"]).is_err());
}

/// Bare `status`/`recap` is `show`, so `show`'s flags work without it.
#[test]
fn bare_status_and_recap_take_show_flags() {
    for group in ["status", "recap"] {
        for (args, want_ws, want_json) in [
            (vec!["--json"], None, true),
            (vec!["--workspace", "r/w"], Some("r/w"), false),
            (vec!["--workspace", "r/w", "--json"], Some("r/w"), true),
            (vec!["--json", "--workspace", "r/w"], Some("r/w"), true),
        ] {
            let mut argv = vec![group];
            argv.extend(&args);
            let (workspace, json) = match parse(&argv).unwrap() {
                CliAction::StatusShow { workspace, json } if group == "status" => (workspace, json),
                CliAction::RecapShow { workspace, json } if group == "recap" => (workspace, json),
                other => panic!("{argv:?} parsed as {other:?}"),
            };
            assert_eq!(workspace.as_deref(), want_ws, "{argv:?}");
            assert_eq!(json, want_json, "{argv:?}");
        }
        // Flag errors still name the show usage, and unknown words still fail.
        let err = parse(&[group, "--bogus"]).unwrap_err().to_string();
        assert!(err.contains("--bogus") && err.contains("show"), "{err}");
        let err = parse(&[group, "--workspace"]).unwrap_err().to_string();
        assert!(err.contains("--workspace needs value"), "{err}");
        let err = parse(&[group, "bogus"]).unwrap_err().to_string();
        assert!(
            err.contains(&format!("unknown {group} subcommand: bogus")),
            "{err}"
        );
    }
    // The other subcommands are untouched.
    assert!(matches!(
        parse(&["status", "clear"]).unwrap(),
        CliAction::StatusClear
    ));
    assert!(matches!(
        parse(&["recap", "clear"]).unwrap(),
        CliAction::RecapClear
    ));
    assert!(matches!(
        parse(&["status", "--help"]).unwrap(),
        CliAction::Help(_)
    ));
}

#[test]
fn workspace_list_takes_a_repo_and_json_in_either_order() {
    for args in [
        &["workspace", "list", "backend", "--json"][..],
        &["workspace", "list", "--json", "backend"][..],
    ] {
        match parse(args).unwrap() {
            CliAction::WorkspaceList { repo, json } => {
                assert_eq!(repo.as_deref(), Some("backend"));
                assert!(json);
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(matches!(
        parse(&["workspace", "list", "--json"]).unwrap(),
        CliAction::WorkspaceList {
            repo: None,
            json: true
        }
    ));
    assert!(matches!(
        parse(&["workspace", "list", "a", "b"]),
        Err(Error::Usage { .. })
    ));
}

#[tokio::test]
async fn json_read_commands_dispatch() {
    use crate::config::Dirs;
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    let (here, _, _) = seed_two_workspaces(&dirs);
    let mut env = EnvGuard::new();
    env.set("WSX_WORKSPACE_ID", here.0.to_string());
    for action in [
        CliAction::WorkspaceList {
            repo: None,
            json: true,
        },
        CliAction::AgentList {
            workspace: Some("r/there".into()),
            json: true,
        },
        CliAction::StatusShow {
            workspace: None,
            json: true,
        },
        CliAction::RecapShow {
            workspace: None,
            json: true,
        },
    ] {
        run_cli(action, &dirs).await.unwrap();
    }
}

#[test]
fn parses_agent_messages_json() {
    assert!(matches!(
        parse(&["agent", "messages", "--all", "--json"]).unwrap(),
        CliAction::AgentMessages {
            view: MessagesView::Workspace,
            json: true,
            ..
        }
    ));
    assert!(matches!(
        parse(&["agent", "messages", "--json", "--id", "7"]).unwrap(),
        CliAction::AgentMessages {
            id: Some(7),
            json: true,
            ..
        }
    ));
}

#[test]
fn message_records_expose_ids_labels_and_delivery_state() {
    let fx = MailFixture::new();
    let store = fx.store();
    let queued = store
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "hello")
        .unwrap();
    let delivered = store
        .enqueue_message(fx.target_ws, fx.target, None, "from a shell")
        .unwrap();
    store.mark_delivered(delivered).unwrap();
    let dropped = store
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "lost")
        .unwrap();
    store.mark_dropped(dropped, "binary missing").unwrap();

    let rec = |id| {
        let m = store.message_by_id(id).unwrap().unwrap();
        serde_json::to_value(crate::cli::mail::message_record(&store, &m, fx.target_ws)).unwrap()
    };
    let q = rec(queued);
    assert_eq!(q["id"], queued);
    assert_eq!(q["from_id"], fx.origin.0);
    // Labels are relative to the viewer: the sender lives elsewhere.
    assert_eq!(q["from"], "r/origin claude");
    assert_eq!(q["to_id"], fx.target.0);
    assert_eq!(q["to"], "claude");
    assert_eq!(q["workspace"], "r/target");
    assert_eq!(q["bytes"], 5);
    assert_eq!(q["body"], "hello");
    assert_eq!(q["state"], "queued");
    assert!(q["delivered_at"].is_null());
    assert!(q["drop_reason"].is_null());

    let d = rec(delivered);
    assert!(d["from_id"].is_null() && d["from"].is_null());
    assert_eq!(d["state"], "delivered");
    assert!(d["delivered_at"].is_i64());

    let x = rec(dropped);
    assert_eq!(x["state"], "dropped");
    assert_eq!(x["drop_reason"], "binary missing");
}

#[tokio::test]
async fn agent_messages_json_dispatches() {
    let fx = MailFixture::new();
    let id = fx
        .store()
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "hi")
        .unwrap();
    let _env = fx.env_as(Some(fx.target));
    for id in [None, Some(id)] {
        run_cli(
            CliAction::AgentMessages {
                view: MessagesView::Inbox,
                undelivered: false,
                limit: 20,
                id,
                json: true,
            },
            &fx.dirs,
        )
        .await
        .unwrap();
    }
}

#[test]
fn parses_agent_wait_done() {
    match parse(&["agent", "wait", "--done", "r/other codex", "--after", "5"]).unwrap() {
        CliAction::AgentWait { done, after, .. } => {
            assert_eq!(done.as_deref(), Some("r/other codex"));
            assert_eq!(after, Some(5));
        }
        other => panic!("{other:?}"),
    }
    assert!(parse(&["agent", "wait", "--done"]).is_err());
}

/// `wait --done` returns once the peer reports done after the baseline: a
/// stale `done` from its previous task must not end the wait, one reported
/// since the `--after` message must, and a shell with no agent identity can
/// wait on status alone.
#[tokio::test]
async fn agent_wait_done_watches_the_peers_status() {
    use crate::cli::mail::{WaitFor, WaitHit, wait_for};
    use crate::data::store::ReportedState;
    let fx = MailFixture::new();
    let store = fx.store();
    // Stale: reported before the baseline.
    store
        .set_agent_status(
            fx.target_ws,
            Some(fx.target),
            ReportedState::Done,
            None,
            "hook",
        )
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let asked = store
        .enqueue_message(fx.target_ws, fx.target, Some(fx.origin), "do it")
        .unwrap();
    let since = store.message_by_id(asked).unwrap().unwrap().created_at;
    let what = WaitFor {
        inbox: None,
        done: Some((fx.target, since)),
    };
    assert!(
        wait_for(&store, &what, 1).await.unwrap().is_none(),
        "a done from before the ask must not end the wait"
    );

    // Working, then done mid-wait: the poll picks it up.
    store
        .set_agent_status(
            fx.target_ws,
            Some(fx.target),
            ReportedState::Working,
            None,
            "hook",
        )
        .unwrap();
    let db = fx.dirs.db_path();
    let (ws, target) = (fx.target_ws, fx.target);
    let writer = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        crate::data::store::Store::open(&db)
            .unwrap()
            .set_agent_status(
                ws,
                Some(target),
                ReportedState::Done,
                Some("shipped"),
                "model",
            )
            .unwrap();
    });
    let hit = wait_for(&store, &what, 5).await.unwrap();
    writer.join().unwrap();
    match hit {
        Some(WaitHit::Status(s)) => {
            assert_eq!(s.state, ReportedState::Done);
            assert_eq!(s.message.as_deref(), Some("shipped"));
        }
        _ => panic!("expected a status hit"),
    }

    // Through the CLI arm from a plain shell: status-only, returns at once
    // since the done above is after message `asked`.
    let mut env = fx.env_as(None);
    env.set("WSX_WORKSPACE_ID", fx.origin_ws.0.to_string());
    run_cli(
        CliAction::AgentWait {
            from: None,
            after: Some(asked),
            timeout_secs: 2,
            done: Some("r/target claude".into()),
        },
        &fx.dirs,
    )
    .await
    .unwrap();
    // Mail filters still need an identity.
    let err = run_cli(
        CliAction::AgentWait {
            from: Some("claude".into()),
            after: None,
            timeout_secs: 1,
            done: Some("r/target claude".into()),
        },
        &fx.dirs,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(err.contains("WSX_AGENT_INSTANCE_ID"), "{err}");
    drop(env);

    // A timeout names what was missed and keeps --done in the retry hint.
    let _env = fx.env_as(Some(fx.origin));
    let err = run_cli(
        CliAction::AgentWait {
            from: None,
            after: None,
            timeout_secs: 1,
            done: Some("r/target claude".into()),
        },
        &fx.dirs,
    )
    .await
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("no message and no done from r/target claude after 1s"),
        "{err}"
    );
    assert!(err.contains("--done 'r/target claude'"), "{err}");
}

#[test]
fn blocked_also_ends_a_done_wait() {
    // Pure check on the predicate through a store round trip.
    use crate::data::store::ReportedState;
    let fx = MailFixture::new();
    let store = fx.store();
    store
        .set_agent_status(
            fx.target_ws,
            Some(fx.target),
            ReportedState::Blocked,
            None,
            "model",
        )
        .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let what = crate::cli::mail::WaitFor {
        inbox: None,
        done: Some((fx.target, 0)),
    };
    assert!(matches!(
        rt.block_on(crate::cli::mail::wait_for(&store, &what, 1)).unwrap(),
        Some(crate::cli::mail::WaitHit::Status(s)) if s.state == ReportedState::Blocked
    ));
}

#[test]
fn workspace_flag_rejects_a_flag_as_its_value() {
    let e = parse(&["status", "show", "--workspace", "--json"]).unwrap_err();
    assert!(e.to_string().contains("--workspace needs value"), "{e}");
}

#[tokio::test]
async fn agent_wait_done_errors_when_the_peer_is_removed() {
    use crate::cli::mail::{WaitFor, wait_for};
    let fx = MailFixture::new();
    let store = fx.store();
    let peer = store
        .add_workspace_agent(fx.target_ws, crate::pty::session::AgentKind::Codex)
        .unwrap()
        .id;
    store.remove_workspace_agent(peer).unwrap();
    let what = WaitFor {
        inbox: None,
        done: Some((peer, 0)),
    };
    let err = match wait_for(&store, &what, 0).await {
        Err(e) => e.to_string(),
        Ok(_) => panic!("must not wait on a removed agent"),
    };
    assert!(err.contains("removed while waiting"), "{err}");
}

#[test]
fn rename_summary_names_the_unchanged_worktree_path() {
    let line = resolve::rename_summary(
        "r",
        "merry-birch",
        "fix-login",
        std::path::Path::new("/w/r/merry-birch"),
    );
    assert_eq!(
        line,
        "renamed workspace r/merry-birch to r/fix-login \
         (worktree path unchanged: /w/r/merry-birch)"
    );
}

#[test]
fn parses_agent_remove() {
    match parse(&["agent", "remove", "codex#2"]).unwrap() {
        CliAction::AgentRemove { label } => assert_eq!(label, "codex#2"),
        other => panic!("expected AgentRemove, got {other:?}"),
    }
    assert!(parse(&["agent", "remove"]).is_err());
    assert!(parse(&["agent", "remove", "codex", "extra"]).is_err());
}

#[tokio::test]
async fn agent_remove_detaches_a_peer_and_discards_its_inbox() {
    use crate::data::store::Store;
    use crate::pty::session::AgentKind;
    let (_tmp, dirs, ws, _env) = seed_current_workspace();
    let (primary, peer) = {
        let store = Store::open(&dirs.db_path()).unwrap();
        let primary = store.primary_instance_id(ws).unwrap().unwrap();
        let peer = store.add_workspace_agent(ws, AgentKind::Codex).unwrap().id;
        store
            .enqueue_message(ws, peer, None, "for the peer")
            .unwrap();
        store
            .enqueue_message(ws, primary, None, "for the primary")
            .unwrap();
        (primary, peer)
    };

    run_cli(parse(&["agent", "remove", "codex"]).unwrap(), &dirs)
        .await
        .unwrap();

    let store = Store::open(&dirs.db_path()).unwrap();
    let ids: Vec<_> = store
        .workspace_agents(ws)
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(ids, vec![primary]);
    assert!(store.workspace_agents_by_id(peer).unwrap().is_none());
    let queued = store.undelivered_messages().unwrap();
    assert_eq!(queued.len(), 1, "only the peer's inbox goes with it");
    assert_eq!(queued[0].target_agent_id, primary);
}

#[tokio::test]
async fn agent_remove_refuses_the_primary_and_unknown_labels() {
    use crate::data::store::Store;
    let (_tmp, dirs, ws, _env) = seed_current_workspace();
    for label in ["primary", "claude"] {
        let err = run_cli(parse(&["agent", "remove", label]).unwrap(), &dirs)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("primary agent"), "{label}: {err}");
    }
    let err = run_cli(parse(&["agent", "remove", "pi"]).unwrap(), &dirs)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("claude"), "must list the labels here: {err}");
    let store = Store::open(&dirs.db_path()).unwrap();
    assert_eq!(store.workspace_agents(ws).unwrap().len(), 1);
}

#[tokio::test]
async fn agent_send_refuses_a_target_whose_binary_is_missing() {
    use crate::data::store::Store;
    use crate::pty::session::AgentKind;
    let (_tmp, dirs, ws, mut env) = seed_current_workspace();
    env.set("WSX_CODEX_BIN", "/nonexistent/wsx-test-codex");
    Store::open(&dirs.db_path())
        .unwrap()
        .add_workspace_agent(ws, AgentKind::Codex)
        .unwrap();

    let err = run_cli(parse(&["agent", "send", "codex", "hi"]).unwrap(), &dirs)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("/nonexistent/wsx-test-codex"), "{err}");
    assert!(
        err.contains("wsx agent remove codex"),
        "a peer can be detached: {err}"
    );
    let store = Store::open(&dirs.db_path()).unwrap();
    assert!(
        store.undelivered_messages().unwrap().is_empty(),
        "nothing is queued for an agent the dashboard can't start"
    );

    // The same send to the (installed) primary still queues.
    run_cli(parse(&["agent", "send", "primary", "hi"]).unwrap(), &dirs)
        .await
        .unwrap();
    assert_eq!(store.undelivered_messages().unwrap().len(), 1);
}

#[test]
fn missing_agent_binary_honors_the_bin_override() {
    use crate::pty::session::{AgentKind, missing_agent_binary};
    let mut env = crate::test_support::EnvGuard::new();
    env.set("WSX_PI_BIN", crate::test_support::true_path());
    assert_eq!(missing_agent_binary(AgentKind::Pi), None);
    env.set("WSX_PI_BIN", "/nonexistent/pi");
    assert_eq!(
        missing_agent_binary(AgentKind::Pi).as_deref(),
        Some("/nonexistent/pi")
    );
    env.set("WSX_PI_BIN", "wsx-test-no-such-binary");
    assert!(missing_agent_binary(AgentKind::Pi).is_some());
}

#[test]
fn unknown_repo_error_lists_repos_and_prefix_matches() {
    let store = crate::data::store::Store::open_in_memory().unwrap();
    for name in ["sskit", "sso", "backend"] {
        store
            .add_repo(std::path::Path::new(&format!("/tmp/{name}")), name, "wsx")
            .unwrap();
    }
    let e = lookup_repo(&store, "ssk").unwrap_err().to_string();
    assert!(e.contains("no repo named ssk"), "{e}");
    assert!(e.contains("did you mean sskit?"), "{e}");
    assert!(e.contains("registered repos: "), "{e}");
    for name in ["sskit", "sso", "backend"] {
        assert!(e.contains(name), "must list {name}: {e}");
    }

    let e = lookup_repo(&store, "frontend").unwrap_err().to_string();
    assert!(!e.contains("did you mean"), "no prefix match: {e}");
    assert!(e.contains("backend"), "{e}");

    let e = lookup_repo(&store, "SS").unwrap_err().to_string();
    assert!(e.contains("did you mean sskit or sso?"), "{e}");

    let empty = crate::data::store::Store::open_in_memory().unwrap();
    let e = lookup_repo(&empty, "x").unwrap_err().to_string();
    assert!(e.contains("registered repos: (none)"), "{e}");
}

#[test]
fn workspace_tag_add_parses_tags_and_workspace_flag() {
    match parse(&[
        "workspace",
        "tag",
        "add",
        "parked",
        "spike",
        "--workspace",
        "r/s",
    ])
    .unwrap()
    {
        CliAction::WorkspaceTag {
            op: TagOp::Add,
            tags,
            workspace,
            ..
        } => {
            assert_eq!(tags, ["parked", "spike"]);
            assert_eq!(workspace.as_deref(), Some("r/s"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn workspace_tag_add_needs_a_tag() {
    assert!(parse(&["workspace", "tag", "add"]).is_err());
}

#[test]
fn workspace_tag_list_all_and_json() {
    match parse(&["workspace", "tag", "list", "--all", "--json"]).unwrap() {
        CliAction::WorkspaceTag {
            op: TagOp::List,
            all: true,
            json: true,
            ..
        } => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn workspace_tag_list_rejects_all_with_workspace() {
    assert!(parse(&["workspace", "tag", "list", "--all", "--workspace", "r/s"]).is_err());
}

#[test]
fn workspace_tag_rejects_unknown_op_and_flags() {
    assert!(parse(&["workspace", "tag", "nope"]).is_err());
    assert!(parse(&["workspace", "tag", "add", "x", "--json"]).is_err());
}

/// `wsx workspace tag` wiring: add/rm reach the store, and a batch with one
/// invalid tag writes nothing.
#[tokio::test]
async fn workspace_tag_run_adds_removes_and_rejects_bad_batch() {
    use crate::cli::action::TagOp;
    use crate::config::Dirs;
    use crate::data::store::{NewWorkspace, Store};
    use crate::pty::session::AgentKind;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    let ws = {
        let store = Store::open(&dirs.db_path()).unwrap();
        let repo = store
            .add_repo(std::path::Path::new("/tmp/r"), "r", "wsx")
            .unwrap();
        store
            .insert_workspace(&NewWorkspace {
                repo_id: repo,
                name: "alpha",
                branch: "wsx/alpha",
                worktree_path: std::path::Path::new("/tmp/r/alpha"),
                yolo: false,
                agent: AgentKind::Claude,
                shared: false,
            })
            .unwrap()
    };
    let tag = |op, tags: &[&str]| CliAction::WorkspaceTag {
        op,
        tags: tags.iter().map(|t| t.to_string()).collect(),
        workspace: Some("r/alpha".into()),
        all: false,
        json: false,
    };
    let stored = || -> Vec<String> {
        let store = Store::open(&dirs.db_path()).unwrap();
        let w = store.workspace_by_id(ws).unwrap().unwrap();
        w.tags.iter().map(|t| t.to_string()).collect()
    };

    run_cli(tag(TagOp::Add, &["Parked", "ui"]), &dirs)
        .await
        .unwrap();
    assert_eq!(stored(), ["parked", "ui"]);

    let err = run_cli(tag(TagOp::Add, &["ok", "bad tag"]), &dirs)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("bad tag"), "{err}");
    assert_eq!(stored(), ["parked", "ui"], "bad batch writes nothing");

    run_cli(tag(TagOp::Rm, &["parked", "absent"]), &dirs)
        .await
        .unwrap();
    assert_eq!(stored(), ["ui"]);
}

#[test]
fn parses_workspace_create_continues() {
    match parse(&["workspace", "create", "r", "--continues", "a"]).unwrap() {
        CliAction::WorkspaceCreate { continues, .. } => assert_eq!(continues.as_deref(), Some("a")),
        other => panic!("unexpected: {other:?}"),
    }
    assert!(parse(&["workspace", "create", "r", "--continues"]).is_err());
}

#[test]
fn create_parses_stack_on_and_at() {
    match parse(&["workspace", "create", "r", "--stack-on", "a", "--at", "abc"]).unwrap() {
        CliAction::WorkspaceCreate { stack_on, at, .. } => {
            assert_eq!(stack_on.as_deref(), Some("a"));
            assert_eq!(at.as_deref(), Some("abc"));
        }
        other => panic!("unexpected: {other:?}"),
    }
    match parse(&["workspace", "create", "r", "--stack-on", "a"]).unwrap() {
        CliAction::WorkspaceCreate { stack_on, at, .. } => {
            assert_eq!(stack_on.as_deref(), Some("a"));
            assert!(at.is_none());
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn create_rejects_stack_on_with_continues() {
    let e = parse(&[
        "workspace",
        "create",
        "r",
        "--stack-on",
        "a",
        "--continues",
        "b",
    ]);
    assert!(matches!(e, Err(Error::Usage { .. })), "{e:?}");
}

#[test]
fn create_rejects_at_without_stack_on() {
    let e = parse(&["workspace", "create", "r", "--at", "abc"]);
    assert!(matches!(e, Err(Error::Usage { .. })), "{e:?}");
}

#[test]
fn create_rejects_stack_on_without_value() {
    let e = parse(&["workspace", "create", "r", "--stack-on"]);
    assert!(matches!(e, Err(Error::Usage { .. })), "{e:?}");
}

#[test]
fn parses_series_show() {
    for argv in [&["series"][..], &["series", "show"][..]] {
        assert!(matches!(
            parse(argv).unwrap(),
            CliAction::SeriesShow {
                workspace: None,
                json: false
            }
        ));
    }
    match parse(&["series", "show", "--json", "--workspace", "r/a"]).unwrap() {
        CliAction::SeriesShow { workspace, json } => {
            assert_eq!(workspace.as_deref(), Some("r/a"));
            assert!(json);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn parses_series_title() {
    match parse(&["series", "title", "Focus view"]).unwrap() {
        CliAction::SeriesTitle { title, workspace } => {
            assert_eq!(title, "Focus view");
            assert_eq!(workspace, None);
        }
        other => panic!("unexpected: {other:?}"),
    }
    match parse(&["series", "title", "--workspace", "r/a", "X"]).unwrap() {
        CliAction::SeriesTitle { title, workspace } => {
            assert_eq!(title, "X");
            assert_eq!(workspace.as_deref(), Some("r/a"));
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert!(parse(&["series", "title"]).is_err());
    assert!(parse(&["series", "bogus"]).is_err());
}

/// `--continues` resolves before `workspace::create` runs, so a bad slug
/// fails with no worktree made. Scoped to the target repo.
#[test]
fn continues_unknown_or_other_repo_fails_before_worktree() {
    let store = seed_spec_store();
    let repos = crate::data::repo::list(&store).unwrap();
    let mb = repos.iter().find(|r| r.name == "meals backend").unwrap();
    let other_id = store
        .add_repo(std::path::Path::new("/tmp/other"), "other", "wsx")
        .unwrap();
    let other = crate::data::repo::list(&store)
        .unwrap()
        .into_iter()
        .find(|r| r.id == other_id)
        .unwrap();
    assert!(resolve_continues(&store, mb, None).unwrap().is_none());
    let parent = resolve_continues(&store, mb, Some("api-fix"))
        .unwrap()
        .unwrap();
    assert_eq!(parent.name, "api-fix");
    let err = resolve_continues(&store, mb, Some("nope"))
        .unwrap_err()
        .to_string();
    assert!(err.contains("--continues"), "{err}");
    assert_eq!(err.matches("invalid input").count(), 1, "one prefix: {err}");
    assert!(resolve_continues(&store, &other, Some("api-fix")).is_err());
}

#[tokio::test]
async fn workspace_create_continues_joins_the_parents_series() {
    use crate::config::Dirs;
    use crate::data::store::Store;
    use crate::test_support::EnvGuard;

    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::for_test(tmp.path());
    let repo_dir = init_git_repo();
    {
        let store = Store::open(&dirs.db_path()).unwrap();
        crate::data::repo::add(&store, repo_dir.path(), "demo", "wsx")
            .await
            .unwrap();
    }
    let mut env = EnvGuard::new();
    env.set("XDG_RUNTIME_DIR", tmp.path());
    stub_agent_binaries(&mut env);
    env.remove("WSX_AGENT_INSTANCE_ID");
    env.remove("WSX_WORKSPACE_ID");
    let create = |name: &str, continues: Option<&str>| CliAction::WorkspaceCreate {
        repo: "demo".to_string(),
        name: Some(name.to_string()),
        yolo: false,
        shared: false,
        agent: None,
        prompt: None,
        start: false,
        json: false,
        continues: continues.map(String::from),
        stack_on: None,
        at: None,
        sync: false,
    };
    run_cli(create("one", None), &dirs).await.unwrap();
    run_cli(create("two", Some("one")), &dirs).await.unwrap();
    assert!(run_cli(create("three", Some("nope")), &dirs).await.is_err());
    assert!(
        !dirs.app_dir().join("worktrees/demo/three").exists(),
        "a bad --continues fails before any worktree is made"
    );

    let store = Store::open(&dirs.db_path()).unwrap();
    let two = store
        .repos()
        .unwrap()
        .into_iter()
        .flat_map(|r| store.workspaces(r.id).unwrap())
        .find(|w| w.name == "two")
        .unwrap();
    let s = store.series_for_workspace(two.id).unwrap().unwrap();
    let slugs: Vec<(u32, &str)> = s.parts.iter().map(|p| (p.part, p.slug.as_str())).collect();
    assert_eq!(slugs, vec![(1, "one"), (2, "two")]);
}

/// `parse` for `wsx new`, flattened to comparable parts.
fn parse_new(args: &[&str]) -> (Option<String>, Option<String>, bool, Option<String>) {
    let mut v = vec!["new"];
    v.extend(args);
    match parse(&v).unwrap() {
        CliAction::New {
            repo,
            task,
            no_yolo,
            agent,
        } => (repo, task, no_yolo, agent),
        other => panic!("expected New, got {other:?}"),
    }
}

#[test]
fn new_parses_flags_repo_and_task() {
    let s = |v: &str| Some(v.to_string());
    assert_eq!(parse_new(&[]), (None, None, false, None));
    assert_eq!(
        parse_new(&["r", "fix", "the", "login"]),
        (s("r"), s("fix the login"), false, None)
    );
    assert_eq!(
        parse_new(&["--no-yolo", "--agent", "codex", "r"]),
        (s("r"), None, true, s("codex"))
    );
    assert_eq!(parse_new(&["r", "  "]), (s("r"), None, false, None));
}

#[test]
fn new_treats_flags_after_the_repo_as_task_text() {
    let (repo, task, no_yolo, _) = parse_new(&["r", "explain", "--help", "and", "--no-yolo"]);
    assert_eq!(repo.as_deref(), Some("r"));
    assert_eq!(task.as_deref(), Some("explain --help and --no-yolo"));
    assert!(!no_yolo);
}

#[test]
fn new_help_and_bad_flags() {
    for h in ["--help", "-h"] {
        assert!(matches!(
            parse(&["new", h]).unwrap(),
            CliAction::Help(HelpTopic::Group("new"))
        ));
    }
    let err = parse(&["new", "--agent", "nope", "r"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("claude") && err.contains("codex"), "{err}");
    assert!(matches!(
        parse(&["new", "--bogus"]),
        Err(Error::Usage { .. })
    ));
    assert!(matches!(
        parse(&["new", "--agent"]),
        Err(Error::Usage { .. })
    ));
}

#[test]
fn new_worker_takes_a_job_path() {
    match parse(&["new", "--worker", "/tmp/j.json"]).unwrap() {
        CliAction::NewWorker { job } => assert_eq!(job, std::path::Path::new("/tmp/j.json")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn new_help_shows_its_own_usage() {
    let h = render_group_help("new");
    assert!(
        h.contains("wsx new [--no-yolo] [--agent <kind>] [<repo> [task...]]"),
        "{h}"
    );
    assert!(!h.contains("wsx new <command>"), "{h}");
}

#[test]
fn parses_workspace_sync() {
    assert!(matches!(
        parse(&["workspace", "sync", "on", "r", "w"]).unwrap(),
        CliAction::WorkspaceSync { repo, name, on: true } if repo == "r" && name == "w"
    ));
    assert!(matches!(
        parse(&["workspace", "sync", "off", "r", "w"]).unwrap(),
        CliAction::WorkspaceSync { on: false, .. }
    ));
    assert!(matches!(
        parse(&["workspace", "sync", "list", "--json"]).unwrap(),
        CliAction::WorkspaceSyncList { json: true }
    ));
    for bad in [
        &["workspace", "sync"][..],
        &["workspace", "sync", "on", "r"],
        &["workspace", "sync", "list", "r"],
        &["workspace", "create", "r", "--sync", "--host", "mini"],
    ] {
        assert!(parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn parse_workspace_pickup() {
    let a = parse(&["workspace", "pickup", "demo", "feat"]).unwrap();
    assert!(matches!(
        a,
        CliAction::WorkspacePickup { repo, name, host: None, take_over: None, replace_edits: false }
            if repo == "demo" && name == "feat"
    ));
    let line = "workspace pickup --host mini demo --take-over 3 feat --replace-edits";
    let a = parse(&line.split(' ').collect::<Vec<_>>()).unwrap();
    assert!(matches!(
        a,
        CliAction::WorkspacePickup { host: Some(h), take_over: Some(3), replace_edits: true, .. }
            if h == "mini"
    ));
    for bad in [
        "workspace pickup demo",
        "workspace pickup demo feat more",
        "workspace pickup demo feat --take-over",
        "workspace pickup demo feat --take-over soon",
        "workspace pickup demo feat --force",
    ] {
        assert!(parse(&bad.split(' ').collect::<Vec<_>>()).is_err(), "{bad}");
    }
}

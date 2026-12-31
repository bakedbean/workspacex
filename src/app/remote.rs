//! Workspaces shared from another wsx host over ssh: fetching the list,
//! flattening it to rows, and attaching to / detaching from one.

use super::*;

/// Result of a completed `fetch_shared_list` background fetch against a
/// remote wsx host, stashed on `App` so `Modal::RemoteWorkspaceList`
/// rendering has something to draw from.
#[derive(Debug, Clone)]
pub struct RemoteList {
    pub host_name: String,
    pub dest: String,
    pub records: Vec<crate::commands::shared::SharedWorkspaceRecord>,
    /// The host runs a wsx that lists every workspace and takes
    /// `workspace share --restart`, so workspaces without a live session are
    /// offered for sharing. False for an older host: only live sessions show.
    pub can_share: bool,
}

/// A resolved remote attach target: the display name of the host, its ssh
/// destination, and the remote tmux session name to attach to. Built from a
/// selected `RemoteRow` + its `RemoteList` when the user presses Enter on an
/// alive row, and consumed by `attach_remote`.
#[derive(Debug, Clone)]
pub struct RemoteTarget {
    pub host_name: String,
    pub dest: String,
    pub tmux: String,
}

/// The listed record of the remote workspace currently attached. Found by the
/// `(repo, workspace)` pinned at attach (`App::remote_workspace`), so it stays
/// found when a refresh drops the attached agent's session; failing that, the
/// record whose agent owns the tmux session `remote_target` names.
pub(crate) fn attached_remote_record(
    app: &crate::app::App,
) -> Option<&crate::commands::shared::SharedWorkspaceRecord> {
    let target = app.remote_target.as_ref()?;
    let list = app.remote_list.as_ref().filter(|l| l.dest == target.dest)?;
    if let Some((repo, workspace)) = &app.remote_workspace {
        return list
            .records
            .iter()
            .find(|r| &r.repo == repo && &r.workspace == workspace);
    }
    find_by_session(list, &target.tmux)
}

/// The record in `list` with an agent whose tmux session is `tmux`.
fn find_by_session<'a>(
    list: &'a RemoteList,
    tmux: &str,
) -> Option<&'a crate::commands::shared::SharedWorkspaceRecord> {
    list.records.iter().find(|rec| {
        rec.agents
            .iter()
            .any(|a| a.tmux_session.as_deref() == Some(tmux))
    })
}

/// The attached workspace's agents a pill can switch to: those with a live
/// tmux session, in the host's order. The renderer draws a pill for each and
/// records their sessions in `App::remote_pill_sessions`, which the switch
/// key and a pill click read, so a refresh between the frame and the input
/// can't move a pill onto another agent.
pub(crate) fn remote_switchable_agents(
    rec: &crate::commands::shared::SharedWorkspaceRecord,
) -> Vec<&crate::commands::shared::SharedAgentRecord> {
    rec.agents
        .iter()
        .filter(|a| a.alive && a.tmux_session.is_some())
        .collect()
}

/// Move the remote pane to the agent behind the `idx`th pill drawn in the
/// last frame (`App::remote_pill_sessions`): attach to that agent's tmux
/// session, then drop the ssh client for the one we were on. A no-op when
/// `idx` is past the drawn pills or names the attached agent. On failure the
/// current attach is left as it was. Only the local ssh client dies; the
/// agent we leave keeps running on the host.
pub(crate) fn switch_remote_agent(app: &mut App, idx: usize) -> Result<()> {
    let Some(current) = app.remote_target.clone() else {
        return Ok(());
    };
    let Some(tmux) = app.remote_pill_sessions.get(idx).cloned() else {
        return Ok(());
    };
    if tmux == current.tmux {
        return Ok(());
    }
    let previous = app.remote.clone();
    // The first frame resizes the pane to the real area, as on first attach.
    attach_remote(
        app,
        RemoteTarget {
            host_name: current.host_name,
            dest: current.dest,
            tmux,
        },
        80,
        24,
    )?;
    if let Some(session) = previous {
        session.kill();
    }
    Ok(())
}

/// The listed record for `repo`/`workspace` on the host at `dest`, if that
/// host's listing is the one loaded.
pub(crate) fn remote_record_mut<'a>(
    app: &'a mut App,
    dest: &str,
    repo: &str,
    workspace: &str,
) -> Option<&'a mut crate::commands::shared::SharedWorkspaceRecord> {
    app.remote_list
        .as_mut()
        .filter(|l| l.dest == dest)?
        .records
        .iter_mut()
        .find(|r| r.repo == repo && r.workspace == workspace)
}

/// One tag edit on a shared host's workspace.
#[derive(Debug, Clone)]
pub struct RemoteTagWrite {
    pub dest: String,
    pub repo: String,
    pub workspace: String,
    pub tag: String,
    pub add: bool,
}

/// Queue `w` for the host. Called under the app lock from the key handler, so
/// writes reach the worker, and the host, in the order they were made.
pub(crate) fn queue_remote_tag(app: &mut App, shared: &SharedApp, w: RemoteTagWrite) {
    let tx = app.remote_tag_writes.get_or_insert_with(|| {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(run_remote_tag_writes(Arc::downgrade(shared), rx));
        tx
    });
    let _ = tx.send(w);
}

/// Write queued tag edits one at a time. The editor already shows each edit;
/// once the queue drains, the host's answer replaces that guess. A failed
/// write may still have landed (a timeout after the host committed), so it is
/// followed by asking the host for the workspace's tags rather than undone.
async fn run_remote_tag_writes(
    app: std::sync::Weak<tokio::sync::Mutex<App>>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<RemoteTagWrite>,
) {
    use crate::commands::shared_hosts::{fetch_remote_tags, tag_remote};
    while let Some(w) = rx.recv().await {
        let mut host_tags = tag_remote(&w.dest, &w.repo, &w.workspace, &w.tag, w.add).await;
        let failed = host_tags
            .as_ref()
            .err()
            .map(|e| format!("could not save tags: {e}"));
        if failed.is_some() && rx.is_empty() {
            host_tags = fetch_remote_tags(&w.dest, &w.repo, &w.workspace).await;
        }
        let Some(app) = app.upgrade() else {
            return;
        };
        let mut g = app.lock().await;
        // Edits are queued under this lock, so an empty queue here means no
        // newer edit is showing that the host's answer would wipe out.
        let target = crate::ui::modal::TagTarget::Remote {
            dest: w.dest.clone(),
            repo: w.repo.clone(),
            workspace: w.workspace.clone(),
        };
        if rx.is_empty()
            && let Ok(tags) = host_tags
        {
            if let Some(rec) = remote_record_mut(&mut g, &w.dest, &w.repo, &w.workspace) {
                rec.tags = tags.clone();
            }
            if let Some(crate::ui::modal::Modal::WorkspaceTags {
                target: t,
                tags: shown,
                ..
            }) = g.modal.as_mut()
                && *t == target
            {
                *shown = tags;
            }
        }
        let Some(message) = failed else {
            continue;
        };
        match g.modal.as_mut() {
            Some(crate::ui::modal::Modal::WorkspaceTags {
                target: t, notice, ..
            }) if *t == target => *notice = Some(message),
            None => g.modal = Some(crate::ui::modal::Modal::Error { message }),
            Some(_) => tracing::warn!(%message, "remote tag write failed"),
        }
    }
}

/// One row of the remote list, one per workspace. A *live* row is the
/// workspace's agent session to attach to (`alive`, with a `tmux_session`):
/// its primary agent's, or its first live agent's when the primary isn't
/// running; the attached bar's pills reach the rest. A *dormant* row stands for a
/// whole workspace with no live session — not shared, or shared with its
/// agents stopped — and Enter on it offers to share it and restart its agents
/// on the host. This is the shared helper both `Modal::RemoteWorkspaceList`'s
/// key handler and its renderer build rows from, so selection indices and
/// rendered rows always agree.
pub(crate) struct RemoteRow<'a> {
    pub workspace: &'a str,
    pub repo: &'a str,
    pub branch: &'a str,
    pub label: &'a str,
    /// The labelled agent's kind; `None` when the host names one this wsx
    /// doesn't know.
    pub agent: Option<crate::pty::session::AgentKind>,
    pub tmux_session: Option<&'a str>,
    pub alive: bool,
    /// Whether the workspace is tmux-shared on the host. Tells a dormant row's
    /// "stopped" apart from "not shared".
    pub shared: bool,
    /// The workspace's PR lifecycle as computed on the remote host (see
    /// `SharedWorkspaceRecord::lifecycle`). `None` = unknown
    /// (older host, or `gh` unavailable) → the renderer draws the branch
    /// with no lifecycle color.
    pub lifecycle: Option<crate::git::forge::BranchLifecycle>,
    /// The workspace branch's PR number (see `SharedWorkspaceRecord::pr_number`),
    /// per-workspace like `lifecycle`. `None` when there is no PR or `gh`
    /// couldn't answer → the renderer omits the `#<num>` prefix.
    pub pr_number: Option<u32>,
    /// The workspace's tags (see `SharedWorkspaceRecord::tags`), drawn
    /// in the last column when there's room.
    pub tags: &'a [String],
    /// Whether it is synced (see `SharedWorkspaceRecord::synced`).
    pub synced: bool,
    /// The hidden group the row is listed under, when it is in one.
    pub group: Option<crate::data::hide_rules::HideRule>,
}

impl RemoteRow<'_> {
    /// The tmux session Enter attaches to; `None` on a dormant row.
    pub(crate) fn attach_session(&self) -> Option<&str> {
        self.tmux_session.filter(|_| self.alive)
    }
}

/// Which hidden groups are expanded in remote lists, by host: `(ssh
/// destination, repo, rule token)`. Lives on `App` rather than the listing,
/// so a group stays open across a refresh and a reopen, until wsx restarts —
/// as on the dashboard.
pub type RemoteExpanded = std::collections::HashSet<(String, String, String)>;

/// A group of a repo's workspaces that its hide rule keeps off the host's
/// dashboard, drawn as one `▸ merged  ·  2 hidden` row like the dashboard's.
pub(crate) struct RemoteGroup<'a> {
    pub repo: &'a str,
    pub rule: crate::data::hide_rules::HideRule,
    /// Workspaces in the group.
    pub count: usize,
    pub expanded: bool,
}

/// One line of the remote list, laid out like the dashboard: a header per
/// repo in the host's repo order, its shown rows, then a row per hidden
/// group, each followed by its rows when expanded.
pub(crate) enum RemoteItem<'a> {
    Repo(&'a str),
    Group(RemoteGroup<'a>),
    Row(RemoteRow<'a>),
}

impl<'a> RemoteItem<'a> {
    pub(crate) fn row(&self) -> Option<&RemoteRow<'a>> {
        match self {
            RemoteItem::Row(r) => Some(r),
            _ => None,
        }
    }

    /// The repo the item belongs to.
    pub(crate) fn repo(&self) -> &'a str {
        match self {
            RemoteItem::Repo(repo) => repo,
            RemoteItem::Group(g) => g.repo,
            RemoteItem::Row(r) => r.repo,
        }
    }
}

/// Every line of the list. See `RemoteItem`.
///
/// Within a repo (or group), rows are one live row per workspace with an
/// attachable agent (`alive` AND carrying a `tmux_session` — the predicate
/// `Enter` needs to build a `RemoteTarget`), primary preferred, in record
/// order; then, when the host
/// `can_share`, one dormant row per workspace with no live agent at all.
/// An older host lists only shared workspaces and can't share more, so its
/// dead sessions are hidden rather than listed as rows that could only
/// answer Enter with "no live session to attach to"; a repo left with
/// nothing to show is left out. A record whose `hidden` token this wsx
/// doesn't know is shown.
pub(crate) fn remote_items<'a>(
    list: &'a RemoteList,
    expanded: &RemoteExpanded,
) -> Vec<RemoteItem<'a>> {
    items_with(list, |repo, rule| {
        expanded.contains(&(
            list.dest.clone(),
            repo.to_string(),
            rule.token().into_owned(),
        ))
    })
}

/// `remote_items`, with `open(repo, rule)` saying which groups are expanded.
fn items_with<'a>(
    list: &'a RemoteList,
    open: impl Fn(&str, &crate::data::hide_rules::HideRule) -> bool,
) -> Vec<RemoteItem<'a>> {
    use crate::data::hide_rules::HideRule;
    // One pass over the records, keeping repos in first-seen order: the
    // listing comes from another host, so its size isn't ours to bound.
    type Sections<'r> = Vec<(
        &'r str,
        Vec<&'r crate::commands::shared::SharedWorkspaceRecord>,
        std::collections::BTreeMap<
            HideRule,
            Vec<&'r crate::commands::shared::SharedWorkspaceRecord>,
        >,
    )>;
    let mut sections: Sections = Vec::new();
    let mut index: std::collections::HashMap<&str, usize> = Default::default();
    for rec in &list.records {
        let i = *index.entry(&rec.repo).or_insert_with(|| {
            sections.push((&rec.repo, Vec::new(), Default::default()));
            sections.len() - 1
        });
        let (_, shown, groups) = &mut sections[i];
        match rec.hidden.as_deref().and_then(HideRule::from_token) {
            Some(rule) => groups.entry(rule).or_default().push(rec),
            None => shown.push(rec),
        }
    }
    let mut items = Vec::new();
    for (repo, shown, groups) in sections {
        let rows = record_rows(list, &shown, None);
        if rows.is_empty() && groups.is_empty() {
            continue;
        }
        items.push(RemoteItem::Repo(repo));
        items.extend(rows.into_iter().map(RemoteItem::Row));
        for (rule, recs) in groups {
            let open = open(repo, &rule);
            let rows = if open {
                record_rows(list, &recs, Some(&rule))
            } else {
                Vec::new()
            };
            items.push(RemoteItem::Group(RemoteGroup {
                repo,
                rule,
                count: recs.len(),
                expanded: open,
            }));
            items.extend(rows.into_iter().map(RemoteItem::Row));
        }
    }
    items
}

/// The items the cursor can land on — every one but the repo headers. This
/// is what `Modal::RemoteWorkspaceList`'s `selected` indexes, for both its
/// key handler and its renderer, so the row drawn selected is always the
/// one `Enter` acts on.
pub(crate) fn remote_entries<'a>(
    list: &'a RemoteList,
    expanded: &RemoteExpanded,
) -> Vec<RemoteItem<'a>> {
    remote_items(list, expanded)
        .into_iter()
        .filter(|i| !matches!(i, RemoteItem::Repo(_)))
        .collect()
}

/// Every row, in or out of a group. The renderer sizes its columns on
/// these, so they hold still as groups open and fold.
pub(crate) fn remote_rows(list: &RemoteList) -> Vec<RemoteRow<'_>> {
    items_with(list, |_, _| true)
        .into_iter()
        .filter_map(|e| match e {
            RemoteItem::Row(r) => Some(r),
            _ => None,
        })
        .collect()
}

/// The agent kind a host calls `name`, if this wsx has it.
fn known_agent(name: &str) -> Option<crate::pty::session::AgentKind> {
    let kind = crate::pty::session::AgentKind::from_str_or_default(Some(name));
    // An unknown name parses as the default kind.
    (kind.store_value() == name).then_some(kind)
}

/// The rows of `recs`: live workspaces first, then (when the host can share)
/// one dormant row per workspace without one. See `remote_items`.
fn record_rows<'a>(
    list: &RemoteList,
    recs: &[&'a crate::commands::shared::SharedWorkspaceRecord],
    group: Option<&crate::data::hide_rules::HideRule>,
) -> Vec<RemoteRow<'a>> {
    let mut live = Vec::new();
    let mut dormant = Vec::new();
    for &rec in recs {
        let row = |label, agent: Option<&str>, tmux_session, alive| RemoteRow {
            workspace: &rec.workspace,
            repo: &rec.repo,
            branch: &rec.branch,
            label,
            agent: agent.and_then(known_agent),
            tmux_session,
            alive,
            shared: rec.shared,
            lifecycle: rec.lifecycle,
            pr_number: rec.pr_number,
            tags: &rec.tags,
            synced: rec.synced,
            group: group.cloned(),
        };
        // One row per workspace. The host lists agents primary first, so
        // this is the primary when it's live; the attached bar's pills
        // switch to the others.
        let attachable = rec.agents.iter().find_map(|a| {
            a.tmux_session
                .as_deref()
                .filter(|_| a.alive)
                .map(|t| (a, t))
        });
        if let Some((agent, tmux_session)) = attachable {
            live.push(row(
                &agent.label,
                Some(&agent.agent),
                Some(tmux_session),
                true,
            ));
        } else if list.can_share {
            let agent = rec.agents.first();
            let label = agent.map_or("-", |a| a.label.as_str());
            dormant.push(row(label, agent.map(|a| a.agent.as_str()), None, false));
        }
    }
    live.extend(dormant);
    live
}

#[cfg(test)]
mod remote_rows_tests {
    use super::*;
    use crate::commands::shared::{SharedAgentRecord, SharedWorkspaceRecord};

    #[test]
    fn remote_rows_flatten_agents_and_drop_dead() {
        // A workspace with one live agent and one dead agent contributes only
        // the live row: dead sessions have nothing to `ssh … tmux attach` to,
        // so listing them just produces "no live session to attach to" on
        // Enter. Filtering here keeps the picker attach-only.
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: false,
            records: vec![SharedWorkspaceRecord {
                repo: "r".into(),
                workspace: "w".into(),
                branch: "b".into(),
                worktree_path: "/x".into(),
                shared: true,
                agents: vec![
                    SharedAgentRecord {
                        label: "claude".into(),
                        agent: "claude".into(),
                        tmux_session: Some("wsx-r-w".into()),
                        alive: true,
                    },
                    SharedAgentRecord {
                        label: "codex#2".into(),
                        agent: "codex".into(),
                        tmux_session: None,
                        alive: false,
                    },
                ],
                lifecycle: None,
                pr_number: None,
                tags: vec![],
                hidden: None,
                synced: false,
            }],
        };
        let rows = remote_rows(&list);
        assert_eq!(rows.len(), 1, "the dead agent row must be filtered out");
        assert_eq!(rows[0].label, "claude");
        assert!(rows[0].alive && rows[0].tmux_session.is_some());
    }

    #[test]
    fn remote_rows_drop_alive_flag_without_session_name() {
        // Defensive: a row claiming `alive` but carrying no tmux session name
        // can't be attached, so it must not appear either.
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: false,
            records: vec![SharedWorkspaceRecord {
                repo: "r".into(),
                workspace: "w".into(),
                branch: "b".into(),
                worktree_path: "/x".into(),
                shared: true,
                agents: vec![SharedAgentRecord {
                    label: "claude".into(),
                    agent: "claude".into(),
                    tmux_session: None,
                    alive: true,
                }],
                lifecycle: None,
                pr_number: None,
                tags: vec![],
                hidden: None,
                synced: false,
            }],
        };
        assert!(remote_rows(&list).is_empty());
    }

    #[test]
    fn remote_rows_record_with_only_dead_agents_yields_no_rows() {
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: false,
            records: vec![SharedWorkspaceRecord {
                repo: "r".into(),
                workspace: "w".into(),
                branch: "b".into(),
                worktree_path: "/x".into(),
                shared: true,
                agents: vec![SharedAgentRecord {
                    label: "claude".into(),
                    agent: "claude".into(),
                    tmux_session: None,
                    alive: false,
                }],
                lifecycle: None,
                pr_number: None,
                tags: vec![],
                hidden: None,
                synced: false,
            }],
        };
        assert!(remote_rows(&list).is_empty());
    }

    #[test]
    fn remote_rows_empty_records_yields_no_rows() {
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: false,
            records: vec![],
        };
        assert!(remote_rows(&list).is_empty());
    }

    fn rec(workspace: &str, shared: bool, agents: Vec<SharedAgentRecord>) -> SharedWorkspaceRecord {
        SharedWorkspaceRecord {
            repo: "r".into(),
            workspace: workspace.into(),
            branch: "b".into(),
            worktree_path: "/x".into(),
            shared,
            agents,
            lifecycle: None,
            pr_number: None,
            tags: vec![],
            hidden: None,
            synced: false,
        }
    }

    fn agent(tmux_session: Option<&str>, alive: bool) -> SharedAgentRecord {
        SharedAgentRecord {
            label: "claude".into(),
            agent: "claude".into(),
            tmux_session: tmux_session.map(Into::into),
            alive,
        }
    }

    #[test]
    fn remote_rows_offer_dormant_workspaces_after_live_ones_when_host_can_share() {
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: true,
            records: vec![
                rec("direct", false, vec![agent(None, false)]),
                rec("stopped", true, vec![agent(Some("wsx-r-stopped"), false)]),
                rec("live", true, vec![agent(Some("wsx-r-live"), true)]),
            ],
        };
        let rows = remote_rows(&list);
        let names: Vec<_> = rows.iter().map(|r| r.workspace).collect();
        assert_eq!(names, ["live", "direct", "stopped"]);
        assert_eq!(rows[0].attach_session(), Some("wsx-r-live"));
        assert!(rows[1].attach_session().is_none() && !rows[1].shared);
        // A dead session name is not something to attach to.
        assert!(rows[2].attach_session().is_none() && rows[2].shared);
    }

    fn in_repo(repo: &str, ws: &str, hidden: Option<&str>) -> SharedWorkspaceRecord {
        let mut r = rec(ws, true, vec![agent(Some(&format!("wsx-{ws}")), true)]);
        r.repo = repo.into();
        r.hidden = hidden.map(Into::into);
        r
    }

    /// `items` as short strings: `repo:a`, `row:one`, `▸ #parked 1`.
    fn describe(items: &[RemoteItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                RemoteItem::Repo(r) => format!("repo:{r}"),
                RemoteItem::Group(g) => format!(
                    "{} {} {}",
                    if g.expanded { "▾" } else { "▸" },
                    g.rule.label(),
                    g.count
                ),
                RemoteItem::Row(r) => format!("row:{}", r.workspace),
            })
            .collect()
    }

    fn grouped_list() -> RemoteList {
        RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: true,
            records: vec![
                in_repo("a", "one", None),
                in_repo("b", "two", None),
                in_repo("a", "merged", Some("pr:merged")),
                in_repo("a", "parked", Some("tag:parked")),
                in_repo("a", "three", None),
                // A rule this wsx doesn't know: shown, not dropped.
                in_repo("a", "odd", Some("idle:14d")),
                in_repo("a", "merged-too", Some("pr:merged")),
            ],
        }
    }

    #[test]
    fn remote_items_lay_out_repos_in_host_order_with_hidden_groups_last() {
        let list = grouped_list();
        let items = remote_items(&list, &RemoteExpanded::new());
        assert_eq!(
            describe(&items),
            [
                "repo:a",
                "row:one",
                "row:three",
                "row:odd",
                // Tag groups before PR ones, as the dashboard orders rules.
                "▸ #parked 1",
                "▸ merged 2",
                "repo:b",
                "row:two",
            ]
        );
        // Headers aren't selectable; everything else is.
        let entries = remote_entries(&list, &RemoteExpanded::new());
        assert_eq!(entries.len(), items.len() - 2);
        assert!(entries.iter().all(|e| !matches!(e, RemoteItem::Repo(_))));
    }

    #[test]
    fn an_expanded_group_lists_its_rows_after_it() {
        let list = grouped_list();
        let open: RemoteExpanded = [("d".into(), "a".into(), "pr:merged".into())].into();
        let items = remote_items(&list, &open);
        assert_eq!(
            describe(&items)[4..8],
            ["▸ #parked 1", "▾ merged 2", "row:merged", "row:merged-too"]
        );
        let RemoteItem::Row(row) = &items[6] else {
            unreachable!()
        };
        assert_eq!(
            row.group.as_ref().map(|r| r.token()),
            Some("pr:merged".into())
        );
        // The same group on another host stays folded.
        let elsewhere: RemoteExpanded = [("x".into(), "a".into(), "pr:merged".into())].into();
        assert!(describe(&remote_items(&list, &elsewhere)).contains(&"▸ merged 2".into()));
        // Every row, open or folded, for sizing columns.
        assert_eq!(remote_rows(&list).len(), list.records.len());
    }

    #[test]
    fn a_host_with_thousands_of_repos_groups_in_one_pass() {
        let records: Vec<_> = (0..20_000)
            .map(|n| {
                in_repo(
                    &format!("repo{n}"),
                    "w",
                    (n % 2 == 0).then_some("pr:merged"),
                )
            })
            .collect();
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: true,
            records,
        };
        let items = remote_items(&list, &RemoteExpanded::new());
        // A header and one row or group line per repo, in the host's order.
        assert_eq!(items.len(), 40_000);
        assert_eq!(
            describe(&items[..4]),
            ["repo:repo0", "▸ merged 1", "repo:repo1", "row:w"]
        );
    }

    #[test]
    fn a_repo_with_nothing_to_show_is_left_out() {
        let mut dead = rec("gone", true, vec![agent(Some("wsx-gone"), false)]);
        dead.repo = "b".into();
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: false,
            records: vec![in_repo("a", "one", None), dead],
        };
        assert_eq!(
            describe(&remote_items(&list, &RemoteExpanded::new())),
            ["repo:a", "row:one"]
        );
    }

    #[test]
    fn remote_rows_one_live_agent_keeps_the_workspace_off_the_dormant_list() {
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: true,
            records: vec![rec(
                "w",
                true,
                vec![agent(Some("wsx-r-w"), true), agent(None, false)],
            )],
        };
        assert_eq!(remote_rows(&list).len(), 1);
    }

    #[test]
    fn remote_rows_list_a_workspace_once_by_its_primary_agent() {
        let mut second = agent(Some("wsx-r-w-2"), true);
        second.label = "codex".into();
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: true,
            records: vec![rec("w", true, vec![agent(Some("wsx-r-w"), true), second])],
        };
        let rows = remote_rows(&list);
        assert_eq!(rows.len(), 1, "one row per workspace");
        assert_eq!(rows[0].tmux_session, Some("wsx-r-w"));
    }

    #[test]
    fn remote_rows_fall_back_to_a_live_agent_when_the_primary_is_stopped() {
        let list = RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: true,
            records: vec![rec(
                "w",
                true,
                vec![
                    agent(Some("wsx-r-w"), false),
                    agent(Some("wsx-r-w-2"), true),
                ],
            )],
        };
        let rows = remote_rows(&list);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].attach_session(), Some("wsx-r-w-2"));
    }
}

/// Spawn `ssh -t <dest> -- "sh -lc \"tmux -u attach -t '=<session>'\""`
/// through the PTY plumbing and enter `View::AttachedRemote`. The `Session`'s
/// `tmux_session` is `None` on purpose: `kill()`/`Drop` sever only the local
/// ssh client; the remote agent persists in the remote tmux server (the
/// Phase 1 persistence contract, one hop away). The `agent` param on
/// `spawn_command_session` is inert plumbing here — `AgentKind::Claude` is
/// passed only to satisfy the signature.
///
/// Remote-command shape, learned the hard way on real hosts:
/// - ONE pre-quoted ssh argument: ssh space-joins remote argv and hands the
///   string to a shell on the host.
/// - Routed through `sh -l`, matching the list fetch: sshd runs the user's
///   default shell in non-login mode (`zsh -c` on macOS), which reads only
///   ~/.zshenv —
///   homebrew's tmux typically isn't on that PATH (`zsh:1: command not
///   found: tmux`). `sh -l` reads ~/.profile, making "wsx and tmux on the
///   host's `sh -l` PATH" the single documented requirement for both legs.
/// - The tmux target stays single-quoted: zsh expands an unquoted `=word`
///   into "path of the command `word`" (`zsh:1: wsx-<name> not found`).
/// - `tmux -u` forces UTF-8: the ssh/`sh -l` context carries no locale
///   (LC_CTYPE=C on real hosts), and without `-u` tmux downgrades Unicode
///   line-drawing to ACS/ASCII — pane borders render as rows of literal
///   `q`s in the attached view.
///
/// Session names are sanitized to `[A-Za-z0-9_-]` (see
/// `pty::tmux::session_name`), so the nested quoting is safe — and that
/// invariant is enforced here at the boundary, because `target.tmux` arrives
/// from the REMOTE host's JSON, not from our own producer.
pub(crate) fn attach_remote(
    app: &mut App,
    target: RemoteTarget,
    cols: u16,
    rows: u16,
) -> Result<()> {
    // The name is interpolated into a shell-parsed string below; reject
    // anything outside the sanitized charset rather than trusting the wire.
    if target.tmux.is_empty()
        || !target
            .tmux
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(crate::error::Error::UserInput(format!(
            "invalid remote tmux session name: {:?}",
            target.tmux
        )));
    }
    let mut cmd = portable_pty::CommandBuilder::new(crate::commands::shared_hosts::ssh_bin());
    cmd.args([
        "-t",
        &target.dest,
        "--",
        &format!("sh -lc \"tmux -u attach -t '={}'\"", target.tmux),
    ]);
    let session = crate::pty::session::spawn_command_session(
        cmd,
        cols,
        rows,
        crate::pty::session::AgentKind::Claude,
        // Report `ssh` (not the agent) if the local ssh binary is missing.
        crate::commands::shared_hosts::ssh_bin(),
        None,
    )?;
    // Pin the workspace this session belongs to. A switch between its agents
    // stays on the same workspace, so an earlier pin on this host is kept
    // when the listing can't place the session.
    let same_host = app
        .remote_target
        .as_ref()
        .is_some_and(|t| t.dest == target.dest);
    let found = app
        .remote_list
        .as_ref()
        .filter(|l| l.dest == target.dest)
        .and_then(|l| find_by_session(l, &target.tmux))
        .map(|r| (r.repo.clone(), r.workspace.clone()));
    app.remote_workspace = found.or_else(|| app.remote_workspace.take().filter(|_| same_host));
    app.remote_attach_gen = app.remote_attach_gen.wrapping_add(1);
    app.remote = Some(std::sync::Arc::new(session));
    app.remote_target = Some(target);
    app.modal = None;
    app.view = crate::ui::View::AttachedRemote;
    Ok(())
}

/// Detach from the remote workspace: kill the local ssh client, clear
/// `remote`/`remote_target`, and return to the dashboard. Only the ssh client
/// dies — the remote agent survives in its tmux server. (On quit, `App` drop
/// runs `Session::Drop`, which likewise kills only the client; nothing extra is
/// needed to honor the persistence contract.) The remote *list* is left intact
/// so a detach lands back in the same modal-less dashboard the attach came
/// from without re-fetching. Detach does not touch the fetched list; Esc on the
/// list modal is what discards the fetched data (see the Esc arm in
/// `app::input`).
pub(crate) fn detach_remote(app: &mut App) {
    if let Some(session) = app.remote.take() {
        session.kill();
    }
    app.remote_target = None;
    app.remote_workspace = None;
    app.remote_pill_sessions.clear();
    app.remote_attach_gen = app.remote_attach_gen.wrapping_add(1);
    app.view = crate::ui::View::Dashboard;
}

/// How often an attached remote pane re-reads its workspace's record. Each
/// read is an ssh round trip plus one `gh` lookup on the host.
const REMOTE_RECORD_POLL: std::time::Duration = std::time::Duration::from_secs(10);

/// Keep the attached remote workspace's record current, so its bars show
/// what the host has now (an agent added or stopped there, a new PR state,
/// tags) rather than what it had when the list was fetched. Runs for the
/// life of the dashboard and does nothing while no remote pane is attached.
pub async fn remote_record_poll(app: SharedApp) {
    let mut interval = tokio::time::interval(REMOTE_RECORD_POLL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        refresh_attached_record(&app, |dest, repo, workspace| async move {
            crate::commands::shared_hosts::fetch_shared_record(&dest, &repo, &workspace).await
        })
        .await;
    }
}

/// One pass of [`remote_record_poll`], with the fetch injected for tests.
pub(crate) async fn refresh_attached_record<F, Fut>(app: &SharedApp, fetch: F)
where
    F: FnOnce(String, String, String) -> Fut,
    Fut: std::future::Future<Output = Result<Option<crate::commands::shared::SharedWorkspaceRecord>>>,
{
    let (dest, repo, workspace, attach_gen) = {
        let g = app.lock().await;
        if !matches!(g.view, crate::ui::View::AttachedRemote) {
            return;
        }
        let Some(dest) = g.remote_target.as_ref().map(|t| t.dest.clone()) else {
            return;
        };
        if g.remote_poll_unsupported.contains(&dest) {
            return;
        }
        let Some(rec) = attached_remote_record(&g) else {
            return;
        };
        (
            dest,
            rec.repo.clone(),
            rec.workspace.clone(),
            g.remote_attach_gen,
        )
    };
    // The lock is released across the ssh call.
    let result = fetch(dest.clone(), repo.clone(), workspace.clone()).await;
    let mut g = app.lock().await;
    // A detach, a switch or a new attach meanwhile may have loaded a newer
    // listing this answer would roll back; the next pass asks again.
    if g.remote_attach_gen != attach_gen {
        return;
    }
    match result {
        // Write only into the same host's listing.
        Ok(Some(fresh)) => {
            if let Some(rec) = remote_record_mut(&mut g, &dest, &repo, &workspace) {
                *rec = fresh;
            }
        }
        // Archived on the host; the ssh attach ends on its own.
        Ok(None) => {}
        Err(e) if crate::commands::shared_hosts::is_unknown_only_arg(&e) => {
            g.remote_poll_unsupported.insert(dest);
        }
        Err(e) => tracing::debug!(error = %e, %dest, "remote record poll failed"),
    }
}

/// Reconcile the outcome of a spawned `fetch_shared_list` task.
/// Locks the app briefly; if `pending_remote_gen` no longer matches
/// `my_gen` — the user backed out or kicked off a newer fetch — the result
/// is discarded entirely (including a successful one), so a slow stale
/// fetch can never clobber a newer listing or reopen a modal the user has
/// moved past. Otherwise clears `pending_remote_gen` and, on success,
/// stores the listing and opens `Modal::RemoteWorkspaceList`; on failure
/// surfaces `Modal::Error` with the fetch's error text.
pub(crate) async fn reconcile_remote_list(
    app: SharedApp,
    my_gen: u64,
    host_name: String,
    dest: String,
    result: Result<crate::commands::shared_hosts::SharedListing>,
) {
    let mut g = app.lock().await;
    if g.pending_remote_gen != Some(my_gen) {
        // Stale — leave pending_remote_gen, remote_list, and modal alone.
        return;
    }
    g.pending_remote_gen = None;
    match result {
        Ok(listing) => {
            g.remote_list = Some(RemoteList {
                host_name,
                dest,
                records: listing.records,
                can_share: listing.can_share,
            });
            g.modal = Some(crate::ui::modal::Modal::RemoteWorkspaceList {
                selected: 0,
                notice: None,
            });
        }
        Err(e) => {
            g.modal = Some(crate::ui::modal::Modal::Error {
                message: e.to_string(),
            });
        }
    }
}

/// Reconcile a spawned `share_remote` task started from the dormant row at
/// `selected`. Same generation guard as `reconcile_remote_list`. On success
/// the fresh record replaces the listed one and wsx attaches straight to its
/// first live agent; on failure the list comes back with the error inline.
pub(crate) async fn reconcile_remote_share(
    app: SharedApp,
    my_gen: u64,
    selected: usize,
    result: Result<crate::commands::shared::SharedWorkspaceRecord>,
) {
    let mut g = app.lock().await;
    if g.pending_remote_gen != Some(my_gen) {
        return;
    }
    g.pending_remote_gen = None;
    if g.remote_list.is_none() {
        g.modal = None;
        return;
    }
    let rec = match result {
        Ok(rec) => rec,
        Err(e) => {
            g.modal = Some(crate::ui::modal::Modal::RemoteWorkspaceList {
                selected,
                notice: Some(e.to_string()),
            });
            return;
        }
    };
    if let Some(notice) = adopt_and_attach(&mut g, rec, "shared") {
        g.modal = Some(crate::ui::modal::Modal::RemoteWorkspaceList {
            selected: 0,
            notice: Some(notice),
        });
    }
}

/// Reconcile a spawned `commands::sync::on_remote` for `repo`/`workspace`,
/// started from the row at `selected`. That sync is on is taken in even when
/// the user has moved on; only the list, with what came of it, is left to the
/// generation guard.
pub(crate) async fn reconcile_remote_sync(
    app: SharedApp,
    my_gen: u64,
    selected: usize,
    dest: String,
    (repo, workspace): (String, String),
    result: Result<crate::commands::sync::RepoHere>,
) {
    use crate::commands::sync::RepoHere;
    let mut g = app.lock().await;
    if result.is_ok() {
        if let Some(rec) = remote_record_mut(&mut g, &dest, &repo, &workspace) {
            rec.synced = true;
        }
        // Its row on the dashboard comes from the hosts' listings.
        g.synced.ask_again.notify_one();
    }
    if g.pending_remote_gen != Some(my_gen) {
        return;
    }
    g.pending_remote_gen = None;
    if g.remote_list.is_none() {
        g.modal = None;
        return;
    }
    let notice = match result {
        Ok(RepoHere::Yes) => {
            format!("sync is on for {repo}/{workspace}; pick it up from the dashboard")
        }
        Ok(RepoHere::Unknown) => format!(
            "sync is on for {repo}/{workspace}; the dashboard shows it if its repo is \
             registered here"
        ),
        Ok(RepoHere::No { origin }) => format!(
            "sync is on for {repo}/{workspace}; to see it on the dashboard, add a clone of \
             {origin} here (wsx repo add)"
        ),
        Err(e) => e.reason(),
    };
    g.modal = Some(crate::ui::modal::Modal::RemoteWorkspaceList {
        selected,
        // It may carry what the host said.
        notice: Some(notice.replace(|c: char| c.is_control(), " ")),
    });
}

/// Put `rec` — fresh from a share or create on the host — into the listing,
/// replacing the stale record for the same workspace, and attach to its
/// first live agent. Returns `None` once attached (or when no listing is
/// open to show anything on), else the notice to show on the list; `did`
/// names what the host just did, for that notice.
fn adopt_and_attach(
    g: &mut App,
    rec: crate::commands::shared::SharedWorkspaceRecord,
    did: &str,
) -> Option<String> {
    let workspace = format!("{}/{}", rec.repo, rec.workspace);
    let target = adopt(g.remote_list.as_mut()?, rec);
    Some(match target {
        Some(target) => match attach_remote(g, target, 80, 24) {
            Ok(()) => return None,
            Err(e) => format!("{did} {workspace}, but attach failed: {e}"),
        },
        None => format!("{did} {workspace}, but the host reported no live session"),
    })
}

/// Put `rec` into `list`, replacing the stale record for the same
/// workspace, and return its first live agent to attach to, if any.
fn adopt(
    list: &mut RemoteList,
    rec: crate::commands::shared::SharedWorkspaceRecord,
) -> Option<RemoteTarget> {
    let session = rec
        .agents
        .iter()
        .find(|a| a.alive)
        .and_then(|a| a.tmux_session.clone());
    let target = session.map(|tmux| RemoteTarget {
        host_name: list.host_name.clone(),
        dest: list.dest.clone(),
        tmux,
    });
    match list
        .records
        .iter_mut()
        .find(|r| r.repo == rec.repo && r.workspace == rec.workspace)
    {
        Some(slot) => *slot = rec,
        None => list.records.push(rec),
    }
    target
}

/// What the remote new-workspace form opens with once the host's repos
/// arrive: the list row to return to, and the choices `n`/`N` made.
#[derive(Debug, Clone)]
pub struct RemoteFormSeed {
    pub selected: usize,
    pub host_name: String,
    pub yolo: bool,
    /// Preselected when the host has it: the repo of the row `n` was on.
    pub repo: Option<String>,
}

/// Reconcile a spawned `fetch_remote_repos` task. Same generation guard as
/// `reconcile_remote_list`. Opens the new-workspace form on success; a
/// failure, or a host with no repos, returns to the list with the reason.
pub(crate) async fn reconcile_remote_repos(
    app: SharedApp,
    my_gen: u64,
    seed: RemoteFormSeed,
    result: Result<Vec<String>>,
) {
    let mut g = app.lock().await;
    if g.pending_remote_gen != Some(my_gen) {
        return;
    }
    g.pending_remote_gen = None;
    let notice = match result {
        Ok(repos) if !repos.is_empty() => {
            let repo = seed
                .repo
                .and_then(|want| repos.iter().position(|r| *r == want))
                .unwrap_or(0);
            g.modal = Some(crate::ui::modal::Modal::RemoteNewWorkspace(
                crate::ui::modal::RemoteNewWorkspaceForm {
                    selected: seed.selected,
                    host_name: seed.host_name,
                    repos,
                    repo,
                    name_buffer: String::new(),
                    agent: None,
                    yolo: seed.yolo,
                    notice: None,
                },
            ));
            return;
        }
        Ok(_) => format!("no repos are registered on {}", seed.host_name),
        Err(e) => e.to_string(),
    };
    g.modal = Some(crate::ui::modal::Modal::RemoteWorkspaceList {
        selected: seed.selected,
        notice: Some(notice),
    });
}

/// Reconcile a spawned `create_remote` task. Same generation guard as
/// `reconcile_remote_list`. A clean create attaches straight to the new
/// workspace's first live agent. One that exists but whose setup failed or
/// whose agents didn't start joins the listing unattached, selected, with
/// the reason — Enter on its row then attaches or starts it. A failure with
/// no workspace to show brings the form back with the host's reason, so a
/// taken or invalid name can be fixed and resent.
pub(crate) async fn reconcile_remote_create(
    app: SharedApp,
    my_gen: u64,
    mut form: crate::ui::modal::RemoteNewWorkspaceForm,
    result: Result<crate::commands::shared::CreatedWorkspaceRecord>,
) {
    let mut g = app.lock().await;
    if g.pending_remote_gen != Some(my_gen) {
        return;
    }
    g.pending_remote_gen = None;
    match result {
        Ok(created) if created.setup_exit_code.is_none() && created.start_error.is_none() => {
            if let Some(notice) = adopt_and_attach(&mut g, created.record, "created") {
                g.modal = Some(crate::ui::modal::Modal::RemoteWorkspaceList {
                    selected: 0,
                    notice: Some(notice),
                });
            }
        }
        Ok(created) => {
            let Some(list) = g.remote_list.as_mut() else {
                g.modal = None;
                return;
            };
            let (repo, workspace) = (
                created.record.repo.clone(),
                created.record.workspace.clone(),
            );
            let mut notice = format!("created {repo}/{workspace}, but");
            if let Some(code) = created.setup_exit_code {
                notice.push_str(&format!(" its setup script exited with code {code}"));
                if let Some(log) = &created.setup_log {
                    notice.push_str(&format!(" (log on the host: {log})"));
                }
                if created.start_error.is_some() {
                    notice.push_str(" and");
                }
            }
            match &created.start_error {
                Some(e) => notice.push_str(&format!(
                    " its agents didn't start: {e}. [enter] starts them"
                )),
                None => notice.push_str(". [enter] attaches"),
            }
            adopt(list, created.record);
            let app: &App = &g;
            let selected = app
                .remote_list
                .as_ref()
                .map(|list| remote_entries(list, &app.remote_expanded))
                .and_then(|entries| {
                    entries.iter().position(|e| {
                        e.row()
                            .is_some_and(|r| r.repo == repo && r.workspace == workspace)
                    })
                })
                .unwrap_or(0);
            g.modal = Some(crate::ui::modal::Modal::RemoteWorkspaceList {
                selected,
                notice: Some(notice),
            });
        }
        Err(e) => {
            form.notice = Some(e.to_string());
            g.modal = Some(crate::ui::modal::Modal::RemoteNewWorkspace(form));
        }
    }
}

#[cfg(test)]
mod reconcile_remote_tests {
    use super::*;
    use crate::commands::shared::SharedWorkspaceRecord;
    use std::sync::Arc;
    use tempfile::TempDir;
    use tokio::sync::Mutex;

    fn make_app() -> (App, TempDir) {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        let tmp = TempDir::new().unwrap();
        let app = App::new(store, tmp.path().to_path_buf()).unwrap();
        (app, tmp)
    }

    #[tokio::test]
    async fn reconcile_remote_list_stores_records_and_discards_stale_gens() {
        let (app, _tmp) = make_app();
        let shared = Arc::new(Mutex::new(app));
        let (g1, g2) = {
            let mut app = shared.lock().await;
            (app.alloc_remote_gen(), app.alloc_remote_gen()) // g2 supersedes g1
        };
        let rec = SharedWorkspaceRecord {
            repo: "r".into(),
            workspace: "w".into(),
            branch: "b".into(),
            worktree_path: "/x".into(),
            shared: true,
            agents: vec![],
            lifecycle: None,
            pr_number: None,
            tags: vec![],
            hidden: None,
            synced: false,
        };
        // Stale gen: ignored entirely.
        reconcile_remote_list(
            shared.clone(),
            g1,
            "mini".into(),
            "host".into(),
            Ok(crate::commands::shared_hosts::SharedListing {
                records: vec![rec.clone()],
                can_share: true,
            }),
        )
        .await;
        assert!(shared.lock().await.remote_list.is_none());
        // Current gen: stored + list modal opened.
        reconcile_remote_list(
            shared.clone(),
            g2,
            "mini".into(),
            "host".into(),
            Ok(crate::commands::shared_hosts::SharedListing {
                records: vec![rec],
                can_share: true,
            }),
        )
        .await;
        {
            let app = shared.lock().await;
            assert_eq!(app.remote_list.as_ref().unwrap().records.len(), 1);
            assert!(matches!(
                app.modal,
                Some(crate::ui::modal::Modal::RemoteWorkspaceList { .. })
            ));
            assert!(app.pending_remote_gen.is_none());
        }
        // Error path: error modal with the message.
        let g3 = shared.lock().await.alloc_remote_gen();
        reconcile_remote_list(
            shared.clone(),
            g3,
            "mini".into(),
            "host".into(),
            Err(crate::error::Error::UserInput("ssh mini: refused".into())),
        )
        .await;
        match &shared.lock().await.modal {
            Some(crate::ui::modal::Modal::Error { message }) => {
                assert!(message.contains("refused"))
            }
            other => panic!("expected error modal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn reconcile_remote_list_skips_all_mutation_when_gen_mismatch() {
        let (mut app, _tmp) = make_app();
        // Simulate: a different modal is already showing (e.g. an Error
        // popped by another flow) and pending_remote_gen advanced past
        // the value our stale task carries.
        app.modal = Some(crate::ui::modal::Modal::Error {
            message: "untouched".into(),
        });
        app.pending_remote_gen = Some(99);
        let shared = Arc::new(Mutex::new(app));
        let rec = SharedWorkspaceRecord {
            repo: "r".into(),
            workspace: "w".into(),
            branch: "b".into(),
            worktree_path: "/x".into(),
            shared: true,
            agents: vec![],
            lifecycle: None,
            pr_number: None,
            tags: vec![],
            hidden: None,
            synced: false,
        };
        reconcile_remote_list(
            shared.clone(),
            7, // stale — does not match pending_remote_gen
            "mini".into(),
            "host".into(),
            Ok(crate::commands::shared_hosts::SharedListing {
                records: vec![rec],
                can_share: true,
            }),
        )
        .await;
        let g = shared.lock().await;
        match &g.modal {
            Some(crate::ui::modal::Modal::Error { message }) => {
                assert_eq!(
                    message, "untouched",
                    "stale reconcile must not overwrite modal"
                );
            }
            other => panic!("expected the pre-existing Error modal to survive, got {other:?}"),
        }
        assert_eq!(
            g.pending_remote_gen,
            Some(99),
            "stale reconcile must not clear pending_remote_gen"
        );
        assert!(
            g.remote_list.is_none(),
            "stale reconcile must not store a remote_list"
        );
    }
}

#[cfg(test)]
mod record_poll_tests {
    use super::*;
    use crate::commands::shared::{SharedAgentRecord, SharedWorkspaceRecord};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex;

    fn agent(label: &str, tmux: &str) -> SharedAgentRecord {
        SharedAgentRecord {
            label: label.into(),
            agent: label.into(),
            tmux_session: Some(tmux.into()),
            alive: true,
        }
    }

    fn record(agents: Vec<SharedAgentRecord>) -> SharedWorkspaceRecord {
        SharedWorkspaceRecord {
            repo: "r".into(),
            workspace: "w".into(),
            branch: "b".into(),
            worktree_path: "/x".into(),
            shared: true,
            agents,
            lifecycle: None,
            pr_number: None,
            tags: vec![],
            hidden: None,
            synced: false,
        }
    }

    /// An app shown as attached to `wsx-r-w` on `d`, without a real ssh
    /// client: the poll reads only the view, target and listing.
    fn attached_app() -> (SharedApp, tempfile::TempDir) {
        let store = crate::data::store::Store::open_in_memory().unwrap();
        let tmp = tempfile::TempDir::new().unwrap();
        let mut app = App::new(store, tmp.path().to_path_buf()).unwrap();
        app.remote_list = Some(RemoteList {
            host_name: "mini".into(),
            dest: "d".into(),
            can_share: true,
            records: vec![record(vec![agent("claude", "wsx-r-w")])],
        });
        app.remote_target = Some(RemoteTarget {
            host_name: "mini".into(),
            dest: "d".into(),
            tmux: "wsx-r-w".into(),
        });
        app.view = crate::ui::View::AttachedRemote;
        (Arc::new(Mutex::new(app)), tmp)
    }

    #[tokio::test]
    async fn an_agent_added_on_the_host_joins_the_attached_record() {
        let (app, _tmp) = attached_app();
        refresh_attached_record(&app, |dest, repo, ws| async move {
            assert_eq!((dest.as_str(), repo.as_str(), ws.as_str()), ("d", "r", "w"));
            Ok(Some(record(vec![
                agent("claude", "wsx-r-w"),
                agent("codex", "wsx-r-w-codex"),
            ])))
        })
        .await;
        let g = app.lock().await;
        let rec = attached_remote_record(&g).unwrap();
        assert_eq!(remote_switchable_agents(rec).len(), 2);
    }

    #[tokio::test]
    async fn a_host_without_only_is_not_asked_again() {
        let (app, _tmp) = attached_app();
        let calls = Arc::new(AtomicUsize::new(0));
        for _ in 0..2 {
            let calls = calls.clone();
            refresh_attached_record(&app, |_, _, _| async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(crate::error::Error::UserInput(
                    "ssh d: error: unknown arg: --only".into(),
                ))
            })
            .await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // The listing is left as it was.
        let g = app.lock().await;
        assert_eq!(attached_remote_record(&g).unwrap().agents.len(), 1);
    }

    #[tokio::test]
    async fn the_workspace_stays_found_when_a_refresh_drops_the_attached_session() {
        let (app, _tmp) = attached_app();
        {
            let mut g = app.lock().await;
            g.remote_workspace = Some(("r".into(), "w".into()));
        }
        // The host restarted the agent under another session name.
        refresh_attached_record(&app, |_, _, _| async move {
            Ok(Some(record(vec![agent("claude", "wsx-r-w-new")])))
        })
        .await;
        // Still found, so the next poll asks for the same workspace.
        refresh_attached_record(&app, |_, repo, ws| async move {
            assert_eq!((repo.as_str(), ws.as_str()), ("r", "w"));
            Ok(Some(record(vec![
                agent("claude", "wsx-r-w-new"),
                agent("codex", "wsx-r-w-codex"),
            ])))
        })
        .await;
        let g = app.lock().await;
        assert_eq!(attached_remote_record(&g).unwrap().agents.len(), 2);
    }

    #[tokio::test]
    async fn a_poll_started_before_a_reattach_is_discarded() {
        let (app, _tmp) = attached_app();
        let app2 = app.clone();
        refresh_attached_record(&app, |_, _, _| async move {
            // A detach and reattach to the same workspace happen meanwhile.
            app2.lock().await.remote_attach_gen += 2;
            Ok(Some(record(vec![
                agent("claude", "wsx-r-w"),
                agent("codex", "wsx-r-w-codex"),
            ])))
        })
        .await;
        let g = app.lock().await;
        assert_eq!(attached_remote_record(&g).unwrap().agents.len(), 1);
    }

    #[tokio::test]
    async fn a_failed_switch_keeps_the_current_attach() {
        let (app, _tmp) = attached_app();
        let mut g = app.lock().await;
        // The host sent a session name that can't be attached safely.
        g.remote_pill_sessions = vec!["wsx-r-w".into(), "bad name;rm".into()];
        assert!(switch_remote_agent(&mut g, 1).is_err());
        assert_eq!(g.remote_target.as_ref().unwrap().tmux, "wsx-r-w");
        assert!(matches!(g.view, crate::ui::View::AttachedRemote));
        // A pill past the drawn ones does nothing.
        assert!(switch_remote_agent(&mut g, 5).is_ok());
        assert_eq!(g.remote_target.as_ref().unwrap().tmux, "wsx-r-w");
    }

    #[tokio::test]
    async fn nothing_is_fetched_while_no_remote_pane_is_attached() {
        let (app, _tmp) = attached_app();
        app.lock().await.view = crate::ui::View::Dashboard;
        refresh_attached_record(&app, |_, _, _| async move {
            panic!("no fetch expected on the dashboard");
        })
        .await;
    }

    #[tokio::test]
    async fn a_detach_during_the_fetch_leaves_another_hosts_list_alone() {
        let (app, _tmp) = attached_app();
        let app2 = app.clone();
        refresh_attached_record(&app, |_, _, _| async move {
            // Another host's list replaces this one while ssh is in flight.
            app2.lock().await.remote_list.as_mut().unwrap().dest = "other".into();
            Ok(Some(record(vec![
                agent("claude", "wsx-r-w"),
                agent("codex", "wsx-r-w-codex"),
            ])))
        })
        .await;
        let g = app.lock().await;
        assert_eq!(g.remote_list.as_ref().unwrap().records[0].agents.len(), 1);
    }
}

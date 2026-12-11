//! Groups and orders the menubar's rows the way the dashboard's by-repo view
//! does: repos by manual order, shown rows by the dashboard sort mode, then
//! one group per hide rule. Store-only, so recency keys on `reported_at`.

use std::collections::HashMap;

use crate::data::hide_rules::{HideRule, HideRules};
use crate::data::store::{ReportedState, Store, WorkspaceId};
use crate::desktop::rows::RowInput;
use crate::ui::dashboard::sort::{BLOCKED_PIN_MAX_AGE_DEFAULT_SECS, SortMode, SortRow};
use crate::ui::dashboard::status::Status;

/// The dashboard ordering settings the menubar honours.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Prefs {
    pub sort_mode: SortMode,
    pub pin_max_age_secs: u64,
    pub hide_unused_repos: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            sort_mode: SortMode::default(),
            pin_max_age_secs: BLOCKED_PIN_MAX_AGE_DEFAULT_SECS,
            hide_unused_repos: false,
        }
    }
}

impl Prefs {
    /// Same parsing as `DashboardState::load_ordering_prefs`.
    pub fn load(store: &Store) -> Prefs {
        use crate::ui::dashboard::{
            BLOCKED_PIN_SETTING, HIDE_UNUSED_REPOS_SETTING, SORT_MODE_SETTING,
        };
        let get = |key| store.get_setting(key).ok().flatten();
        Prefs {
            sort_mode: get(SORT_MODE_SETTING)
                .map(|v| SortMode::from_str_or_default(v.trim()))
                .unwrap_or_default(),
            pin_max_age_secs: get(BLOCKED_PIN_SETTING)
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(BLOCKED_PIN_MAX_AGE_DEFAULT_SECS),
            hide_unused_repos: crate::config::settings::toggle_on(store, HIDE_UNUSED_REPOS_SETTING),
        }
    }
}

/// What layout needs from a repo.
#[derive(Debug, Clone)]
pub(crate) struct RepoMeta {
    pub id: i64,
    pub name: String,
    pub sort_order: i64,
    pub rules: HideRules,
}

/// One repo's menu section: shown rows, then non-empty groups in rule order.
pub(crate) struct RepoSection<'a> {
    pub name: &'a str,
    pub shown: Vec<&'a RowInput>,
    pub groups: Vec<(HideRule, Vec<&'a RowInput>)>,
}

/// The hide rule each workspace falls under, from what the store records.
/// A read failure degrades to no grouping rather than a blank menu.
pub(crate) fn classify_all(
    store: &Store,
    rows: &[RowInput],
    now_ms: i64,
) -> HashMap<WorkspaceId, HideRule> {
    let Ok(facts) = crate::data::hide_rules::stored_facts(store, now_ms) else {
        return HashMap::new();
    };
    rows.iter()
        .filter_map(|r| {
            let rule = facts
                .get(&r.id)?
                .classify(r.cache.pr_lifecycle, false, r.tags.clone())?;
            Some((r.id, rule))
        })
        .collect()
}

struct Sortable<'a> {
    row: &'a RowInput,
    now_ms: i64,
}

impl SortRow for Sortable<'_> {
    fn sort_status(&self) -> Status {
        match self.row.status.as_ref().map(|s| s.state) {
            Some(ReportedState::Blocked) => Status::Question,
            Some(ReportedState::Waiting) => Status::Waiting,
            Some(ReportedState::Working | ReportedState::Busy) => Status::Thinking,
            Some(ReportedState::Done) => Status::Complete,
            None => Status::Idle,
        }
    }
    fn sort_ago_secs(&self) -> Option<u64> {
        let at = self.sort_last_active_ms()?;
        Some((self.now_ms.saturating_sub(at).max(0) / 1000) as u64)
    }
    fn sort_last_active_ms(&self) -> Option<i64> {
        self.row.status.as_ref().map(|s| s.reported_at)
    }
    fn sort_name(&self) -> &str {
        &self.row.slug
    }
}

fn ordered<'a>(rows: Vec<&'a RowInput>, prefs: &Prefs, now_ms: i64) -> Vec<&'a RowInput> {
    let mut items: Vec<Sortable<'a>> = rows
        .into_iter()
        .map(|row| Sortable { row, now_ms })
        .collect();
    crate::ui::dashboard::sort::order_workspaces(
        &mut items,
        prefs.sort_mode,
        prefs.pin_max_age_secs,
    );
    items.into_iter().map(|s| s.row).collect()
}

/// Every repo's section, repos by `(sort_order, id)` like `by_repo::order_repos`.
pub(crate) fn sections<'a>(
    repos: &'a [RepoMeta],
    rows: &'a [RowInput],
    hidden: &HashMap<WorkspaceId, HideRule>,
    prefs: &Prefs,
    now_ms: i64,
) -> Vec<RepoSection<'a>> {
    let mut order: Vec<&RepoMeta> = repos.iter().collect();
    order.sort_by_key(|r| (r.sort_order, r.id));
    let mut out = Vec::new();
    for repo in order {
        let mine: Vec<&RowInput> = rows.iter().filter(|r| r.repo_name == repo.name).collect();
        if mine.is_empty() && prefs.hide_unused_repos {
            continue;
        }
        let (grouped, shown): (Vec<&RowInput>, Vec<&RowInput>) =
            // Only rules this snapshot knows: `hidden` reads rules separately, and a rule
            // added in between must not drop the row from every list.
            mine.into_iter()
                .partition(|r| hidden.get(&r.id).is_some_and(|rule| repo.rules.contains(rule)));
        let groups = repo
            .rules
            .iter()
            .filter_map(|rule| {
                let rs: Vec<&RowInput> = grouped
                    .iter()
                    .copied()
                    .filter(|r| hidden.get(&r.id) == Some(rule))
                    .collect();
                (!rs.is_empty()).then(|| (rule.clone(), ordered(rs, prefs, now_ms)))
            })
            .collect();
        out.push(RepoSection {
            name: &repo.name,
            shown: ordered(shown, prefs, now_ms),
            groups,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::hide_rules::PrCriterion;
    use crate::data::scm_cache::ScmCacheRow;
    use crate::data::store::ReportedStatus;

    const NOW: i64 = 10_000_000_000;

    fn repo(id: i64, name: &str, sort_order: i64, rules: &str) -> RepoMeta {
        RepoMeta {
            id,
            name: name.into(),
            sort_order,
            rules: HideRules::parse(Some(rules)),
        }
    }

    fn row(id: i64, repo: &str, slug: &str) -> RowInput {
        RowInput {
            id: WorkspaceId(id),
            repo_name: repo.into(),
            slug: slug.into(),
            branch: slug.into(),
            worktree_path: "/wt".into(),
            status: None,
            cache: ScmCacheRow::default(),
            tags: Vec::new(),
        }
    }

    fn with_status(mut r: RowInput, state: ReportedState, ago_secs: i64) -> RowInput {
        r.status = Some(ReportedStatus {
            state,
            message: None,
            source: "t".into(),
            reported_at: NOW - ago_secs * 1000,
        });
        r
    }

    fn slugs<'a>(rs: &[&'a RowInput]) -> Vec<&'a str> {
        rs.iter().map(|r| r.slug.as_str()).collect()
    }

    fn status_prefs() -> Prefs {
        Prefs {
            sort_mode: SortMode::Status,
            ..Prefs::default()
        }
    }

    #[test]
    fn repos_follow_sort_order_then_id() {
        let repos = vec![
            repo(1, "zeta", 0, ""),
            repo(3, "alpha", 1, ""),
            repo(2, "mid", 1, ""),
        ];
        let s = sections(&repos, &[], &HashMap::new(), &Prefs::default(), NOW);
        let names: Vec<&str> = s.iter().map(|s| s.name).collect();
        assert_eq!(names, ["zeta", "mid", "alpha"]);
    }

    #[test]
    fn hidden_rows_go_to_groups_in_rule_order() {
        let repos = vec![repo(1, "r", 0, "pr:merged,tag:parked")];
        let rows = vec![
            row(1, "r", "a"),
            row(2, "r", "b"),
            row(3, "r", "c"),
            row(4, "r", "d"),
        ];
        let mut hidden = HashMap::new();
        hidden.insert(WorkspaceId(2), HideRule::Pr(PrCriterion::Merged));
        hidden.insert(WorkspaceId(3), HideRule::tag("parked"));
        hidden.insert(WorkspaceId(4), HideRule::Pr(PrCriterion::Merged));
        let s = sections(&repos, &rows, &hidden, &Prefs::default(), NOW);
        assert_eq!(slugs(&s[0].shown), ["a"]);
        // Canonical order: tag rules before PR rules.
        let groups: Vec<(String, Vec<&str>)> = s[0]
            .groups
            .iter()
            .map(|(r, rs)| (r.label().into_owned(), slugs(rs)))
            .collect();
        assert_eq!(
            groups,
            [
                ("#parked".to_string(), vec!["c"]),
                ("merged".to_string(), vec!["b", "d"])
            ]
        );
    }

    #[test]
    fn status_mode_puts_blocked_first() {
        let repos = vec![repo(1, "r", 0, "")];
        let rows = vec![
            row(1, "r", "a-idle"),
            with_status(row(2, "r", "b-done"), ReportedState::Done, 5),
            with_status(row(3, "r", "c-blocked"), ReportedState::Blocked, 5),
        ];
        let s = sections(&repos, &rows, &HashMap::new(), &status_prefs(), NOW);
        assert_eq!(slugs(&s[0].shown), ["c-blocked", "b-done", "a-idle"]);
    }

    #[test]
    fn recency_mode_orders_by_reported_at() {
        let repos = vec![repo(1, "r", 0, "")];
        let rows = vec![
            row(1, "r", "never"),
            with_status(row(2, "r", "old"), ReportedState::Done, 3 * 3600),
            with_status(row(3, "r", "fresh"), ReportedState::Working, 10),
            with_status(row(4, "r", "mid"), ReportedState::Done, 20 * 60),
        ];
        let s = sections(&repos, &rows, &HashMap::new(), &Prefs::default(), NOW);
        assert_eq!(slugs(&s[0].shown), ["fresh", "mid", "old", "never"]);
    }

    #[test]
    fn unused_repos_dropped_only_when_pref_on() {
        let repos = vec![repo(1, "used", 0, ""), repo(2, "empty", 1, "")];
        let rows = vec![row(1, "used", "a")];
        let all = sections(&repos, &rows, &HashMap::new(), &Prefs::default(), NOW);
        assert_eq!(all.len(), 2);
        let prefs = Prefs {
            hide_unused_repos: true,
            ..Prefs::default()
        };
        let trimmed = sections(&repos, &rows, &HashMap::new(), &prefs, NOW);
        let names: Vec<&str> = trimmed.iter().map(|s| s.name).collect();
        assert_eq!(names, ["used"]);
    }

    #[test]
    fn rule_missing_from_repo_snapshot_keeps_row_shown() {
        let repos = vec![repo(1, "r", 0, "")];
        let rows = vec![row(1, "r", "a")];
        let mut hidden = HashMap::new();
        hidden.insert(WorkspaceId(1), HideRule::tag("parked"));
        let s = sections(&repos, &rows, &hidden, &Prefs::default(), NOW);
        assert_eq!(slugs(&s[0].shown), ["a"]);
        assert!(s[0].groups.is_empty());
    }

    #[test]
    fn all_hidden_repo_keeps_its_groups() {
        let repos = vec![repo(1, "r", 0, "pr:merged")];
        let rows = vec![row(1, "r", "a")];
        let mut hidden = HashMap::new();
        hidden.insert(WorkspaceId(1), HideRule::Pr(PrCriterion::Merged));
        let prefs = Prefs {
            hide_unused_repos: true,
            ..Prefs::default()
        };
        let s = sections(&repos, &rows, &hidden, &prefs, NOW);
        assert_eq!(s.len(), 1);
        assert!(s[0].shown.is_empty());
        assert_eq!(s[0].groups.len(), 1);
    }
}

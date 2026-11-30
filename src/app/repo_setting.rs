//! Which per-repo setting a text edit is targeting, and applying it.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoSettingField {
    RepoName,
    BranchPrefix,
    BaseBranch,
    CustomInstructions,
    SetupScript,
    ArchiveScript,
    PinnedCommands,
    RelatedRepos,
    DetailBarConfig,
    /// The repo header's own detail bar (`repos.repo_bar_config`).
    RepoBarConfig,
}

impl RepoSettingField {
    pub const ALL: [Self; 10] = [
        Self::RepoName,
        Self::BranchPrefix,
        Self::BaseBranch,
        Self::CustomInstructions,
        Self::SetupScript,
        Self::ArchiveScript,
        Self::PinnedCommands,
        Self::RelatedRepos,
        Self::DetailBarConfig,
        Self::RepoBarConfig,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::RepoName => "name",
            Self::BranchPrefix => "branch_prefix",
            Self::BaseBranch => "base_branch",
            Self::CustomInstructions => "custom_instructions",
            Self::SetupScript => "setup_script",
            Self::ArchiveScript => "archive_script",
            Self::PinnedCommands => "pinned_commands",
            Self::RelatedRepos => "related_repos",
            Self::DetailBarConfig => "detail_bar_config",
            Self::RepoBarConfig => "repo_bar_config",
        }
    }
}

pub(crate) fn apply_repo_setting(
    app: &mut App,
    repo_id: crate::data::store::RepoId,
    field: RepoSettingField,
    value: &str,
) -> Result<()> {
    let trimmed = value.trim();
    let opt = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    };
    match field {
        RepoSettingField::RepoName => {
            app.store.set_repo_name(repo_id, trimmed)?;
            Ok(())
        }
        RepoSettingField::BranchPrefix => app.store.set_repo_branch_prefix(repo_id, trimmed),
        RepoSettingField::BaseBranch => {
            app.store.set_repo_base_branch(repo_id, opt)?;
            // Everything measured against the old base is now wrong: drop
            // it and the poll throttle so the next tick measures afresh.
            let ids: Vec<_> = app
                .workspaces
                .iter()
                .filter(|(r, _)| *r == repo_id)
                .map(|(_, w)| w.id)
                .collect();
            for id in ids {
                app.workspace_diff.remove(&id);
                app.workspace_diff_per_file.remove(&id);
                app.workspace_ahead_of_base.remove(&id);
                app.workspace_branch_lists.remove(&id);
                app.diff_last_poll_ms.remove(&id);
            }
            Ok(())
        }
        RepoSettingField::CustomInstructions => {
            app.store.set_repo_custom_instructions(repo_id, opt)
        }
        RepoSettingField::SetupScript => app.store.set_repo_setup_script(repo_id, opt),
        RepoSettingField::ArchiveScript => app.store.set_repo_archive_script(repo_id, opt),
        RepoSettingField::PinnedCommands => app.store.set_repo_pinned_commands(repo_id, opt),
        RepoSettingField::RelatedRepos => app.store.set_repo_related_repos(repo_id, opt),
        RepoSettingField::DetailBarConfig => {
            // Validate. Use DetailBarOverride (not DetailBarConfig)
            // because per-repo entries are partial overrides.
            let has_layout = if trimmed.is_empty() {
                false
            } else {
                match serde_json::from_str::<crate::config::detail_bar_config::DetailBarOverride>(
                    trimmed,
                ) {
                    Ok(ovr) => ovr.rows.is_some(),
                    Err(e) => {
                        return Err(crate::error::Error::UserInput(format!(
                            "detail_bar_config is not valid JSON: {e}"
                        )));
                    }
                }
            };
            let value = (!trimmed.is_empty()).then_some(trimmed);
            if has_layout {
                app.store.set_repo_detail_bar_config(repo_id, value)
            } else {
                // Without its own layout the repo shows the global bar:
                // forget the sizes dragged for the layout it had, so a
                // layout written later starts with automatic sizes.
                app.store.set_repo_detail_bar(repo_id, value, None, None)
            }
        }
        RepoSettingField::RepoBarConfig => {
            // Same shape as detail_bar_config; every field optional.
            let has_layout = if trimmed.is_empty() {
                false
            } else {
                match serde_json::from_str::<crate::config::detail_bar_config::DetailBarOverride>(
                    trimmed,
                ) {
                    Ok(ovr) => ovr.rows.is_some(),
                    Err(e) => {
                        return Err(crate::error::Error::UserInput(format!(
                            "repo_bar_config is not valid JSON: {e}"
                        )));
                    }
                }
            };
            let value = (!trimmed.is_empty()).then_some(trimmed);
            if has_layout {
                app.store.set_repo_bar_config(repo_id, value)
            } else {
                // No layout, no bar: forget the sizes dragged for the one
                // it had.
                app.store.set_repo_bar(repo_id, value, None, None)
            }
        }
    }
}

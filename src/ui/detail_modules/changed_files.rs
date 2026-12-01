//! Changed files module: the branch's files against the repo's base, as
//! the side panel's Files tab lists them. Enter opens a file's diff and
//! `o` opens it in the editor.

use crate::ui::detail_modules::lua::{ActionDef, ActionKey};
use crate::ui::detail_modules::{BarTarget, DetailContext, DetailModule, ModuleEffect};
use ratatui::text::{Line, Span};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub struct ChangedFiles {
    /// Each bar's selectable `(line, path)` pairs from its last render, so
    /// keys act on the rows drawn.
    last: Mutex<HashMap<BarTarget, Vec<(usize, String)>>>,
}

impl ChangedFiles {
    pub fn new() -> Self {
        Self {
            last: Mutex::new(HashMap::new()),
        }
    }

    fn remember(&self, target: BarTarget, ids: &[(usize, String)]) {
        if let Ok(mut last) = self.last.lock() {
            last.insert(target, ids.to_vec());
        }
    }
}

impl Default for ChangedFiles {
    fn default() -> Self {
        Self::new()
    }
}

fn action_defs() -> &'static [ActionDef] {
    static DEFS: OnceLock<Vec<ActionDef>> = OnceLock::new();
    DEFS.get_or_init(|| {
        vec![
            ActionDef {
                key: ActionKey::Enter,
                label: "diff".into(),
            },
            ActionDef {
                key: ActionKey::Char('o'),
                label: "edit".into(),
            },
        ]
    })
}

impl DetailModule for ChangedFiles {
    fn id(&self) -> &str {
        "changed_files"
    }
    fn title(&self) -> &str {
        "FILES"
    }
    fn description(&self) -> &str {
        "Files changed on the branch vs base; Enter opens the diff"
    }
    fn lines(&self, ctx: &DetailContext<'_>, width: u16) -> Vec<Line<'static>> {
        self.lines_and_ids(ctx, width).0
    }
    fn lines_and_ids(
        &self,
        ctx: &DetailContext<'_>,
        width: u16,
    ) -> (Vec<Line<'static>>, Vec<(usize, String)>) {
        let dim = |t: String| vec![Line::from(Span::styled(t, ctx.theme.dim_style()))];
        // Without a base nothing is polled, so `None` isn't "loading" then.
        let Some(base) = ctx.base else {
            let note = "Set a base branch in repo settings (s) to list this branch's files.";
            self.remember(BarTarget::Workspace(ctx.workspace.id), &[]);
            return (dim(note.into()), Vec::new());
        };
        let base = base.strip_prefix("origin/").unwrap_or(base);
        let (lines, ids) = match ctx.files {
            None => (dim("loading…".into()), Vec::new()),
            Some([]) => (dim(format!("No files changed against {base}.")), Vec::new()),
            Some(files) => {
                let (lines, extents) = crate::ui::dashboard::side_panel::file_lines(
                    files,
                    width as usize,
                    None,
                    ctx.theme,
                );
                let ids = extents
                    .iter()
                    .zip(files)
                    .map(|((line, _), f)| (*line, f.path.clone()))
                    .collect();
                (lines, ids)
            }
        };
        self.remember(BarTarget::Workspace(ctx.workspace.id), &ids);
        (lines, ids)
    }
    fn actions(&self) -> &[ActionDef] {
        action_defs()
    }
    fn selectable(&self, target: BarTarget) -> Vec<(usize, String)> {
        self.last
            .lock()
            .ok()
            .and_then(|l| l.get(&target).cloned())
            .unwrap_or_default()
    }
    fn invoke(
        &self,
        target: BarTarget,
        key: ActionKey,
        id: &str,
    ) -> Result<Option<ModuleEffect>, String> {
        if !self.selectable(target).iter().any(|(_, p)| p == id) {
            return Err("that file is no longer listed".into());
        }
        let path = id.to_string();
        match key {
            ActionKey::Enter => Ok(Some(ModuleEffect::OpenFileDiff { path })),
            ActionKey::Char('o') => Ok(Some(ModuleEffect::EditFile { path })),
            ActionKey::Char(_) => Err("no action on that key".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{ChangedFile, DiffStats};
    use crate::ui::detail_modules::lua::ActionKey;
    use crate::ui::detail_modules::tests_helpers::stub_context;
    use crate::ui::detail_modules::{BarTarget, DetailModule, ModuleEffect};

    fn file(path: &str) -> ChangedFile {
        ChangedFile {
            path: path.into(),
            old_path: None,
            stats: Some(DiffStats {
                added: 3,
                removed: 1,
            }),
        }
    }

    fn text(l: &ratatui::text::Line<'_>) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn target() -> BarTarget {
        BarTarget::Workspace(crate::data::store::WorkspaceId(1))
    }

    #[test]
    fn id_title_and_actions() {
        let m = ChangedFiles::new();
        assert_eq!(m.id(), "changed_files");
        assert_eq!(m.title(), "FILES");
        let keys: Vec<ActionKey> = m.actions().iter().map(|a| a.key).collect();
        assert_eq!(keys, vec![ActionKey::Enter, ActionKey::Char('o')]);
    }

    #[test]
    fn stale_base_shows_loading() {
        let m = ChangedFiles::new();
        let mut ctx = stub_context();
        ctx.files = None;
        ctx.base = Some("main");
        let (lines, ids) = m.lines_and_ids(&ctx, 40);
        assert_eq!(lines.len(), 1);
        assert!(text(&lines[0]).contains("loading…"));
        assert!(ids.is_empty());
    }

    #[test]
    fn no_base_says_how_to_set_one() {
        let m = ChangedFiles::new();
        let mut ctx = stub_context();
        ctx.files = None;
        ctx.base = None;
        let (lines, ids) = m.lines_and_ids(&ctx, 200);
        let all: String = lines.iter().map(text).collect();
        assert!(
            all.contains("Set a base branch in repo settings (s)"),
            "{all}"
        );
        assert!(ids.is_empty());
    }

    #[test]
    fn no_files_says_so() {
        let m = ChangedFiles::new();
        let mut ctx = stub_context();
        ctx.files = Some(&[]);
        ctx.base = Some("main");
        let (lines, _) = m.lines_and_ids(&ctx, 60);
        let all: String = lines.iter().map(text).collect();
        assert!(all.contains("No files changed against main."), "{all}");
    }

    #[test]
    fn ids_are_paths_on_their_rows() {
        let m = ChangedFiles::new();
        let mut ctx = stub_context();
        let files: &'static [ChangedFile] = Box::leak(Box::new([file("a.rs"), file("b/c.rs")]));
        ctx.files = Some(files);
        ctx.base = Some("main");
        let (lines, ids) = m.lines_and_ids(&ctx, 40);
        let paths: Vec<&str> = ids.iter().map(|(_, p)| p.as_str()).collect();
        assert_eq!(paths, vec!["a.rs", "b/c.rs"]);
        for (line, path) in &ids {
            assert!(text(&lines[*line]).starts_with(path.as_str()));
        }
        assert_eq!(m.selectable(target()), ids);
    }

    #[test]
    fn invoke_maps_keys_to_effects() {
        let m = ChangedFiles::new();
        let mut ctx = stub_context();
        let files: &'static [ChangedFile] = Box::leak(Box::new([file("a.rs")]));
        ctx.files = Some(files);
        ctx.base = Some("main");
        m.lines_and_ids(&ctx, 40);
        assert_eq!(
            m.invoke(target(), ActionKey::Enter, "a.rs"),
            Ok(Some(ModuleEffect::OpenFileDiff {
                path: "a.rs".into()
            }))
        );
        assert_eq!(
            m.invoke(target(), ActionKey::Char('o'), "a.rs"),
            Ok(Some(ModuleEffect::EditFile {
                path: "a.rs".into()
            }))
        );
        assert!(m.invoke(target(), ActionKey::Enter, "gone.rs").is_err());
    }
}

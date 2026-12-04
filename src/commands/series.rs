//! `wsx series show`: a workspace's series as text or JSON.

use crate::data::scm_cache::lifecycle_to_str;
use crate::data::series::Series;

#[derive(Debug, Clone, serde::Serialize)]
pub struct PartView {
    pub part: u32,
    pub slug: String,
    pub branch: String,
    pub pr_number: Option<u32>,
    pub pr_state: Option<&'static str>,
    pub archived: bool,
    /// Bare branch to open this part's PR against.
    pub base: String,
    pub stacked_on: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SeriesView {
    pub title: Option<String>,
    pub display_title: String,
    pub parts: Vec<PartView>,
}

impl SeriesView {
    /// `repo_base` is the bare repo base branch, used by parts not stacked.
    pub fn new(s: &Series, repo_base: &str) -> Self {
        let base_of = |p: &crate::data::series::SeriesPart| {
            p.stacked_on
                .and_then(|n| s.parts.iter().find(|q| q.part == n))
                .map_or_else(|| repo_base.to_string(), |q| q.branch.clone())
        };
        Self {
            title: s.title.clone(),
            display_title: s.display_title().to_string(),
            parts: s
                .parts
                .iter()
                .map(|p| PartView {
                    part: p.part,
                    slug: p.slug.clone(),
                    branch: p.branch.clone(),
                    pr_number: p.pr_number,
                    pr_state: p.pr_lifecycle.map(lifecycle_to_str),
                    archived: p.archived_at.is_some(),
                    base: base_of(p),
                    stacked_on: p.stacked_on,
                })
                .collect(),
        }
    }
}

/// What `wsx series show` prints; `null` under `--json` outside a series.
pub fn show_output(series: Option<&Series>, repo_base: &str, json: bool) -> String {
    match (series, json) {
        (None, true) => "null\n".into(),
        (None, false) => "not part of a series\n".into(),
        (Some(s), true) => {
            let view = SeriesView::new(s, repo_base);
            format!(
                "{}\n",
                serde_json::to_string_pretty(&view).unwrap_or_default()
            )
        }
        (Some(s), false) => render_series(&SeriesView::new(s, repo_base)),
    }
}

/// The `workspace create --continues` line for joining an existing series;
/// flags an untitled one so a handoff agent knows to name it.
pub fn continues_report(
    repo: &str,
    parent: &str,
    part: u32,
    title: Option<&str>,
    display_title: &str,
) -> String {
    let base = format!("continues {repo}/{parent} as part {part} of \"{display_title}\"");
    match title {
        Some(_) => base,
        None => format!("{base} (no title yet; set one with wsx series title)"),
    }
}

/// The title, then one aligned line per part: number, slug, branch, PR,
/// `on part N` for stacked parts, and `archived` for parts whose workspace
/// is gone.
pub fn render_series(v: &SeriesView) -> String {
    let w = |f: fn(&PartView) -> usize| v.parts.iter().map(f).max().unwrap_or(0);
    let (num_w, slug_w, branch_w) = (
        w(|p| p.part.to_string().len()),
        w(|p| p.slug.chars().count()),
        w(|p| p.branch.chars().count()),
    );
    let pr = |p: &PartView| match (p.pr_number, p.pr_state) {
        (Some(n), Some(s)) => format!("#{n} {s}"),
        (Some(n), None) => format!("#{n}"),
        _ => String::new(),
    };
    let pr_w = v.parts.iter().map(|p| pr(p).len()).max().unwrap_or(0);
    let stack = |p: &PartView| {
        p.stacked_on
            .map_or(String::new(), |n| format!("on part {n}"))
    };
    let stack_w = v.parts.iter().map(|p| stack(p).len()).max().unwrap_or(0);
    let mut out = format!("{}\n", v.display_title);
    for p in &v.parts {
        // The stack column only exists when some part is stacked.
        let stack_col = match stack_w {
            0 => String::new(),
            _ => format!("{:<stack_w$}  ", stack(p)),
        };
        let line = format!(
            "  {:>num_w$}  {:<slug_w$}  {:<branch_w$}  {:<pr_w$}  {stack_col}{}",
            p.part,
            p.slug,
            p.branch,
            pr(p),
            if p.archived { "archived" } else { "" },
        );
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::series::{Series, SeriesId, SeriesPart};
    use crate::data::store::{RepoId, WorkspaceId};
    use crate::git::forge::BranchLifecycle;

    fn part(n: u32, slug: &str, pr: Option<(u32, BranchLifecycle)>, archived: bool) -> SeriesPart {
        SeriesPart {
            series_id: SeriesId(1),
            part: n,
            workspace_id: WorkspaceId(n as i64),
            slug: slug.into(),
            branch: format!("x/{slug}"),
            pr_number: pr.map(|p| p.0),
            pr_lifecycle: pr.map(|p| p.1),
            archived_at: archived.then_some(5),
            stacked_on: None,
            base_sha: None,
        }
    }

    fn series(title: Option<&str>) -> Series {
        Series {
            id: SeriesId(1),
            repo_id: RepoId(1),
            title: title.map(Into::into),
            parts: vec![
                part(
                    1,
                    "focus-view-declutter",
                    Some((466, BranchLifecycle::PrMerged)),
                    true,
                ),
                part(2, "bars", Some((469, BranchLifecycle::PrDraft)), false),
                part(3, "next", None, false),
            ],
        }
    }

    #[test]
    fn renders_title_then_parts_in_order() {
        let out = render_series(&SeriesView::new(&series(Some("Focus view")), "main"));
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "Focus view");
        assert!(lines[1].contains("1") && lines[1].contains("focus-view-declutter"));
        assert!(lines[1].contains("#466 merged") && lines[1].ends_with("archived"));
        assert!(lines[2].contains("x/bars") && lines[2].contains("#469 draft"));
        assert!(!lines[2].contains("archived"));
        assert!(!lines[3].contains('#'), "no PR column text: {:?}", lines[3]);
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn untitled_series_heads_with_part_one_slug() {
        let view = SeriesView::new(&series(None), "main");
        assert_eq!(view.title, None);
        assert_eq!(view.display_title, "focus-view-declutter");
        assert!(render_series(&view).starts_with("focus-view-declutter\n"));
    }

    #[test]
    fn columns_line_up() {
        let out = render_series(&SeriesView::new(&series(None), "main"));
        let col = |l: &str| l.find("x/").unwrap();
        let lines: Vec<&str> = out.lines().skip(1).collect();
        assert!(lines.iter().all(|l| col(l) == col(lines[0])), "{out}");
    }

    #[test]
    fn show_output_outside_a_series() {
        assert_eq!(show_output(None, "main", false), "not part of a series\n");
        assert_eq!(show_output(None, "main", true), "null\n");
        let s = series(Some("T"));
        assert!(show_output(Some(&s), "main", true).contains("\"display_title\": \"T\""));
        assert!(show_output(Some(&s), "main", false).starts_with("T\n"));
    }

    #[test]
    fn show_json_includes_base_and_stacked_on() {
        let mut s = series(None);
        s.parts[1].stacked_on = Some(1);
        let v: serde_json::Value =
            serde_json::from_str(&show_output(Some(&s), "main", true)).unwrap();
        assert_eq!(v["parts"][1]["base"], "x/focus-view-declutter");
        assert_eq!(v["parts"][1]["stacked_on"], 1);
        assert_eq!(v["parts"][0]["base"], "main");
        assert!(v["parts"][0]["stacked_on"].is_null());
    }

    #[test]
    fn render_marks_stacked_parts() {
        let mut s = series(None);
        s.parts[1].stacked_on = Some(1);
        let out = render_series(&SeriesView::new(&s, "main"));
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines[2].contains("on part 1"), "{out}");
        assert!(!lines[1].contains("on part"), "{out}");
    }

    #[test]
    fn unstacked_series_has_no_empty_stack_column() {
        let out = render_series(&SeriesView::new(&series(None), "main"));
        let line = out.lines().nth(1).unwrap();
        assert!(
            line.ends_with("x/focus-view-declutter  #466 merged  archived"),
            "{line:?}"
        );
    }

    #[test]
    fn continues_report_flags_an_untitled_series() {
        assert_eq!(
            continues_report("demo", "a2", 3, None, "a1"),
            "continues demo/a2 as part 3 of \"a1\" (no title yet; set one with wsx series title)"
        );
        assert_eq!(
            continues_report("demo", "a2", 3, Some("Feature"), "Feature"),
            "continues demo/a2 as part 3 of \"Feature\""
        );
    }
}

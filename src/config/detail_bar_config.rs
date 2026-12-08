//! Display config for the workspace detail bar. Resolved from a
//! global JSON blob in `settings` + a per-repo JSON override on
//! `repos.detail_bar_config`. Per-repo `rows` whole-replaces; scalar
//! fields merge per-field.
//!
//! The body is a stack of rows, each a list of containers drawn side by
//! side, each container a list of module ids. JSON stores a single row
//! as `containers` (the key versions before rows used, so they read it
//! unchanged) and a stack as `rows`; `rows` wins when both are set.
//!
//! A repo header has its own bar, stored apart from the workspace bar
//! in `repos.repo_bar_config` with the same JSON shape. It has no global
//! layout to inherit: [`resolve_repo_bar`] starts from an empty layout,
//! and the bar only shows once a container holds a module.
//!
//! See `docs/superpowers/specs/2026-05-25-detail-bar-modules-design.md`.

use crate::data::store::{Repo, Store};
use serde::{Deserialize, Serialize};

fn default_visible() -> bool {
    true
}
fn default_bottom_rule() -> bool {
    true
}
fn default_percent() -> u8 {
    30
}
fn default_min_rows() -> u16 {
    8
}
fn default_max_rows() -> u16 {
    18
}
/// One row of the body: containers drawn side by side, each a list of
/// module ids stacked top to bottom.
pub type Containers = Vec<Vec<String>>;

/// The body: rows stacked top to bottom.
pub type Rows = Vec<Containers>;

/// Containers one row draws at most; `sanitize` truncates past this.
pub const MAX_CONTAINERS: usize = 4;

fn default_containers() -> Containers {
    vec![
        vec!["session_summary".to_string()],
        vec!["recent_chat".to_string()],
        vec!["processes".to_string(), "recent_files".to_string()],
    ]
}

/// The default body: one row of [`default_containers`].
pub fn default_rows() -> Rows {
    vec![default_containers()]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawConfig", into = "RawConfigOut")]
pub struct DetailBarConfig {
    pub visible: bool,
    pub height: Height,
    /// The body's rows, top to bottom. Stored as `containers` when there
    /// is one row; see [`LayoutKey`].
    pub rows: Rows,
    /// Draw a rule under the reply row, separating the bar from the
    /// dashboard footer below it. Costs one row.
    pub bottom_rule: bool,
    /// Whether the bar draws the reply row. The workspace bar does; a
    /// repo header's bar has no agent to reply to. Not stored: set by
    /// whichever resolver built the config.
    pub reply_row: bool,
}

/// The stored shape of [`DetailBarConfig`]: `rows`, or the legacy
/// `containers` (one row) when `rows` is absent.
#[derive(Deserialize)]
struct RawConfig {
    #[serde(default = "default_visible")]
    visible: bool,
    #[serde(default)]
    height: Height,
    #[serde(default)]
    rows: Option<Rows>,
    #[serde(default)]
    containers: Option<Containers>,
    #[serde(default = "default_bottom_rule")]
    bottom_rule: bool,
}

impl From<RawConfig> for DetailBarConfig {
    fn from(raw: RawConfig) -> Self {
        Self {
            visible: raw.visible,
            height: raw.height,
            rows: rows_or_legacy(raw.rows, raw.containers).unwrap_or_else(default_rows),
            bottom_rule: raw.bottom_rule,
            reply_row: true,
        }
    }
}

/// True when some container in `row` holds a module.
pub fn row_has_modules(row: &Containers) -> bool {
    row.iter().any(|c| !c.is_empty())
}

/// The JSON key a layout is stored under, and its value: a single row as
/// `containers`, which versions before rows read; a stack as `rows`.
pub enum LayoutKey {
    Containers(Containers),
    Rows(Rows),
}

impl LayoutKey {
    pub fn of(rows: &Rows) -> Self {
        match rows.as_slice() {
            [one] => Self::Containers(one.clone()),
            _ => Self::Rows(rows.clone()),
        }
    }

    /// `(containers, rows)`, one of them set.
    fn split(rows: &Rows) -> (Option<Containers>, Option<Rows>) {
        match Self::of(rows) {
            Self::Containers(c) => (Some(c), None),
            Self::Rows(r) => (None, Some(r)),
        }
    }
}

/// The written shape of [`DetailBarConfig`]: the layout under
/// [`LayoutKey`].
#[derive(Serialize)]
struct RawConfigOut {
    visible: bool,
    height: Height,
    #[serde(skip_serializing_if = "Option::is_none")]
    containers: Option<Containers>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rows: Option<Rows>,
    bottom_rule: bool,
}

impl From<DetailBarConfig> for RawConfigOut {
    fn from(cfg: DetailBarConfig) -> Self {
        let (containers, rows) = LayoutKey::split(&cfg.rows);
        Self {
            visible: cfg.visible,
            height: cfg.height,
            containers,
            rows,
            bottom_rule: cfg.bottom_rule,
        }
    }
}

/// `rows` when set, else the legacy `containers` as a single row.
fn rows_or_legacy(rows: Option<Rows>, containers: Option<Containers>) -> Option<Rows> {
    rows.or_else(|| containers.map(|c| vec![c]))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Height {
    #[serde(default = "default_percent")]
    pub percent: u8,
    #[serde(default = "default_min_rows")]
    pub min_rows: u16,
    #[serde(default = "default_max_rows")]
    pub max_rows: u16,
}

impl Default for DetailBarConfig {
    fn default() -> Self {
        Self {
            visible: default_visible(),
            height: Height::default(),
            rows: default_rows(),
            bottom_rule: default_bottom_rule(),
            reply_row: true,
        }
    }
}

impl Default for Height {
    fn default() -> Self {
        Self {
            percent: default_percent(),
            min_rows: default_min_rows(),
            max_rows: default_max_rows(),
        }
    }
}

impl DetailBarConfig {
    /// Number of always-on chrome rows (header + 2 rules + reply).
    pub const CHROME_ROWS: u16 = 4;

    /// The chrome rows of a bar without a reply row (header + 2 rules).
    pub const CHROME_ROWS_NO_REPLY: u16 = 3;

    /// Rows a dragged bar always leaves the workspace list above it.
    pub const LIST_MIN_ROWS: u16 = 10;

    /// The setting holding the dragged height.
    pub const HEIGHT_SETTING: &'static str = "detail_bar_height";
    /// The setting holding the dragged container widths: comma-separated
    /// within a row, rows separated by `;` (see [`Self::parse_row_widths`]).
    pub const WIDTHS_SETTING: &'static str = "detail_bar_widths";
    /// Columns a dragged container always keeps.
    pub const CONTAINER_MIN_WIDTH: u16 = 12;

    /// The chrome rows this config draws: `CHROME_ROWS` (or
    /// `CHROME_ROWS_NO_REPLY` without the reply row), plus one for
    /// `bottom_rule`.
    pub fn chrome_rows(&self) -> u16 {
        let base = if self.reply_row {
            Self::CHROME_ROWS
        } else {
            Self::CHROME_ROWS_NO_REPLY
        };
        base + u16::from(self.bottom_rule)
    }

    /// True when at least one container is non-empty.
    pub fn has_body(&self) -> bool {
        self.containers().any(|c| !c.is_empty())
    }

    /// Every container, row by row and left to right. A container's
    /// position here is its slot: the index of its scroll offset and
    /// hit rect.
    pub fn containers(&self) -> impl Iterator<Item = &Vec<String>> {
        self.rows.iter().flatten()
    }

    /// Number of body rows the bar draws: rows holding at least one
    /// module. A row of only empty containers is a slot in the layout
    /// editor waiting to be filled, so the bar gives it no space.
    fn body_rows(&self) -> u16 {
        let n = self.rows.iter().filter(|r| row_has_modules(r)).count();
        u16::try_from(n).unwrap_or(u16::MAX)
    }

    /// The height that shows every row as a 3-line box (whose borders
    /// stand in for the chrome's two rules): what `preferred_height`
    /// grows to for a stack of rows.
    fn rows_floor(&self) -> u16 {
        let n = self.body_rows().max(1);
        (self.chrome_rows() - 2).saturating_add(n.saturating_mul(3))
    }

    /// Smallest terminal height at which the bar can render usefully. With
    /// a body that is `min_rows`, but never less than the chrome plus one
    /// content row, so `bottom_rule` can't push a small bar below what the
    /// renderer needs.
    pub fn minimum_height(&self) -> u16 {
        if self.has_body() {
            self.height.min_rows.max(self.chrome_rows() + 1)
        } else {
            self.chrome_rows()
        }
    }

    /// Compute the bar's preferred height for the current terminal.
    /// Returns `chrome_rows()` when no container has any modules.
    /// Defensive against inverted `min_rows`/`max_rows`. A stack of rows
    /// grows it to give each row its box, up to `max_rows` and while that
    /// leaves [`Self::LIST_MIN_ROWS`] for the workspace list; rows past
    /// that drop off the bottom (dragging the bar taller shows them).
    pub fn preferred_height(&self, total: u16) -> u16 {
        if !self.has_body() {
            return self.chrome_rows();
        }
        let target = (u32::from(total) * u32::from(self.height.percent) / 100) as u16;
        let floor = self.chrome_rows() + 1;
        let lo = self.height.min_rows.min(self.height.max_rows).max(floor);
        let hi = self.height.min_rows.max(self.height.max_rows).max(floor);
        let rows = self
            .rows_floor()
            .min(hi)
            .min(total.saturating_sub(Self::LIST_MIN_ROWS));
        target.clamp(lo, hi).max(rows)
    }

    /// The rows a dragged bar may take in a `total`-row area: no shorter
    /// than the chrome plus a content row (and `min_rows`), and always
    /// leaving [`Self::LIST_MIN_ROWS`] above it for the workspace list.
    /// `None` when the bar has no body to grow, or `total` can't hold both.
    pub fn drag_bounds(&self, total: u16) -> Option<(u16, u16)> {
        if !self.has_body() {
            return None;
        }
        let lo = self.minimum_height().max(self.chrome_rows() + 2);
        let hi = total.checked_sub(Self::LIST_MIN_ROWS)?;
        (hi >= lo).then_some((lo, hi))
    }

    /// The bar's height in a `total`-row area: the user's dragged `chosen`
    /// height when set and [`Self::drag_bounds`] has room for it, clamped
    /// to them; otherwise [`Self::preferred_height`].
    pub fn height_for(&self, total: u16, chosen: Option<u16>) -> u16 {
        match (chosen, self.drag_bounds(total)) {
            (Some(h), Some((lo, hi))) => h.clamp(lo, hi),
            _ => self.preferred_height(total),
        }
    }

    /// Parse the [`Self::WIDTHS_SETTING`] value: one list of widths per
    /// row, rows separated by `;`. A row that is empty or malformed reads
    /// as empty, so its containers share evenly. `None` when no row has
    /// widths. A value without `;` (the single-row format) is row 0.
    pub fn parse_row_widths(raw: &str) -> Option<Vec<Vec<u16>>> {
        let rows: Vec<Vec<u16>> = raw
            .split(';')
            .map(|row| Self::parse_widths(row).unwrap_or_default())
            .collect();
        rows.iter().any(|r| !r.is_empty()).then_some(rows)
    }

    /// Format per-row widths for [`Self::WIDTHS_SETTING`].
    pub fn format_row_widths(rows: &[Vec<u16>]) -> String {
        rows.iter()
            .map(|r| Self::format_widths(r))
            .collect::<Vec<_>>()
            .join(";")
    }

    /// Parse one row's widths: positive widths, one per container.
    /// `None` when malformed, so the containers share evenly.
    pub fn parse_widths(raw: &str) -> Option<Vec<u16>> {
        let widths = raw
            .split(',')
            .map(|w| w.trim().parse::<u16>().ok().filter(|&w| w > 0))
            .collect::<Option<Vec<u16>>>()?;
        (!widths.is_empty()).then_some(widths)
    }

    /// Split `avail` columns among containers in proportion to `weights`,
    /// each keeping [`Self::CONTAINER_MIN_WIDTH`] while all of them fit
    /// (otherwise purely in proportion). The widths always sum to `avail`.
    pub fn container_widths(weights: &[u16], avail: u16) -> Vec<u16> {
        let min = Self::CONTAINER_MIN_WIDTH;
        let n = weights.len();
        let enforce = n > 0 && u32::from(avail) >= u32::from(min) * n as u32;
        // Containers pinned at the minimum; the rest share what's left.
        let mut pinned = vec![false; n];
        loop {
            let free = avail - pinned.iter().filter(|&&p| p).count() as u16 * min;
            let widths = proportional(weights, &pinned, free, min);
            let short: Vec<usize> = (0..n)
                .filter(|&i| enforce && !pinned[i] && widths[i] < min)
                .collect();
            if short.is_empty() {
                return widths;
            }
            for i in short {
                pinned[i] = true;
            }
        }
    }

    /// Format widths for [`Self::WIDTHS_SETTING`].
    pub fn format_widths(widths: &[u16]) -> String {
        widths
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Apply an override on top of self. Repo wins per-field for
    /// scalars; `rows` is whole-replace.
    pub fn with_override(mut self, ovr: &DetailBarOverride) -> Self {
        if let Some(v) = ovr.visible {
            self.visible = v;
        }
        if let Some(h) = &ovr.height {
            if let Some(p) = h.percent {
                self.height.percent = p;
            }
            if let Some(m) = h.min_rows {
                self.height.min_rows = m;
            }
            if let Some(m) = h.max_rows {
                self.height.max_rows = m;
            }
        }
        if let Some(r) = &ovr.rows {
            self.rows = r.clone();
        }
        if let Some(b) = ovr.bottom_rule {
            self.bottom_rule = b;
        }
        self
    }

    /// Clamp into legal ranges, swap inverted min/max, drop rows without
    /// containers, truncate each row to [`MAX_CONTAINERS`], reset to the
    /// default layout when no row is left. Idempotent.
    pub fn sanitize(&mut self) {
        self.sanitize_sizes();
        self.rows.retain(|r| !r.is_empty());
        if self.rows.is_empty() {
            tracing::warn!("detail_bar_config.rows was empty; using default layout");
            self.rows = default_rows();
            return;
        }
        self.truncate_rows();
    }

    /// [`Self::sanitize`] for a repo header's bar: the same clamps, but
    /// an empty layout stays empty (no bar) rather than taking the
    /// workspace bar's default modules.
    pub fn sanitize_repo_bar(&mut self) {
        self.sanitize_sizes();
        self.rows.retain(|r| !r.is_empty());
        self.truncate_rows();
    }

    fn sanitize_sizes(&mut self) {
        self.height.percent = self.height.percent.clamp(5, 80);
        self.height.min_rows = self.height.min_rows.clamp(4, 40);
        self.height.max_rows = self.height.max_rows.clamp(4, 60);
        if self.height.min_rows > self.height.max_rows {
            std::mem::swap(&mut self.height.min_rows, &mut self.height.max_rows);
        }
    }

    fn truncate_rows(&mut self) {
        for (i, row) in self.rows.iter_mut().enumerate() {
            if row.len() > MAX_CONTAINERS {
                tracing::warn!(
                    row = i,
                    len = row.len(),
                    "detail_bar_config row has > {MAX_CONTAINERS} containers; truncating"
                );
                row.truncate(MAX_CONTAINERS);
            }
        }
        // Empty inner lists (spacer containers) are kept — the user
        // opted in. Module-ID validity is checked at render time.
    }
}

/// `free` columns split among the unpinned `weights` by largest remainder;
/// pinned entries get `min`.
fn proportional(weights: &[u16], pinned: &[bool], free: u16, min: u16) -> Vec<u16> {
    let total: u32 = weights
        .iter()
        .zip(pinned)
        .filter(|(_, p)| !**p)
        .map(|(&w, _)| u32::from(w))
        .sum();
    let mut widths: Vec<u16> = Vec::with_capacity(weights.len());
    let mut rems: Vec<(u32, usize)> = Vec::new();
    for (i, (&w, &p)) in weights.iter().zip(pinned).enumerate() {
        if p || total == 0 {
            widths.push(if p { min } else { 0 });
            continue;
        }
        let share = u32::from(free) * u32::from(w);
        widths.push((share / total) as u16);
        rems.push((share % total, i));
    }
    let mut left = free
        - widths
            .iter()
            .zip(pinned)
            .filter(|(_, p)| !**p)
            .map(|(w, _)| *w)
            .sum::<u16>();
    rems.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, i) in rems {
        if left == 0 {
            break;
        }
        widths[i] += 1;
        left -= 1;
    }
    widths
}

/// Partial override of `DetailBarConfig`. `None` fields inherit from base.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "RawOverride", into = "RawOverrideOut")]
pub struct DetailBarOverride {
    pub visible: Option<bool>,
    pub height: Option<HeightOverride>,
    /// Read from `rows`, else the single-row `containers`; written under
    /// [`LayoutKey`].
    pub rows: Option<Rows>,
    pub bottom_rule: Option<bool>,
}

/// The written shape of [`DetailBarOverride`].
#[derive(Serialize)]
struct RawOverrideOut {
    #[serde(skip_serializing_if = "Option::is_none")]
    visible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    height: Option<HeightOverride>,
    #[serde(skip_serializing_if = "Option::is_none")]
    containers: Option<Containers>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rows: Option<Rows>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bottom_rule: Option<bool>,
}

impl From<DetailBarOverride> for RawOverrideOut {
    fn from(ovr: DetailBarOverride) -> Self {
        let (containers, rows) = ovr.rows.as_ref().map_or((None, None), LayoutKey::split);
        Self {
            visible: ovr.visible,
            height: ovr.height,
            containers,
            rows,
            bottom_rule: ovr.bottom_rule,
        }
    }
}

/// The stored shape of [`DetailBarOverride`]; see [`RawConfig`].
#[derive(Deserialize)]
struct RawOverride {
    #[serde(default)]
    visible: Option<bool>,
    #[serde(default)]
    height: Option<HeightOverride>,
    #[serde(default)]
    rows: Option<Rows>,
    #[serde(default)]
    containers: Option<Containers>,
    #[serde(default)]
    bottom_rule: Option<bool>,
}

impl From<RawOverride> for DetailBarOverride {
    fn from(raw: RawOverride) -> Self {
        Self {
            visible: raw.visible,
            height: raw.height,
            rows: rows_or_legacy(raw.rows, raw.containers),
            bottom_rule: raw.bottom_rule,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeightOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rows: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u16>,
}

/// Resolve the global-only `DetailBarConfig`. Reads the global blob
/// from `settings`. Malformed JSON logs a warning and falls back to
/// defaults. Always returns a sanitized config.
pub fn resolve_global_only(store: &Store) -> DetailBarConfig {
    let mut cfg = match store.get_setting("detail_bar_config") {
        Ok(Some(s)) => match serde_json::from_str::<DetailBarConfig>(&s) {
            Ok(parsed) => parsed,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "detail_bar_config: global parse failed; using defaults"
                );
                DetailBarConfig::default()
            }
        },
        _ => DetailBarConfig::default(),
    };
    cfg.sanitize();
    cfg
}

/// Resolve the effective `DetailBarConfig` for `repo`. Reads the
/// global blob and applies the per-repo override. Malformed JSON in
/// either location logs a warning and is treated as unset.
pub fn resolve(repo: &Repo, store: &Store) -> DetailBarConfig {
    let mut cfg = resolve_global_only(store);
    if let Some(raw) = repo.detail_bar_config.as_deref() {
        match serde_json::from_str::<DetailBarOverride>(raw) {
            Ok(ovr) => cfg = cfg.with_override(&ovr),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    repo = %repo.name,
                    "detail_bar_config: repo override parse failed; ignoring"
                );
            }
        }
    }
    cfg.sanitize();
    cfg
}

/// The layout a repo header's bar starts from: one empty container, so
/// the layout editor has somewhere to put the first module. Draws no bar.
pub fn empty_repo_bar_rows() -> Rows {
    vec![vec![Vec::new()]]
}

/// Resolve `repo`'s header bar config from `repos.repo_bar_config` alone
/// (there is no global repo-header layout). Fields left out take the
/// workspace bar's defaults, except the layout, which is empty; malformed
/// JSON logs a warning and reads as unset. The result never draws a reply
/// row; it has a body (and so a bar) only once a container holds a module.
pub fn resolve_repo_bar(repo: &Repo) -> DetailBarConfig {
    let mut cfg = DetailBarConfig {
        rows: Vec::new(),
        reply_row: false,
        ..DetailBarConfig::default()
    };
    if let Some(raw) = repo.repo_bar_config.as_deref() {
        match serde_json::from_str::<DetailBarOverride>(raw) {
            Ok(ovr) => cfg = cfg.with_override(&ovr),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    repo = %repo.name,
                    "repo_bar_config: parse failed; ignoring"
                );
            }
        }
    }
    cfg.sanitize_repo_bar();
    cfg
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::{Repo, RepoId, Store};
    use std::path::PathBuf;

    fn test_repo(detail_bar_config: Option<&str>) -> Repo {
        Repo {
            id: RepoId(1),
            name: "demo".into(),
            path: PathBuf::from("/r"),
            branch_prefix: String::new(),
            custom_instructions: None,
            setup_script: None,
            archive_script: None,
            pinned_commands: None,
            related_repos: None,
            base_branch: None,
            detail_bar_config: detail_bar_config.map(|s| s.to_string()),
            detail_bar_height: None,
            detail_bar_widths: None,
            repo_bar_config: None,
            repo_bar_height: None,
            repo_bar_widths: None,
            hide_rules: Default::default(),
            created_at: 0,
            sort_order: 0,
        }
    }

    #[test]
    fn default_matches_documented_baseline() {
        let cfg = DetailBarConfig::default();
        assert!(cfg.visible);
        assert_eq!(cfg.height.percent, 30);
        assert_eq!(cfg.height.min_rows, 8);
        assert_eq!(cfg.height.max_rows, 18);
        assert_eq!(
            cfg.rows,
            vec![vec![
                vec!["session_summary".to_string()],
                vec!["recent_chat".to_string()],
                vec!["processes".to_string(), "recent_files".to_string()],
            ]]
        );
    }

    #[test]
    fn a_repo_without_a_repo_bar_has_no_body() {
        let repo = test_repo(Some(r#"{"rows":[[["git"]]]}"#));
        let cfg = resolve_repo_bar(&repo);
        assert!(cfg.rows.is_empty());
        assert!(!cfg.has_body());
        assert!(!cfg.reply_row);
        assert_eq!(cfg.chrome_rows(), DetailBarConfig::CHROME_ROWS_NO_REPLY + 1);
    }

    #[test]
    fn a_repo_bar_reads_only_its_own_column() {
        let mut repo = test_repo(None);
        repo.repo_bar_config = Some(r#"{"containers":[["mine"],[]],"bottom_rule":false}"#.into());
        let cfg = resolve_repo_bar(&repo);
        assert_eq!(cfg.rows, vec![vec![vec!["mine".to_string()], vec![]]]);
        assert!(cfg.has_body());
        assert!(!cfg.bottom_rule);
        assert_eq!(cfg.chrome_rows(), DetailBarConfig::CHROME_ROWS_NO_REPLY);
    }

    #[test]
    fn an_empty_repo_bar_layout_stays_empty() {
        let mut repo = test_repo(None);
        repo.repo_bar_config = Some(r#"{"containers":[[]]}"#.into());
        let cfg = resolve_repo_bar(&repo);
        assert_eq!(cfg.rows, empty_repo_bar_rows());
        assert!(!cfg.has_body());
        repo.repo_bar_config = Some(r#"{"rows":[]}"#.into());
        assert!(resolve_repo_bar(&repo).rows.is_empty());
        repo.repo_bar_config = Some("not json".into());
        assert!(!resolve_repo_bar(&repo).has_body());
    }

    #[test]
    fn default_round_trips_through_json() {
        let cfg = DetailBarConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: DetailBarConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(cfg, parsed);
    }

    #[test]
    fn parsing_empty_object_yields_default() {
        let parsed: DetailBarConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(parsed, DetailBarConfig::default());
    }

    #[test]
    fn parsing_partial_blob_fills_missing_with_defaults() {
        let parsed: DetailBarConfig = serde_json::from_str(r#"{"visible": false}"#).unwrap();
        assert!(!parsed.visible);
        assert_eq!(parsed.height, Height::default());
        assert_eq!(parsed.rows, DetailBarConfig::default().rows);
    }

    #[test]
    fn parsing_containers_list_of_lists() {
        let parsed: DetailBarConfig =
            serde_json::from_str(r#"{"containers": [["a", "b"], ["c"]]}"#).unwrap();
        assert_eq!(
            parsed.rows,
            vec![vec![
                vec!["a".to_string(), "b".to_string()],
                vec!["c".to_string()]
            ]]
        );
    }

    #[test]
    fn parsing_unknown_fields_succeeds() {
        let json = r#"{"unknown_future_field": 123, "visible": true}"#;
        let parsed: DetailBarConfig = serde_json::from_str(json).unwrap();
        assert!(parsed.visible);
    }

    #[test]
    fn has_body_true_when_any_container_non_empty() {
        let cfg = DetailBarConfig {
            rows: vec![vec![vec![], vec!["x".into()]]],
            ..Default::default()
        };
        assert!(cfg.has_body());
    }

    #[test]
    fn has_body_false_when_all_containers_empty() {
        let cfg = DetailBarConfig {
            rows: vec![vec![vec![], vec![]]],
            ..Default::default()
        };
        assert!(!cfg.has_body());
    }

    #[test]
    fn height_for_uses_the_dragged_height_within_bounds() {
        let cfg = DetailBarConfig::default();
        assert_eq!(cfg.height_for(50, None), cfg.preferred_height(50));
        assert_eq!(cfg.height_for(50, Some(30)), 30);
        // Never squeezes the list below its minimum...
        assert_eq!(
            cfg.height_for(50, Some(49)),
            50 - DetailBarConfig::LIST_MIN_ROWS
        );
        // ...nor the bar below min_rows.
        assert_eq!(cfg.height_for(50, Some(1)), cfg.height.min_rows);
    }

    #[test]
    fn height_for_falls_back_when_the_list_minimum_cannot_hold() {
        let cfg = DetailBarConfig::default();
        let lo = cfg.minimum_height().max(cfg.chrome_rows() + 2);
        let tight = lo + DetailBarConfig::LIST_MIN_ROWS;
        assert_eq!(cfg.drag_bounds(tight), Some((lo, lo)));
        assert_eq!(cfg.height_for(tight, Some(30)), lo);
        assert_eq!(cfg.drag_bounds(tight - 1), None);
        assert_eq!(
            cfg.height_for(tight - 1, Some(30)),
            cfg.preferred_height(tight - 1)
        );
    }

    #[test]
    fn height_for_ignores_the_dragged_height_without_a_body() {
        let cfg = DetailBarConfig {
            rows: vec![vec![vec![], vec![]]],
            ..Default::default()
        };
        assert_eq!(cfg.height_for(50, Some(30)), cfg.chrome_rows());
    }

    #[test]
    fn preferred_height_clamps_to_min_on_short_terminal() {
        assert_eq!(DetailBarConfig::default().preferred_height(20), 8);
    }

    #[test]
    fn preferred_height_returns_target_in_range() {
        assert_eq!(DetailBarConfig::default().preferred_height(50), 15);
    }

    #[test]
    fn preferred_height_clamps_to_max_on_tall_terminal() {
        assert_eq!(DetailBarConfig::default().preferred_height(100), 18);
    }

    #[test]
    fn preferred_height_returns_chrome_when_no_body() {
        let cfg = DetailBarConfig {
            rows: vec![vec![vec![], vec![]]],
            ..Default::default()
        };
        // The default bottom rule is chrome too: 5 rows.
        assert_eq!(cfg.preferred_height(20), DetailBarConfig::CHROME_ROWS + 1);
        assert_eq!(cfg.preferred_height(100), DetailBarConfig::CHROME_ROWS + 1);
    }

    #[test]
    fn minimum_height_chrome_only_when_no_body() {
        let cfg = DetailBarConfig {
            rows: vec![vec![vec![]]],
            bottom_rule: false,
            ..Default::default()
        };
        assert_eq!(cfg.minimum_height(), DetailBarConfig::CHROME_ROWS);
    }

    #[test]
    fn minimum_height_uses_min_rows_when_body_present() {
        let cfg = DetailBarConfig::default();
        assert_eq!(cfg.minimum_height(), cfg.height.min_rows);
    }

    #[test]
    fn sanitize_clamps_percent_low() {
        let mut cfg = DetailBarConfig::default();
        cfg.height.percent = 0;
        cfg.sanitize();
        assert_eq!(cfg.height.percent, 5);
    }

    #[test]
    fn sanitize_clamps_percent_high() {
        let mut cfg = DetailBarConfig::default();
        cfg.height.percent = 200;
        cfg.sanitize();
        assert_eq!(cfg.height.percent, 80);
    }

    #[test]
    fn sanitize_clamps_min_rows() {
        let mut cfg = DetailBarConfig::default();
        cfg.height.min_rows = 1;
        cfg.sanitize();
        assert_eq!(cfg.height.min_rows, 4);
    }

    #[test]
    fn sanitize_clamps_max_rows() {
        let mut cfg = DetailBarConfig::default();
        cfg.height.max_rows = 200;
        cfg.sanitize();
        assert_eq!(cfg.height.max_rows, 60);
    }

    #[test]
    fn sanitize_swaps_inverted_min_max() {
        let mut cfg = DetailBarConfig::default();
        cfg.height.min_rows = 20;
        cfg.height.max_rows = 10;
        cfg.sanitize();
        assert_eq!(cfg.height.min_rows, 10);
        assert_eq!(cfg.height.max_rows, 20);
    }

    #[test]
    fn sanitize_resets_default_when_containers_empty() {
        let mut cfg = DetailBarConfig {
            rows: vec![vec![]],
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.rows, DetailBarConfig::default().rows);
    }

    #[test]
    fn sanitize_truncates_containers_to_four() {
        let mut cfg = DetailBarConfig {
            rows: vec![vec![
                vec!["a".into()],
                vec!["b".into()],
                vec!["c".into()],
                vec!["d".into()],
                vec!["e".into()],
                vec!["f".into()],
            ]],
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.rows[0].len(), 4);
        assert_eq!(cfg.rows[0][0], vec!["a".to_string()]);
        assert_eq!(cfg.rows[0][3], vec!["d".to_string()]);
    }

    #[test]
    fn sanitize_leaves_empty_inner_lists_alone() {
        let mut cfg = DetailBarConfig {
            rows: vec![vec![vec!["a".into()], vec![], vec!["b".into()]]],
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.rows[0].len(), 3);
        assert!(cfg.rows[0][1].is_empty());
    }

    #[test]
    fn with_override_none_returns_base() {
        let cfg = DetailBarConfig::default();
        let ovr = DetailBarOverride::default();
        assert_eq!(cfg.clone().with_override(&ovr), cfg);
    }

    #[test]
    fn with_override_replaces_visible() {
        let cfg = DetailBarConfig::default();
        let ovr = DetailBarOverride {
            visible: Some(false),
            ..Default::default()
        };
        assert!(!cfg.with_override(&ovr).visible);
    }

    #[test]
    fn bottom_rule_defaults_on_and_overrides_per_repo() {
        let cfg: DetailBarConfig = serde_json::from_str("{}").unwrap();
        assert!(cfg.bottom_rule);
        let ovr: DetailBarOverride = serde_json::from_str(r#"{"bottom_rule": false}"#).unwrap();
        assert!(!cfg.with_override(&ovr).bottom_rule);
    }

    /// The rule is chrome: a body-less bar grows by it.
    #[test]
    fn bottom_rule_adds_a_chrome_row() {
        let cfg = DetailBarConfig {
            rows: vec![vec![vec![], vec![]]],
            bottom_rule: true,
            ..DetailBarConfig::default()
        };
        assert_eq!(cfg.chrome_rows(), DetailBarConfig::CHROME_ROWS + 1);
        assert_eq!(cfg.minimum_height(), DetailBarConfig::CHROME_ROWS + 1);
        assert_eq!(cfg.preferred_height(100), DetailBarConfig::CHROME_ROWS + 1);
    }

    #[test]
    fn with_override_replaces_height_per_field() {
        let cfg = DetailBarConfig::default();
        let ovr = DetailBarOverride {
            height: Some(HeightOverride {
                percent: Some(50),
                ..Default::default()
            }),
            ..Default::default()
        };
        let merged = cfg.with_override(&ovr);
        assert_eq!(merged.height.percent, 50);
        assert_eq!(merged.height.min_rows, 8);
        assert_eq!(merged.height.max_rows, 18);
    }

    #[test]
    fn with_override_whole_replaces_containers_when_some() {
        let cfg = DetailBarConfig::default();
        let ovr = DetailBarOverride {
            rows: Some(vec![vec![vec!["recent_chat".into()]]]),
            ..Default::default()
        };
        let merged = cfg.with_override(&ovr);
        assert_eq!(merged.rows, vec![vec![vec!["recent_chat".to_string()]]]);
    }

    #[test]
    fn with_override_leaves_containers_when_none() {
        let cfg = DetailBarConfig::default();
        let ovr = DetailBarOverride {
            rows: None,
            ..Default::default()
        };
        let merged = cfg.clone().with_override(&ovr);
        assert_eq!(merged.rows, cfg.rows);
    }

    #[test]
    fn override_round_trips_through_json() {
        let ovr = DetailBarOverride {
            visible: Some(false),
            height: Some(HeightOverride {
                percent: Some(20),
                min_rows: None,
                max_rows: None,
            }),
            rows: Some(vec![vec![vec!["recent_chat".into()]]]),
            bottom_rule: Some(true),
        };
        let json = serde_json::to_string(&ovr).unwrap();
        let parsed: DetailBarOverride = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.visible, Some(false));
        assert_eq!(parsed.bottom_rule, Some(true));
        assert_eq!(parsed.height.unwrap().percent, Some(20));
        assert_eq!(
            parsed.rows.unwrap(),
            vec![vec![vec!["recent_chat".to_string()]]]
        );
    }

    #[test]
    fn empty_override_object_parses() {
        let parsed: DetailBarOverride = serde_json::from_str("{}").unwrap();
        assert!(parsed.visible.is_none());
        assert!(parsed.height.is_none());
        assert!(parsed.rows.is_none());
    }

    #[test]
    fn resolve_global_only_returns_default_when_unset() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(resolve_global_only(&store), DetailBarConfig::default());
    }

    #[test]
    fn resolve_global_only_logs_and_defaults_on_malformed() {
        let store = Store::open_in_memory().unwrap();
        store.set_setting("detail_bar_config", "{not json").unwrap();
        assert_eq!(resolve_global_only(&store), DetailBarConfig::default());
    }

    #[test]
    fn resolve_global_only_clamps_via_sanitize() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_setting("detail_bar_config", r#"{"height": {"percent": 200}}"#)
            .unwrap();
        assert_eq!(resolve_global_only(&store).height.percent, 80);
    }

    #[test]
    fn resolve_returns_default_when_nothing_set() {
        let store = Store::open_in_memory().unwrap();
        let repo = test_repo(None);
        assert_eq!(resolve(&repo, &store), DetailBarConfig::default());
    }

    #[test]
    fn resolve_uses_global_when_only_global_set() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_setting("detail_bar_config", r#"{"visible": false}"#)
            .unwrap();
        let repo = test_repo(None);
        assert!(!resolve(&repo, &store).visible);
    }

    #[test]
    fn resolve_applies_repo_override_on_top_of_global() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_setting("detail_bar_config", r#"{"visible": false}"#)
            .unwrap();
        let repo = test_repo(Some(r#"{"visible": true}"#));
        assert!(resolve(&repo, &store).visible);
    }

    #[test]
    fn resolve_falls_back_when_global_json_malformed() {
        let store = Store::open_in_memory().unwrap();
        store.set_setting("detail_bar_config", "{not json").unwrap();
        let repo = test_repo(None);
        assert_eq!(resolve(&repo, &store), DetailBarConfig::default());
    }

    #[test]
    fn resolve_ignores_repo_override_when_malformed() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_setting("detail_bar_config", r#"{"visible": false}"#)
            .unwrap();
        let repo = test_repo(Some("not json"));
        assert!(!resolve(&repo, &store).visible);
    }

    #[test]
    fn resolve_clamps_out_of_range_percent() {
        let store = Store::open_in_memory().unwrap();
        store
            .set_setting("detail_bar_config", r#"{"height": {"percent": 200}}"#)
            .unwrap();
        let repo = test_repo(None);
        assert_eq!(resolve(&repo, &store).height.percent, 80);
    }

    #[test]
    fn resolve_repo_override_whole_replaces_containers() {
        let store = Store::open_in_memory().unwrap();
        let repo = test_repo(Some(r#"{"containers": [["recent_chat"]]}"#));
        assert_eq!(
            resolve(&repo, &store).rows,
            vec![vec![vec!["recent_chat".to_string()]]]
        );
    }

    #[test]
    fn resolve_legacy_blob_silently_ignores_sections() {
        // Stored blobs from the previous schema have a top-level `sections`
        // key. Serde silently drops unknown fields, so legacy blobs parse
        // to: their preserved scalars (visible/height) + default containers.
        let store = Store::open_in_memory().unwrap();
        let legacy = r#"{
        "visible": false,
        "height": {"percent": 25, "min_rows": 8, "max_rows": 18},
        "sections": {"session_summary": true, "recent_chat": false, "procs_and_files": true}
    }"#;
        store.set_setting("detail_bar_config", legacy).unwrap();
        let repo = test_repo(None);
        let cfg = resolve(&repo, &store);
        assert!(!cfg.visible);
        assert_eq!(cfg.height.percent, 25);
        assert_eq!(cfg.rows, DetailBarConfig::default().rows);
    }

    #[test]
    fn rows_key_wins_over_legacy_containers() {
        let parsed: DetailBarConfig =
            serde_json::from_str(r#"{"rows": [[["a"]], [["b"], ["c"]]], "containers": [["z"]]}"#)
                .unwrap();
        assert_eq!(
            parsed.rows,
            vec![
                vec![vec!["a".to_string()]],
                vec![vec!["b".to_string()], vec!["c".to_string()]],
            ]
        );
        let ovr: DetailBarOverride = serde_json::from_str(r#"{"containers": [["z"]]}"#).unwrap();
        assert_eq!(ovr.rows, Some(vec![vec![vec!["z".to_string()]]]));
    }

    /// One row writes the key older versions read; a stack writes `rows`.
    #[test]
    fn serializes_one_row_as_containers_and_a_stack_as_rows() {
        let json = serde_json::to_value(DetailBarConfig::default()).unwrap();
        assert!(json.get("rows").is_none());
        assert_eq!(json["containers"].as_array().map(Vec::len), Some(3));
        let two = DetailBarConfig {
            rows: vec![vec![vec!["a".into()]], vec![vec!["b".into()]]],
            ..Default::default()
        };
        let json = serde_json::to_value(&two).unwrap();
        assert!(json.get("containers").is_none());
        assert_eq!(json["rows"], serde_json::json!([[["a"]], [["b"]]]));
        let ovr = DetailBarOverride {
            rows: Some(two.rows.clone()),
            ..Default::default()
        };
        let back: DetailBarOverride =
            serde_json::from_value(serde_json::to_value(&ovr).unwrap()).unwrap();
        assert_eq!(back, ovr);
    }

    #[test]
    fn sanitize_drops_rows_without_containers_and_caps_each_row() {
        let five: Containers = (0..5).map(|i| vec![i.to_string()]).collect();
        let mut cfg = DetailBarConfig {
            rows: vec![vec![], five.clone(), five],
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.rows.len(), 2);
        assert!(cfg.rows.iter().all(|r| r.len() == MAX_CONTAINERS));
    }

    #[test]
    fn preferred_height_grows_for_a_stack_of_rows() {
        let row = vec![vec!["a".to_string()]];
        let mut cfg = DetailBarConfig {
            rows: vec![row.clone(); 6],
            ..Default::default()
        };
        // Chrome less its two rules (3) plus a 3-line box per row (18),
        // capped at `max_rows` (18).
        assert_eq!(cfg.preferred_height(50), 18);
        // Two rows get both boxes (3 + 6) over `min_rows` (8).
        cfg.rows = vec![row.clone(); 2];
        assert_eq!(cfg.preferred_height(25), 9);
        cfg.rows = vec![row.clone(); 6];
        // Never past what leaves the list its minimum...
        assert_eq!(cfg.preferred_height(25), 15);
        // ...nor past `max_rows`: rows beyond it drop off.
        cfg.rows = vec![row.clone(); 8];
        assert_eq!(cfg.preferred_height(100), 18);
        cfg.height.max_rows = 8;
        assert_eq!(cfg.preferred_height(100), 8);
        // Empty rows take no space.
        cfg.height.max_rows = 18;
        cfg.rows = vec![row, vec![vec![]], vec![vec![], vec![]]];
        assert_eq!(
            cfg.preferred_height(50),
            DetailBarConfig::default().preferred_height(50)
        );
        // A single row is sized as before.
        assert_eq!(DetailBarConfig::default().preferred_height(25), 8);
    }

    #[test]
    fn row_widths_round_trip() {
        assert_eq!(
            DetailBarConfig::parse_row_widths("30,50;;20,20"),
            Some(vec![vec![30, 50], vec![], vec![20, 20]])
        );
        // The single-row format is row 0; a malformed row shares evenly.
        assert_eq!(
            DetailBarConfig::parse_row_widths("30,50"),
            Some(vec![vec![30, 50]])
        );
        assert_eq!(
            DetailBarConfig::parse_row_widths("x;1,2"),
            Some(vec![vec![], vec![1, 2]])
        );
        assert_eq!(DetailBarConfig::parse_row_widths(";"), None);
        assert_eq!(
            DetailBarConfig::format_row_widths(&[vec![30, 50], vec![], vec![1]]),
            "30,50;;1"
        );
    }

    #[test]
    fn widths_round_trip_and_reject_malformed() {
        assert_eq!(
            DetailBarConfig::parse_widths("30, 50,40"),
            Some(vec![30, 50, 40])
        );
        assert_eq!(
            DetailBarConfig::format_widths(&[30, 50, 40]),
            "30,50,40".to_string()
        );
        for bad in ["", "30,,40", "30,0", "-1,4", "a,b"] {
            assert_eq!(DetailBarConfig::parse_widths(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn container_widths_keep_the_minimum_while_it_fits() {
        // Purely proportional, summing to the room.
        assert_eq!(
            DetailBarConfig::container_widths(&[2, 1, 1], 160),
            vec![80, 40, 40]
        );
        assert_eq!(
            DetailBarConfig::container_widths(&[1, 1, 1], 100),
            vec![34, 33, 33]
        );
        // A container dragged to the minimum at 118 columns stays there at 78.
        let w = DetailBarConfig::container_widths(&[12, 53, 53], 78);
        assert_eq!(w, vec![12, 33, 33]);
        // Pinning one can push another under: both pin.
        let w = DetailBarConfig::container_widths(&[1, 2, 50], 40);
        assert_eq!(w, vec![12, 12, 16]);
        // Too narrow for every minimum: proportional, still summing.
        let w = DetailBarConfig::container_widths(&[1, 1, 4], 30);
        assert_eq!(w.iter().sum::<u16>(), 30);
        assert_eq!(w, vec![5, 5, 20]);
    }
}

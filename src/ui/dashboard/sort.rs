//! Pure sort and fold helpers for the by-repo view.

use crate::ui::dashboard::status::Status;

/// Per-repo status counts. Mirrors the design's `RepoCounts` shape.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatusCounts {
    pub question: u32,
    pub stalled: u32,
    pub waiting: u32,
    pub thinking: u32,
    pub complete: u32,
    pub idle: u32,
}

impl FromIterator<Status> for StatusCounts {
    fn from_iter<I: IntoIterator<Item = Status>>(iter: I) -> Self {
        let mut c = Self::default();
        for s in iter {
            match s {
                Status::Question => c.question += 1,
                Status::Stalled => c.stalled += 1,
                Status::Waiting => c.waiting += 1,
                Status::Thinking => c.thinking += 1,
                Status::Complete => c.complete += 1,
                Status::Idle => c.idle += 1,
            }
        }
        c
    }
}

impl StatusCounts {
    pub fn total(&self) -> u32 {
        self.question + self.stalled + self.waiting + self.thinking + self.complete + self.idle
    }
}

/// How a repo's workspaces are ordered on the by-repo view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortMode {
    /// Most-recently-active first, coarsely bucketed, with freshly blocked
    /// rows pinned on top. The default: in a repo with many workspaces,
    /// status ordering reshuffles the list out from under you every time an
    /// agent changes state, and what you were reaching for moves.
    #[default]
    Recency,
    /// Most urgent first by status priority, newest first within a status.
    /// The escape hatch for triage-by-position.
    Status,
}

impl SortMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SortMode::Recency => "recency",
            SortMode::Status => "status",
        }
    }

    /// Parse a persisted setting value. Unrecognised values fall back to the
    /// default rather than erroring — a hand-edited settings row should not
    /// break the dashboard.
    pub fn from_str_or_default(s: &str) -> Self {
        match s {
            "status" => SortMode::Status,
            _ => SortMode::Recency,
        }
    }

    /// Next mode in the `O`-key cycle.
    pub fn cycle(self) -> Self {
        match self {
            SortMode::Recency => SortMode::Status,
            SortMode::Status => SortMode::Recency,
        }
    }
}

/// How long a blocked workspace keeps its pin at the top of the list, unless
/// the `dashboard_blocked_pin_max_age_secs` setting overrides it. Past this,
/// it sorts on age like anything else — long-lived workspaces that sit
/// blocked for days are exactly what the pin must not camp on.
pub const BLOCKED_PIN_MAX_AGE_DEFAULT_SECS: u64 = 24 * 60 * 60;

/// Upper bounds of the recency buckets, in seconds. The first bucket orders
/// by name so two agents working right now never trade places; older buckets
/// order newest first by exact timestamp, which quiet rows never reorder.
const RECENCY_TIERS: [u64; 5] = [
    2 * 60,      // under 2m — active right now
    10 * 60,     // under 10m
    60 * 60,     // under 1h
    6 * 60 * 60, // under 6h
    24 * 60 * 60,
];

/// Which recency bucket an age falls in. Lower = more recent. A row that has
/// never been active (`None`) sorts below every bucket.
fn recency_tier(ago_secs: Option<u64>) -> u8 {
    let Some(age) = ago_secs else {
        return RECENCY_TIERS.len() as u8 + 1;
    };
    RECENCY_TIERS
        .iter()
        .position(|bound| age < *bound)
        .unwrap_or(RECENCY_TIERS.len()) as u8
}

/// Whether a row earns the top-of-list pin: it is blocked on the user *and*
/// it went quiet recently enough that the block is probably still live.
///
/// `Waiting` is deliberately excluded — it means parked on something external
/// (a build, CI), which needs no answer from the user.
fn is_pinned(status: Status, ago_secs: Option<u64>, pin_max_age_secs: u64) -> bool {
    if !matches!(status, Status::Question | Status::Stalled) {
        return false;
    }
    ago_secs.is_some_and(|age| age < pin_max_age_secs)
}

/// The fields the shared workspace comparator reads.
///
/// Both the by-repo renderer and the nav-index builder project their own row
/// type through this trait and call [`order_workspaces`], so the two orderings
/// cannot drift. They must not: the two walk a shared flat index, so a
/// disagreement selects a different row than the one highlighted on screen.
pub trait SortRow {
    fn sort_status(&self) -> Status;
    /// Seconds since this workspace was last active; `None` if it never was.
    fn sort_ago_secs(&self) -> Option<u64>;
    /// Epoch-ms of last activity. Orders older tiers: whole-second ages tie
    /// and untie as the clock ticks, which would swap quiet rows.
    fn sort_last_active_ms(&self) -> Option<i64>;
    /// The row's display name, used as the final tiebreak so the order is
    /// total — equal keys must not depend on input order.
    fn sort_name(&self) -> &str;
}

/// Order a repo's workspaces for display. Both modes order rows that tie on
/// their leading key by recency, then name, so neither leaks input order.
pub fn order_workspaces<T: SortRow>(items: &mut [T], mode: SortMode, pin_max_age_secs: u64) {
    // Tier 0 ignores exact age so live rows hold still.
    let recency = |w: &T| {
        let tier = recency_tier(w.sort_ago_secs());
        let newest_first = if tier == 0 {
            None
        } else {
            w.sort_last_active_ms()
        };
        (tier, std::cmp::Reverse(newest_first))
    };
    // Lower sorts first: urgent statuses, or pinned rows.
    let lead = |w: &T| match mode {
        SortMode::Status => std::cmp::Reverse(w.sort_status().priority()),
        SortMode::Recency => std::cmp::Reverse(
            is_pinned(w.sort_status(), w.sort_ago_secs(), pin_max_age_secs).into(),
        ),
    };
    items.sort_by(|a, b| {
        (lead(a), recency(a))
            .cmp(&(lead(b), recency(b)))
            .then_with(|| a.sort_name().cmp(b.sort_name()))
    });
}

/// Default fold state for a repo. `true` = folded by default.
/// Only empty repos start folded; any repo with workspaces starts expanded.
pub fn default_fold(c: StatusCounts) -> bool {
    c.total() == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(q: u32, s: u32, w: u32, t: u32, c: u32, i: u32) -> StatusCounts {
        StatusCounts {
            question: q,
            stalled: s,
            waiting: w,
            thinking: t,
            complete: c,
            idle: i,
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    struct Row {
        name: &'static str,
        status: Status,
        ago_secs: Option<u64>,
        last_ms: Option<i64>,
    }

    impl SortRow for Row {
        fn sort_status(&self) -> Status {
            self.status
        }
        fn sort_ago_secs(&self) -> Option<u64> {
            self.ago_secs
        }
        fn sort_last_active_ms(&self) -> Option<i64> {
            self.last_ms
        }
        fn sort_name(&self) -> &str {
            self.name
        }
    }

    const MIN: u64 = 60;
    const HOUR: u64 = 60 * 60;
    const NOW_MS: i64 = 1_000_000_000;

    /// A row with an age but nothing to pin it.
    fn row(name: &'static str, ago_secs: u64) -> Row {
        Row {
            name,
            status: Status::Thinking,
            ago_secs: Some(ago_secs),
            last_ms: Some(NOW_MS - ago_secs as i64 * 1000),
        }
    }

    fn with_status(name: &'static str, status: Status, ago_secs: u64) -> Row {
        Row {
            name,
            status,
            ago_secs: Some(ago_secs),
            last_ms: Some(NOW_MS - ago_secs as i64 * 1000),
        }
    }

    fn blocked(name: &'static str, ago_secs: u64) -> Row {
        with_status(name, Status::Question, ago_secs)
    }

    fn ordered(mut rows: Vec<Row>, mode: SortMode) -> Vec<&'static str> {
        order_workspaces(&mut rows, mode, BLOCKED_PIN_MAX_AGE_DEFAULT_SECS);
        rows.iter().map(|r| r.name).collect()
    }

    #[test]
    fn status_mode_puts_most_urgent_first() {
        let rows = vec![
            with_status("idle", Status::Idle, 1),
            with_status("stalled", Status::Stalled, 1),
            with_status("thinking", Status::Thinking, 1),
            with_status("question", Status::Question, 1),
        ];
        assert_eq!(
            ordered(rows, SortMode::Status),
            vec!["stalled", "question", "thinking", "idle"]
        );
    }

    #[test]
    fn status_mode_orders_equal_statuses_newest_first() {
        let rows = vec![
            with_status("a-oldest", Status::Idle, 40 * 24 * HOUR),
            with_status("b-older", Status::Idle, 20 * HOUR),
            with_status("c-newest", Status::Idle, 7 * HOUR),
            with_status("question", Status::Question, 50 * 24 * HOUR),
        ];
        assert_eq!(
            ordered(rows, SortMode::Status),
            vec!["question", "c-newest", "b-older", "a-oldest"]
        );
    }

    #[test]
    fn status_mode_keeps_name_order_inside_the_active_tier() {
        let rows = vec![row("zebra", 5), row("alpha", 100)];
        assert_eq!(ordered(rows, SortMode::Status), vec!["alpha", "zebra"]);
    }

    #[test]
    fn recency_orders_fresher_tiers_first() {
        let rows = vec![
            row("six-hours", 7 * HOUR),
            row("seconds", 30),
            row("half-hour", 30 * MIN),
            row("five-minutes", 5 * MIN),
        ];
        assert_eq!(
            ordered(rows, SortMode::Recency),
            vec!["seconds", "five-minutes", "half-hour", "six-hours"]
        );
    }

    #[test]
    fn recency_keeps_name_order_inside_the_active_tier() {
        // Both under 2m: two agents working right now must not trade places.
        let rows = vec![row("zebra", 5), row("alpha", 100)];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["alpha", "zebra"]);
    }

    #[test]
    fn recency_orders_older_tiers_newest_first() {
        let rows = vec![row("a-old", 20 * HOUR), row("z-new", 7 * HOUR)];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["z-new", "a-old"]);
        let rows = vec![row("a", 40 * 24 * HOUR), row("b", 2 * 24 * HOUR)];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["b", "a"]);
    }

    #[test]
    fn recency_does_not_swap_quiet_rows_as_whole_second_ages_tick() {
        // Last active 500ms apart, names opposite to recency: floored ages
        // alternate between tied and untied, but the order must not.
        let at = |now_ms: i64| {
            let mk = |name, last_ms: i64| Row {
                name,
                status: Status::Thinking,
                ago_secs: Some(((now_ms - last_ms) / 1000) as u64),
                last_ms: Some(last_ms),
            };
            ordered(
                vec![mk("a-old", 1_000_000), mk("z-new", 1_000_500)],
                SortMode::Recency,
            )
        };
        for now_ms in [1_120_600, 1_121_100, 1_121_600, 1_122_100] {
            assert_eq!(at(now_ms), vec!["z-new", "a-old"], "at {now_ms}");
        }
    }

    #[test]
    fn recency_breaks_exact_timestamp_ties_by_name() {
        let rows = vec![row("b", 3 * HOUR), row("a", 3 * HOUR)];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["a", "b"]);
    }

    #[test]
    fn recency_orders_pinned_rows_in_one_older_tier_newest_first() {
        let rows = vec![blocked("a-old", 50 * MIN), blocked("z-new", 20 * MIN)];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["z-new", "a-old"]);
    }

    #[test]
    fn recency_orders_never_active_rows_by_name() {
        let never = |name| Row {
            name,
            status: Status::Idle,
            ago_secs: None,
            last_ms: None,
        };
        let rows = vec![never("b"), never("a")];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["a", "b"]);
    }

    #[test]
    fn recency_sorts_never_active_rows_last() {
        let rows = vec![
            Row {
                name: "never",
                status: Status::Idle,
                ago_secs: None,
                last_ms: None,
            },
            row("ancient", 30 * 24 * HOUR),
        ];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["ancient", "never"]);
    }

    #[test]
    fn recency_pins_a_freshly_blocked_row_above_newer_activity() {
        let rows = vec![row("busy", 5), blocked("asked-me", 22 * MIN)];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["asked-me", "busy"]);
    }

    #[test]
    fn recency_drops_a_long_stale_blocked_row_out_of_the_pin() {
        // The complaint this mode exists for: a workspace parked blocked for
        // weeks must not camp at the top of the repo.
        let rows = vec![row("busy", 5), blocked("blocked-for-weeks", 21 * 24 * HOUR)];
        assert_eq!(
            ordered(rows, SortMode::Recency),
            vec!["busy", "blocked-for-weeks"]
        );
    }

    #[test]
    fn recency_expires_the_pin_exactly_at_the_cutoff() {
        let mut rows = vec![row("busy", 5), blocked("edge", 100)];
        order_workspaces(&mut rows, SortMode::Recency, 100);
        assert_eq!(
            rows.iter().map(|r| r.name).collect::<Vec<_>>(),
            vec!["busy", "edge"],
            "a row exactly at the cutoff is already too old to pin"
        );
    }

    #[test]
    fn recency_orders_pinned_rows_among_themselves_by_recency() {
        let rows = vec![blocked("older", 3 * HOUR), blocked("newer", 3 * MIN)];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["newer", "older"]);
    }

    #[test]
    fn recency_does_not_pin_waiting_rows() {
        // Waiting means parked on a build or CI — it needs nothing from the
        // user, so it earns no pin.
        let rows = vec![
            row("busy", 5),
            with_status("on-ci", Status::Waiting, 10 * MIN),
        ];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["busy", "on-ci"]);
    }

    #[test]
    fn recency_pins_stalled_rows_too() {
        let rows = vec![
            row("busy", 5),
            with_status("stalled", Status::Stalled, 10 * MIN),
        ];
        assert_eq!(ordered(rows, SortMode::Recency), vec!["stalled", "busy"]);
    }

    #[test]
    fn sort_mode_round_trips_through_its_setting_value() {
        for mode in [SortMode::Recency, SortMode::Status] {
            assert_eq!(SortMode::from_str_or_default(mode.as_str()), mode);
        }
    }

    #[test]
    fn unknown_sort_mode_setting_falls_back_to_the_default() {
        assert_eq!(
            SortMode::from_str_or_default("nonsense"),
            SortMode::default()
        );
    }

    #[test]
    fn default_fold_empty_repo_is_folded() {
        assert!(default_fold(counts(0, 0, 0, 0, 0, 0)));
    }

    #[test]
    fn default_fold_idle_repo_is_expanded() {
        assert!(!default_fold(counts(0, 0, 0, 0, 0, 3)));
    }

    #[test]
    fn default_fold_complete_repo_is_expanded() {
        assert!(!default_fold(counts(0, 0, 0, 0, 5, 0)));
    }

    #[test]
    fn default_fold_thinking_is_expanded() {
        assert!(!default_fold(counts(0, 0, 0, 1, 0, 0)));
    }

    #[test]
    fn status_counts_from_iter() {
        let c = StatusCounts::from_iter([
            Status::Question,
            Status::Stalled,
            Status::Stalled,
            Status::Idle,
        ]);
        assert_eq!(c.question, 1);
        assert_eq!(c.stalled, 2);
        assert_eq!(c.idle, 1);
        assert_eq!(c.total(), 4);
    }
}

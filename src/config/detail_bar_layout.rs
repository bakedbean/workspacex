//! Pure edits to a detail-bar layout (`rows` in [`DetailBarConfig`]),
//! for the dashboard's layout editor. Each edit takes the layout and a
//! cursor and returns where the cursor lands, or `None` when the edit
//! doesn't apply (moving past an edge, adding a fifth container to a
//! row…), leaving the layout untouched.
//!
//! A module appears at most once: [`place`] moves a module that is
//! already in the layout instead of duplicating it, and folds any
//! duplicates a hand-edited layout carries into that one copy.
//!
//! [`DetailBarConfig`]: super::detail_bar_config::DetailBarConfig

pub use super::detail_bar_config::{Containers, MAX_CONTAINERS, Rows};

/// A cursor: row, container within it, then slot within that.
pub type Pos = (usize, usize, usize);

/// Where module `id` sits, if it is placed.
pub fn find(rows: &Rows, id: &str) -> Option<Pos> {
    rows.iter().enumerate().find_map(|(r, row)| {
        row.iter()
            .enumerate()
            .find_map(|(c, mods)| mods.iter().position(|m| m == id).map(|s| (r, c, s)))
    })
}

/// Append `id` to container `(row, col)`, taking it out of wherever it
/// already was (every copy of it). `None` when that container doesn't
/// exist.
pub fn place(rows: &mut Rows, id: &str, (row, col): (usize, usize)) -> Option<Pos> {
    rows.get(row)?.get(col)?;
    remove_id(rows, id);
    let mods = &mut rows[row][col];
    mods.push(id.to_string());
    Some((row, col, mods.len() - 1))
}

/// Take every copy of `id` out of the layout. Returns whether any was
/// there.
pub fn remove_id(rows: &mut Rows, id: &str) -> bool {
    let mut found = false;
    for mods in rows.iter_mut().flatten() {
        let before = mods.len();
        mods.retain(|m| m != id);
        found |= mods.len() != before;
    }
    found
}

/// Take the module at `pos` out of the layout. Returns the cursor's new
/// slot: the module that slid into its place, else the one above.
pub fn remove(rows: &mut Rows, (row, col, slot): Pos) -> Option<Pos> {
    let mods = rows.get_mut(row)?.get_mut(col)?;
    if slot >= mods.len() {
        return None;
    }
    mods.remove(slot);
    Some((row, col, slot.min(mods.len().saturating_sub(1))))
}

/// Move the module at `pos` into the neighbouring container of its row
/// (`left` or right), keeping its slot where the target has room.
pub fn shift(rows: &mut Rows, (row, col, slot): Pos, left: bool) -> Option<Pos> {
    let containers = rows.get_mut(row)?;
    let target = neighbour(col, containers.len(), left)?;
    if slot >= containers[col].len() {
        return None;
    }
    let id = containers[col].remove(slot);
    let to = slot.min(containers[target].len());
    containers[target].insert(to, id);
    Some((row, target, to))
}

/// Swap the module at `pos` with the one above (`up`) or below it. At
/// the top (bottom) of its container it moves into the row above (below)
/// instead: to the bottom (top) of the container in the same column, or
/// the row's last container when it has fewer.
pub fn reorder(rows: &mut Rows, (row, col, slot): Pos, up: bool) -> Option<Pos> {
    let len = rows.get(row)?.get(col)?.len();
    if slot >= len {
        return None;
    }
    if let Some(other) = neighbour(slot, len, up) {
        rows[row][col].swap(slot, other);
        return Some((row, col, other));
    }
    let target = neighbour(row, rows.len(), up)?;
    let to_col = col.min(rows[target].len().checked_sub(1)?);
    let id = rows[row][col].remove(slot);
    let mods = &mut rows[target][to_col];
    let to = if up { mods.len() } else { 0 };
    mods.insert(to, id);
    Some((target, to_col, to))
}

/// Swap container `col` of `row` with its neighbour (`left` or right).
pub fn swap_container(rows: &mut Rows, row: usize, col: usize, left: bool) -> Option<usize> {
    let containers = rows.get_mut(row)?;
    let other = neighbour(col, containers.len(), left)?;
    containers.swap(col, other);
    Some(other)
}

/// Insert an empty container to the right of `col` in `row`. `None` at
/// [`MAX_CONTAINERS`].
pub fn add_container(rows: &mut Rows, row: usize, col: usize) -> Option<usize> {
    let containers = rows.get_mut(row)?;
    if containers.len() >= MAX_CONTAINERS {
        return None;
    }
    let at = (col + 1).min(containers.len());
    containers.insert(at, Vec::new());
    Some(at)
}

/// Delete container `col` of `row` and the modules in it. `None` for a
/// row's last container: delete the row instead ([`remove_row`]).
pub fn remove_container(rows: &mut Rows, row: usize, col: usize) -> Option<usize> {
    let containers = rows.get_mut(row)?;
    if containers.len() <= 1 || col >= containers.len() {
        return None;
    }
    containers.remove(col);
    Some(col.min(containers.len() - 1))
}

/// Insert a row holding one empty container above (`above`) or below
/// `row`. Returns the new row's index.
pub fn add_row(rows: &mut Rows, row: usize, above: bool) -> usize {
    let at = if above { row } else { row + 1 }.min(rows.len());
    rows.insert(at, vec![Vec::new()]);
    at
}

/// Delete `row` and everything in it. `None` for the last row: an empty
/// layout means "use the default", not "no body".
pub fn remove_row(rows: &mut Rows, row: usize) -> Option<usize> {
    if rows.len() <= 1 || row >= rows.len() {
        return None;
    }
    rows.remove(row);
    Some(row.min(rows.len() - 1))
}

/// Swap `row` with the one above (`up`) or below it.
pub fn swap_row(rows: &mut Rows, row: usize, up: bool) -> Option<usize> {
    let other = neighbour(row, rows.len(), up)?;
    rows.swap(row, other);
    Some(other)
}

/// Clamp a cursor into the layout: a real row, a real container in it,
/// and a real slot in that (slot 0 for an empty container).
pub fn clamp(rows: &Rows, (row, col, slot): Pos) -> Pos {
    let row = row.min(rows.len().saturating_sub(1));
    let containers = rows.get(row).map_or(0, Vec::len);
    let col = col.min(containers.saturating_sub(1));
    let len = rows.get(row).and_then(|r| r.get(col)).map_or(0, Vec::len);
    (row, col, slot.min(len.saturating_sub(1)))
}

fn neighbour(i: usize, len: usize, before: bool) -> Option<usize> {
    if i >= len {
        return None;
    }
    if before {
        i.checked_sub(1)
    } else {
        (i + 1 < len).then_some(i + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(spec: &[&[&str]]) -> Containers {
        spec.iter()
            .map(|c| c.iter().map(|s| s.to_string()).collect())
            .collect()
    }

    /// A one-row layout.
    fn layout(spec: &[&[&str]]) -> Rows {
        vec![row(spec)]
    }

    fn rows(spec: &[&[&[&str]]]) -> Rows {
        spec.iter().map(|r| row(r)).collect()
    }

    #[test]
    fn place_appends_new_module() {
        let mut l = layout(&[&["a"], &[]]);
        assert_eq!(place(&mut l, "b", (0, 1)), Some((0, 1, 0)));
        assert_eq!(l, layout(&[&["a"], &["b"]]));
    }

    #[test]
    fn place_moves_a_placed_module_instead_of_duplicating() {
        let mut l = rows(&[&[&["a", "b"]], &[&["c"]]]);
        assert_eq!(place(&mut l, "a", (1, 0)), Some((1, 0, 1)));
        assert_eq!(l, rows(&[&[&["b"]], &[&["c", "a"]]]));
    }

    #[test]
    fn place_folds_duplicates_into_one_copy() {
        let mut l = rows(&[&[&["a", "b", "a"], &["a"]], &[&["a"]]]);
        assert_eq!(place(&mut l, "a", (0, 1)), Some((0, 1, 0)));
        assert_eq!(l, rows(&[&[&["b"], &["a"]], &[&[]]]));
    }

    #[test]
    fn remove_id_takes_every_copy() {
        let mut l = rows(&[&[&["a", "b"]], &[&["a"]]]);
        assert!(remove_id(&mut l, "a"));
        assert_eq!(l, rows(&[&[&["b"]], &[&[]]]));
        assert!(!remove_id(&mut l, "a"));
    }

    #[test]
    fn place_into_missing_container_is_refused() {
        let mut l = layout(&[&["a"]]);
        assert_eq!(place(&mut l, "b", (0, 3)), None);
        assert_eq!(place(&mut l, "b", (1, 0)), None);
        assert_eq!(l, layout(&[&["a"]]));
    }

    #[test]
    fn remove_lands_on_next_then_previous_slot() {
        let mut l = layout(&[&["a", "b", "c"]]);
        assert_eq!(remove(&mut l, (0, 0, 1)), Some((0, 0, 1)));
        assert_eq!(l, layout(&[&["a", "c"]]));
        assert_eq!(remove(&mut l, (0, 0, 1)), Some((0, 0, 0)));
        assert_eq!(remove(&mut l, (0, 0, 0)), Some((0, 0, 0)));
        assert_eq!(l, layout(&[&[]]));
        assert_eq!(remove(&mut l, (0, 0, 0)), None);
    }

    #[test]
    fn shift_keeps_slot_where_target_has_room() {
        let mut l = layout(&[&["a", "b"], &["c", "d", "e"]]);
        assert_eq!(shift(&mut l, (0, 0, 1), false), Some((0, 1, 1)));
        assert_eq!(l, layout(&[&["a"], &["c", "b", "d", "e"]]));
        let mut l = layout(&[&["a", "b", "c"], &[]]);
        assert_eq!(shift(&mut l, (0, 0, 2), false), Some((0, 1, 0)));
        assert_eq!(l, layout(&[&["a", "b"], &["c"]]));
    }

    #[test]
    fn shift_past_an_edge_is_refused() {
        let mut l = layout(&[&["a"], &["b"]]);
        assert_eq!(shift(&mut l, (0, 0, 0), true), None);
        assert_eq!(shift(&mut l, (0, 1, 0), false), None);
        assert_eq!(l, layout(&[&["a"], &["b"]]));
    }

    #[test]
    fn reorder_swaps_within_container() {
        let mut l = layout(&[&["a", "b", "c"]]);
        assert_eq!(reorder(&mut l, (0, 0, 2), true), Some((0, 0, 1)));
        assert_eq!(l, layout(&[&["a", "c", "b"]]));
        // A single row has nowhere past its edges.
        assert_eq!(reorder(&mut l, (0, 0, 0), true), None);
        assert_eq!(reorder(&mut l, (0, 0, 2), false), None);
    }

    #[test]
    fn reorder_past_a_container_edge_crosses_rows() {
        let mut l = rows(&[&[&["a"], &["b", "c"]], &[&["d"]]]);
        // Down out of row 0's second container: the row below has one
        // container, so it lands at the top of that.
        assert_eq!(reorder(&mut l, (0, 1, 1), false), Some((1, 0, 0)));
        assert_eq!(l, rows(&[&[&["a"], &["b"]], &[&["c", "d"]]]));
        // And back up: to the bottom of the same column above.
        assert_eq!(reorder(&mut l, (1, 0, 0), true), Some((0, 0, 1)));
        assert_eq!(l, rows(&[&[&["a", "c"], &["b"]], &[&["d"]]]));
    }

    #[test]
    fn swap_container_moves_whole_column() {
        let mut l = layout(&[&["a"], &["b", "c"]]);
        assert_eq!(swap_container(&mut l, 0, 1, true), Some(0));
        assert_eq!(l, layout(&[&["b", "c"], &["a"]]));
        assert_eq!(swap_container(&mut l, 0, 0, true), None);
    }

    #[test]
    fn add_container_inserts_right_and_caps_each_row_at_max() {
        let mut l = rows(&[&[&["a"], &["b"]], &[&[]]]);
        assert_eq!(add_container(&mut l, 0, 0), Some(1));
        assert_eq!(l[0], row(&[&["a"], &[], &["b"]]));
        assert_eq!(add_container(&mut l, 0, 2), Some(3));
        assert_eq!(l[0].len(), MAX_CONTAINERS);
        assert_eq!(add_container(&mut l, 0, 0), None);
        // Another row has its own allowance.
        assert_eq!(add_container(&mut l, 1, 0), Some(1));
    }

    #[test]
    fn remove_container_keeps_each_rows_last_one() {
        let mut l = layout(&[&["a"], &["b"]]);
        assert_eq!(remove_container(&mut l, 0, 1), Some(0));
        assert_eq!(l, layout(&[&["a"]]));
        assert_eq!(remove_container(&mut l, 0, 0), None);
    }

    #[test]
    fn rows_can_be_added_swapped_and_removed() {
        let mut l = layout(&[&["a"]]);
        assert_eq!(add_row(&mut l, 0, false), 1);
        assert_eq!(add_row(&mut l, 0, true), 0);
        assert_eq!(l, rows(&[&[&[]], &[&["a"]], &[&[]]]));
        assert_eq!(swap_row(&mut l, 1, true), Some(0));
        assert_eq!(l, rows(&[&[&["a"]], &[&[]], &[&[]]]));
        assert_eq!(swap_row(&mut l, 0, true), None);
        assert_eq!(remove_row(&mut l, 2), Some(1));
        assert_eq!(remove_row(&mut l, 1), Some(0));
        assert_eq!(remove_row(&mut l, 0), None);
        assert_eq!(l, layout(&[&["a"]]));
    }

    #[test]
    fn clamp_pulls_cursor_into_layout() {
        let l = rows(&[&[&["a", "b"], &[]], &[&["c"]]]);
        assert_eq!(clamp(&l, (0, 5, 5)), (0, 1, 0));
        assert_eq!(clamp(&l, (0, 0, 9)), (0, 0, 1));
        assert_eq!(clamp(&l, (7, 3, 3)), (1, 0, 0));
    }

    #[test]
    fn find_locates_module() {
        let l = rows(&[&[&["a"], &["b", "c"]], &[&["d"]]]);
        assert_eq!(find(&l, "c"), Some((0, 1, 1)));
        assert_eq!(find(&l, "d"), Some((1, 0, 0)));
        assert_eq!(find(&l, "z"), None);
    }
}

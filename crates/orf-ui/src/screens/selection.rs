// SPDX-FileCopyrightText: 2026 Gianluca Boiano
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which rows of a list are selected: click, Ctrl, Shift, the arrows and Ctrl+A over rows that
//! each stand for one thing or for a folder of them.

use std::collections::HashSet;

/// A row of the list, which survives the list being laid out again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RowId {
    /// A folder (or a user) that holds items.
    Group(String),
    /// One item, by its key.
    Item(String),
}

/// A selectable row and the keys it stands for: a folder stands for all of its items, also
/// the ones the list folds away.
#[derive(Clone, Debug)]
pub struct SelRow {
    pub id: RowId,
    pub keys: Vec<String>,
}

/// How much of a row is selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    None,
    /// Some of the items of a folder.
    Partial,
    All,
}

/// The selected keys, with the row a Shift range starts from and the row the keyboard is on.
#[derive(Default)]
pub struct Selection {
    keys: HashSet<String>,
    anchor: Option<RowId>,
    cursor: Option<RowId>,
}

impl Selection {
    #[must_use]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    #[must_use]
    pub fn contains(&self, key: &str) -> bool {
        self.keys.contains(key)
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.keys.iter()
    }

    #[must_use]
    pub fn mark(&self, row: &SelRow) -> Mark {
        let selected = row
            .keys
            .iter()
            .filter(|key| self.keys.contains(*key))
            .count();
        if selected == 0 {
            Mark::None
        } else if selected == row.keys.len() {
            Mark::All
        } else {
            Mark::Partial
        }
    }

    /// Whether the keyboard is on `row`.
    #[must_use]
    pub fn is_cursor(&self, row: &RowId) -> bool {
        self.cursor.as_ref() == Some(row)
    }

    /// A plain click: only this row.
    pub fn click(&mut self, rows: &[SelRow], at: usize) {
        let Some(row) = rows.get(at) else { return };
        self.keys = row.keys.iter().cloned().collect();
        self.anchor = Some(row.id.clone());
        self.cursor = Some(row.id.clone());
    }

    /// Ctrl+click: this row in or out, the others as they are.
    pub fn toggle(&mut self, rows: &[SelRow], at: usize) {
        let Some(row) = rows.get(at) else { return };
        if self.mark(row) == Mark::All {
            for key in &row.keys {
                self.keys.remove(key);
            }
        } else {
            self.keys.extend(row.keys.iter().cloned());
        }
        self.anchor = Some(row.id.clone());
        self.cursor = Some(row.id.clone());
    }

    /// Shift+click: every row from the anchor to this one, and nothing else.
    pub fn extend(&mut self, rows: &[SelRow], at: usize) {
        let Some(row) = rows.get(at) else { return };
        let from = self
            .anchor
            .as_ref()
            .and_then(|id| rows.iter().position(|r| &r.id == id))
            .unwrap_or(at);
        let (lo, hi) = (from.min(at), from.max(at));
        self.keys = rows[lo..=hi]
            .iter()
            .flat_map(|r| r.keys.iter().cloned())
            .collect();
        self.anchor = Some(rows[from].id.clone());
        self.cursor = Some(row.id.clone());
    }

    /// Ctrl+A: everything the list shows.
    pub fn all(&mut self, rows: &[SelRow]) {
        self.keys = rows.iter().flat_map(|r| r.keys.iter().cloned()).collect();
    }

    /// Esc.
    pub fn clear(&mut self) {
        self.keys.clear();
        self.anchor = None;
    }

    /// Forgets what the list does not show any more.
    pub fn retain_in(&mut self, rows: &[SelRow]) {
        if self.keys.is_empty() {
            return;
        }
        let shown: HashSet<&String> = rows.iter().flat_map(|r| r.keys.iter()).collect();
        self.keys.retain(|key| shown.contains(key));
    }

    /// The row the keyboard is on.
    #[must_use]
    pub fn cursor_index(&self, rows: &[SelRow]) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        rows.iter().position(|r| &r.id == cursor)
    }

    /// Up and Down: the row `delta` away, selected alone, or added to the range with Shift.
    /// Returns the row the keyboard is on now.
    pub fn step(&mut self, rows: &[SelRow], delta: isize, extend: bool) -> Option<usize> {
        if rows.is_empty() {
            return None;
        }
        let last = rows.len() - 1;
        let at = match self.cursor_index(rows) {
            Some(now) => now.saturating_add_signed(delta).min(last),
            None if delta < 0 => last,
            None => 0,
        };
        if extend {
            self.extend(rows, at);
        } else {
            self.click(rows, at);
        }
        Some(at)
    }

    /// Space: the row under the keyboard in or out.
    pub fn toggle_cursor(&mut self, rows: &[SelRow]) {
        if let Some(at) = self.cursor_index(rows) {
            self.toggle(rows, at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two folders: `a` with a1 a2 a3 (a3 folded away), `b` with b1.
    fn rows() -> Vec<SelRow> {
        let item = |key: &str| SelRow {
            id: RowId::Item(key.to_owned()),
            keys: vec![key.to_owned()],
        };
        let group = |name: &str, keys: &[&str]| SelRow {
            id: RowId::Group(name.to_owned()),
            keys: keys.iter().map(|k| (*k).to_owned()).collect(),
        };
        vec![
            group("a", &["a1", "a2", "a3"]),
            item("a1"),
            item("a2"),
            group("b", &["b1"]),
            item("b1"),
        ]
    }

    fn sorted(selection: &Selection) -> Vec<&str> {
        let mut keys: Vec<&str> = selection.keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }

    #[test]
    fn a_click_selects_a_folder_with_what_it_folds_away() {
        let rows = rows();
        let mut sel = Selection::default();
        sel.click(&rows, 0);
        assert_eq!(sorted(&sel), ["a1", "a2", "a3"]);
        sel.click(&rows, 4);
        assert_eq!(sorted(&sel), ["b1"]);
    }

    #[test]
    fn ctrl_click_toggles_without_touching_the_others() {
        let rows = rows();
        let mut sel = Selection::default();
        sel.click(&rows, 1);
        sel.toggle(&rows, 4);
        assert_eq!(sorted(&sel), ["a1", "b1"]);
        sel.toggle(&rows, 1);
        assert_eq!(sorted(&sel), ["b1"]);
    }

    #[test]
    fn a_folder_is_partial_until_all_of_it_is_selected() {
        let rows = rows();
        let mut sel = Selection::default();
        assert_eq!(sel.mark(&rows[0]), Mark::None);
        sel.click(&rows, 1);
        assert_eq!(sel.mark(&rows[0]), Mark::Partial);
        assert_eq!(sel.mark(&rows[1]), Mark::All);
        sel.click(&rows, 0);
        assert_eq!(sel.mark(&rows[0]), Mark::All);
        // Ctrl+click on a partial folder completes it; on a complete one it empties it.
        sel.click(&rows, 1);
        sel.toggle(&rows, 0);
        assert_eq!(sel.mark(&rows[0]), Mark::All);
        sel.toggle(&rows, 0);
        assert_eq!(sel.mark(&rows[0]), Mark::None);
    }

    #[test]
    fn shift_selects_the_rows_between_the_anchor_and_the_click() {
        let rows = rows();
        let mut sel = Selection::default();
        sel.click(&rows, 2);
        sel.extend(&rows, 4);
        assert_eq!(sorted(&sel), ["a2", "b1"]);
        // The anchor stays: a Shift click above it turns the range around.
        sel.extend(&rows, 1);
        assert_eq!(sorted(&sel), ["a1", "a2"]);
    }

    #[test]
    fn ctrl_a_takes_every_row_and_escape_none() {
        let rows = rows();
        let mut sel = Selection::default();
        sel.all(&rows);
        assert_eq!(sorted(&sel), ["a1", "a2", "a3", "b1"]);
        assert_eq!(sel.mark(&rows[3]), Mark::All);
        sel.clear();
        assert!(sel.is_empty());
    }

    #[test]
    fn the_arrows_move_the_cursor_and_shift_grows_the_range() {
        let rows = rows();
        let mut sel = Selection::default();
        assert_eq!(sel.step(&rows, 1, false), Some(0));
        assert_eq!(sel.step(&rows, 1, false), Some(1));
        assert_eq!(sorted(&sel), ["a1"]);
        assert_eq!(sel.step(&rows, 1, true), Some(2));
        assert_eq!(sorted(&sel), ["a1", "a2"]);
        // The ends hold.
        sel.click(&rows, 4);
        assert_eq!(sel.step(&rows, 1, false), Some(4));
        sel.click(&rows, 0);
        assert_eq!(sel.step(&rows, -1, false), Some(0));
        // Up with nothing under the cursor starts from the bottom.
        let mut fresh = Selection::default();
        assert_eq!(fresh.step(&rows, -1, false), Some(4));
    }

    #[test]
    fn space_toggles_the_row_under_the_cursor() {
        let rows = rows();
        let mut sel = Selection::default();
        sel.click(&rows, 1);
        sel.toggle_cursor(&rows);
        assert!(sel.is_empty());
        sel.toggle_cursor(&rows);
        assert_eq!(sorted(&sel), ["a1"]);
    }

    #[test]
    fn rows_that_left_the_list_leave_the_selection() {
        let rows = rows();
        let mut sel = Selection::default();
        sel.all(&rows);
        sel.retain_in(&rows[3..]);
        assert_eq!(sorted(&sel), ["b1"]);
    }
}

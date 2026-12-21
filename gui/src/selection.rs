//! Multi-selection in the Side-by-Side lists and the right-click menu rules.
//!
//! The left and right lists each keep their own selection, but only one list
//! is active at a time; actions apply to the active list's selection.

use comparecaracal_core::EntryKind;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const LEFT: usize = 0;
pub const RIGHT: usize = 1;

/// What the selection logic needs to know about each visible row.
pub struct RowRef<'a> {
    pub rel: &'a Path,
    /// Whether the item exists on the left / right.
    pub exists: [bool; 2],
}

#[derive(Debug, Default)]
pub struct Selection {
    pub sets: [HashSet<PathBuf>; 2],
    /// The list that has the focus (0 = left, 1 = right).
    pub active: usize,
    /// Row where the last plain or toggle click happened, per list; the start
    /// of a Shift-click range.
    anchor: [Option<usize>; 2],
}

impl Selection {
    pub fn clear(&mut self) {
        self.sets = Default::default();
        self.anchor = [None, None];
    }

    /// A click on row `idx` of list `side`. `shift` extends a range from the
    /// last click; `toggle` (Ctrl or Cmd) adds or removes just this row.
    pub fn click(&mut self, side: usize, idx: usize, rows: &[RowRef], shift: bool, toggle: bool) {
        self.active = side;
        let Some(row) = rows.get(idx) else { return };
        if !row.exists[side] {
            // A blank cell: focus the list, and a plain click empties it.
            if !shift && !toggle {
                self.sets[side].clear();
                self.anchor[side] = None;
            }
            return;
        }
        if toggle {
            let rel = row.rel.to_path_buf();
            if !self.sets[side].remove(&rel) {
                self.sets[side].insert(rel);
            }
            self.anchor[side] = Some(idx);
        } else if let (true, Some(a)) = (shift, self.anchor[side]) {
            let (lo, hi) = (a.min(idx), a.max(idx));
            self.sets[side] = rows
                .iter()
                .enumerate()
                .filter(|(i, r)| (lo..=hi).contains(i) && r.exists[side])
                .map(|(_, r)| r.rel.to_path_buf())
                .collect();
        } else {
            self.sets[side].clear();
            self.sets[side].insert(row.rel.to_path_buf());
            self.anchor[side] = Some(idx);
        }
    }

    /// A right-click on row `idx`: selects it unless it is already part of the
    /// selection. Returns false on a blank cell, where there is no menu.
    pub fn context_click(&mut self, side: usize, idx: usize, rows: &[RowRef]) -> bool {
        let Some(row) = rows.get(idx) else {
            return false;
        };
        self.active = side;
        if !row.exists[side] {
            return false;
        }
        if !self.sets[side].contains(row.rel) {
            self.click(side, idx, rows, false, false);
        }
        true
    }

    /// Forget selected items that are no longer visible (for example inside a
    /// folder that was just collapsed), so actions never touch hidden rows.
    pub fn prune_to_visible(&mut self, rows: &[RowRef]) {
        for side in [LEFT, RIGHT] {
            let visible: HashSet<&Path> = rows
                .iter()
                .filter(|r| r.exists[side])
                .map(|r| r.rel)
                .collect();
            self.sets[side].retain(|p| visible.contains(p.as_path()));
            self.anchor[side] = None;
        }
    }

    /// The active list's selected items in display order.
    pub fn active_items(&self, rows: &[RowRef]) -> Vec<PathBuf> {
        let side = self.active;
        rows.iter()
            .filter(|r| r.exists[side] && self.sets[side].contains(r.rel))
            .map(|r| r.rel.to_path_buf())
            .collect()
    }

    /// 0 = not selected, 1 = selected in the inactive list, 2 = selected in the
    /// active list.
    pub fn state(&self, side: usize, rel: &Path) -> i32 {
        if !self.sets[side].contains(rel) {
            0
        } else if self.active == side {
            2
        } else {
            1
        }
    }
}

/// One selected item, as seen by the context menu.
#[derive(Clone, Copy, Debug)]
pub struct SelItem {
    pub here: EntryKind,
    pub other: Option<EntryKind>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuSpec {
    pub id: &'static str,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
}

fn item(id: &'static str, label: impl Into<String>, enabled: bool) -> MenuSpec {
    MenuSpec {
        id,
        label: label.into(),
        enabled,
        separator: false,
    }
}

fn sep() -> MenuSpec {
    MenuSpec {
        id: "",
        label: String::new(),
        enabled: false,
        separator: true,
    }
}

/// The right-click menu for a selection in list `side`.
pub fn context_menu(side: usize, items: &[SelItem]) -> Vec<MenuSpec> {
    if items.is_empty() {
        return Vec::new();
    }
    let to = if side == LEFT { "Right" } else { "Left" };
    let single = items.len() == 1;
    let one = items[0];
    let is_dir = |k: EntryKind| k == EntryKind::Dir;
    let mut menu = vec![item("base", "Set as Base", single && is_dir(one.here))];
    if single && is_dir(one.here) && one.other.is_some_and(is_dir) {
        menu.push(item("base-both", "Set Both as Base", true));
    }
    menu.push(sep());
    menu.push(item("copy", format!("Copy to {to}"), true));
    menu.push(item("move", format!("Move to {to}"), true));
    menu.push(sep());
    menu.push(item("delete", "Delete…", true));
    menu.push(item("rename", "Rename…", single));
    menu.push(item("show-os", "Show in OS", single));
    menu.push(sep());
    let comparable = single && one.other.is_some_and(|o| is_dir(o) == is_dir(one.here));
    menu.push(item(
        "compare-other",
        format!("Compare to {to}"),
        comparable,
    ));
    menu.push(item("compare-pick", "Compare to…", single));
    menu
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(items: &[(&'static str, bool, bool)]) -> Vec<RowRef<'static>> {
        items
            .iter()
            .map(|(p, l, r)| RowRef {
                rel: Path::new(*p),
                exists: [*l, *r],
            })
            .collect()
    }

    fn names(s: &Selection, side: usize) -> Vec<String> {
        let mut v: Vec<String> = s.sets[side]
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn plain_click_selects_one_and_activates_that_list() {
        let r = rows(&[("a", true, true), ("b", true, false), ("c", false, true)]);
        let mut s = Selection::default();
        s.click(LEFT, 0, &r, false, false);
        s.click(LEFT, 1, &r, false, false);
        assert_eq!(names(&s, LEFT), vec!["b"]);
        assert_eq!(s.active, LEFT);
    }

    #[test]
    fn toggle_adds_and_removes() {
        let r = rows(&[("a", true, true), ("b", true, true), ("c", true, true)]);
        let mut s = Selection::default();
        s.click(LEFT, 0, &r, false, false);
        s.click(LEFT, 2, &r, false, true);
        assert_eq!(names(&s, LEFT), vec!["a", "c"]);
        s.click(LEFT, 0, &r, false, true);
        assert_eq!(names(&s, LEFT), vec!["c"]);
    }

    #[test]
    fn shift_selects_a_range_and_skips_blank_cells() {
        let r = rows(&[
            ("a", true, true),
            ("b", false, true),
            ("c", true, true),
            ("d", true, true),
        ]);
        let mut s = Selection::default();
        s.click(LEFT, 0, &r, false, false);
        s.click(LEFT, 3, &r, true, false);
        assert_eq!(names(&s, LEFT), vec!["a", "c", "d"]);
        // Shift from a new anchor replaces the range.
        s.click(LEFT, 2, &r, false, false);
        s.click(LEFT, 3, &r, true, false);
        assert_eq!(names(&s, LEFT), vec!["c", "d"]);
        // Shift with no anchor behaves like a plain click.
        let mut t = Selection::default();
        t.click(LEFT, 2, &r, true, false);
        assert_eq!(names(&t, LEFT), vec!["c"]);
    }

    #[test]
    fn lists_are_independent_but_only_one_is_active() {
        let r = rows(&[("a", true, true), ("b", true, true)]);
        let mut s = Selection::default();
        s.click(LEFT, 0, &r, false, false);
        s.click(RIGHT, 1, &r, false, false);
        assert_eq!(names(&s, LEFT), vec!["a"]);
        assert_eq!(names(&s, RIGHT), vec!["b"]);
        assert_eq!(s.active, RIGHT);
        assert_eq!(s.state(RIGHT, Path::new("b")), 2);
        assert_eq!(s.state(LEFT, Path::new("a")), 1);
        assert_eq!(s.state(LEFT, Path::new("b")), 0);
        // Actions use the active list only.
        assert_eq!(s.active_items(&r), vec![PathBuf::from("b")]);
        s.click(LEFT, 0, &r, false, true);
        assert_eq!(s.active_items(&r), Vec::<PathBuf>::new());
    }

    #[test]
    fn plain_click_on_a_blank_cell_empties_that_list_only() {
        let r = rows(&[("a", true, true), ("b", false, true)]);
        let mut s = Selection::default();
        s.click(LEFT, 0, &r, false, false);
        s.click(RIGHT, 1, &r, false, false);
        s.click(LEFT, 1, &r, false, false);
        assert!(s.sets[LEFT].is_empty());
        assert_eq!(names(&s, RIGHT), vec!["b"]);
        assert_eq!(s.active, LEFT);
    }

    #[test]
    fn right_click_keeps_a_multi_selection_it_lands_in() {
        let r = rows(&[("a", true, true), ("b", true, true), ("c", true, true)]);
        let mut s = Selection::default();
        s.click(LEFT, 0, &r, false, false);
        s.click(LEFT, 1, &r, false, true);
        assert!(s.context_click(LEFT, 1, &r));
        assert_eq!(names(&s, LEFT), vec!["a", "b"]);
        // Outside the selection it becomes the selection.
        assert!(s.context_click(LEFT, 2, &r));
        assert_eq!(names(&s, LEFT), vec!["c"]);
        // Blank cells have no menu.
        let blank = rows(&[("x", false, true)]);
        assert!(!s.context_click(LEFT, 0, &blank));
    }

    #[test]
    fn prune_drops_rows_that_are_no_longer_visible() {
        let all = rows(&[("d", true, true), ("d/a", true, true), ("e", true, true)]);
        let mut s = Selection::default();
        s.click(LEFT, 1, &all, false, false);
        s.click(LEFT, 2, &all, false, true);
        let collapsed = rows(&[("d", true, true), ("e", true, true)]);
        s.prune_to_visible(&collapsed);
        assert_eq!(names(&s, LEFT), vec!["e"]);
    }

    fn si(here: EntryKind, other: Option<EntryKind>) -> SelItem {
        SelItem { here, other }
    }

    fn ids(m: &[MenuSpec]) -> Vec<&'static str> {
        m.iter().filter(|i| !i.separator).map(|i| i.id).collect()
    }

    fn enabled(m: &[MenuSpec], id: &str) -> bool {
        m.iter().find(|i| i.id == id).unwrap().enabled
    }

    #[test]
    fn menu_for_a_folder_on_both_sides() {
        let m = context_menu(LEFT, &[si(EntryKind::Dir, Some(EntryKind::Dir))]);
        assert_eq!(
            ids(&m),
            vec![
                "base",
                "base-both",
                "copy",
                "move",
                "delete",
                "rename",
                "show-os",
                "compare-other",
                "compare-pick"
            ]
        );
        assert!(m.iter().all(|i| i.separator || i.enabled));
        assert_eq!(
            m.iter().find(|i| i.id == "copy").unwrap().label,
            "Copy to Right"
        );
        let r = context_menu(RIGHT, &[si(EntryKind::Dir, Some(EntryKind::Dir))]);
        assert_eq!(
            r.iter().find(|i| i.id == "move").unwrap().label,
            "Move to Left"
        );
        assert_eq!(
            r.iter().find(|i| i.id == "compare-other").unwrap().label,
            "Compare to Left"
        );
    }

    #[test]
    fn set_both_as_base_only_when_both_sides_have_the_folder() {
        let only_here = context_menu(LEFT, &[si(EntryKind::Dir, None)]);
        assert!(!ids(&only_here).contains(&"base-both"));
        let file_both = context_menu(LEFT, &[si(EntryKind::File, Some(EntryKind::File))]);
        assert!(!ids(&file_both).contains(&"base-both"));
        let clash = context_menu(LEFT, &[si(EntryKind::Dir, Some(EntryKind::File))]);
        assert!(!ids(&clash).contains(&"base-both"));
    }

    #[test]
    fn files_cannot_be_a_base_and_need_a_counterpart_to_compare() {
        let m = context_menu(LEFT, &[si(EntryKind::File, None)]);
        assert!(!enabled(&m, "base"));
        assert!(!enabled(&m, "compare-other"));
        assert!(enabled(&m, "compare-pick") && enabled(&m, "rename") && enabled(&m, "show-os"));
        let both = context_menu(LEFT, &[si(EntryKind::File, Some(EntryKind::File))]);
        assert!(enabled(&both, "compare-other"));
        let mismatch = context_menu(LEFT, &[si(EntryKind::File, Some(EntryKind::Dir))]);
        assert!(!enabled(&mismatch, "compare-other"));
    }

    #[test]
    fn several_items_allow_only_bulk_actions() {
        let two = [
            si(EntryKind::File, Some(EntryKind::File)),
            si(EntryKind::Dir, None),
        ];
        let m = context_menu(LEFT, &two);
        assert!(enabled(&m, "copy") && enabled(&m, "move") && enabled(&m, "delete"));
        for id in ["base", "rename", "show-os", "compare-other", "compare-pick"] {
            assert!(!enabled(&m, id), "{id}");
        }
        assert!(context_menu(LEFT, &[]).is_empty());
    }
}

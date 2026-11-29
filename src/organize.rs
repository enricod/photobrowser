//! Sorting photos into dated folders: which folder each item goes to.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate};

/// The folder layout under the chosen root. One for now; meant to become a preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OrganizePattern {
    /// `2026/2026-11-14`
    #[default]
    YearThenDay,
}

impl OrganizePattern {
    /// How the layout is shown to the user.
    pub fn label(self) -> &'static str {
        match self {
            OrganizePattern::YearThenDay => "YYYY / YYYY-MM-DD",
        }
    }

    /// The folder, relative to the root, for photos shot on `date`.
    pub fn subdir(self, date: NaiveDate) -> PathBuf {
        match self {
            OrganizePattern::YearThenDay => PathBuf::from(date.format("%Y").to_string())
                .join(date.format("%Y-%m-%d").to_string()),
        }
    }
}

/// An item's shot date: the earliest capture time of its files (a RAW+JPEG pair stays
/// together). Capture times are EXIF wall-clock times stored as if UTC, so the date is read
/// back in UTC to get the camera's own calendar day. `None` if no file has one.
pub fn shot_date(capture_times: impl IntoIterator<Item = Option<i64>>) -> Option<NaiveDate> {
    let earliest = capture_times.into_iter().flatten().min()?;
    DateTime::from_timestamp(earliest, 0).map(|t| t.date_naive())
}

/// Where each item goes, in input order; `None` for items without a shot date.
#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub destinations: Vec<Option<PathBuf>>,
    /// Distinct destination folders.
    pub folders: usize,
    pub undated: usize,
}

pub fn plan(dates: &[Option<NaiveDate>], root: &Path, pattern: OrganizePattern) -> Plan {
    let destinations: Vec<Option<PathBuf>> = dates
        .iter()
        .map(|d| d.map(|d| root.join(pattern.subdir(d))))
        .collect();
    let folders = destinations.iter().flatten().collect::<HashSet<_>>().len();
    let undated = dates.iter().filter(|d| d.is_none()).count();
    Plan {
        destinations,
        folders,
        undated,
    }
}

/// One item found under a folder tree: its files (a RAW+JPEG pair stays together) and its
/// shot date, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub files: Vec<PathBuf>,
    pub date: Option<NaiveDate>,
}

/// What reorganizing a whole tree would do.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TreePlan {
    /// Each item that moves: its files and the folder they go to.
    pub moves: Vec<(Vec<PathBuf>, PathBuf)>,
    /// Distinct folders that receive items.
    pub folders: usize,
    /// Items already in the folder they would go to: left alone.
    pub in_place: usize,
    /// Items without a shot date: left alone.
    pub undated: usize,
}

/// The moves that bring every dated item under `candidates` to its folder under `root`.
/// Items already there are not moves, so a tree organized once is a no-op the second time.
pub fn plan_tree(candidates: &[Candidate], root: &Path, pattern: OrganizePattern) -> TreePlan {
    let mut plan = TreePlan::default();
    let mut folders = HashSet::new();
    for c in candidates {
        let Some(date) = c.date else {
            plan.undated += 1;
            continue;
        };
        let dest = root.join(pattern.subdir(date));
        if c.files.first().and_then(|f| f.parent()) == Some(dest.as_path()) {
            plan.in_place += 1;
            continue;
        }
        folders.insert(dest.clone());
        plan.moves.push((c.files.clone(), dest));
    }
    plan.folders = folders.len();
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn ts(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        day(y, m, d)
            .and_hms_opt(h, min, 0)
            .unwrap()
            .and_utc()
            .timestamp()
    }

    #[test]
    fn year_then_day_layout() {
        let p = OrganizePattern::YearThenDay;
        assert_eq!(
            p.subdir(day(2026, 11, 14)),
            PathBuf::from("2026/2026-11-14")
        );
        assert_eq!(p.subdir(day(2024, 2, 29)), PathBuf::from("2024/2024-02-29"));
        assert_eq!(p.subdir(day(2025, 1, 5)), PathBuf::from("2025/2025-01-05"));
    }

    #[test]
    fn shot_date_is_the_camera_day_of_the_earliest_file() {
        // Late evening and just past midnight: each stays on its own calendar day.
        assert_eq!(
            shot_date([Some(ts(2025, 12, 31, 23, 59))]),
            Some(day(2025, 12, 31))
        );
        assert_eq!(
            shot_date([Some(ts(2026, 1, 1, 0, 1))]),
            Some(day(2026, 1, 1))
        );
        // A pair uses its earlier time.
        let pair = [Some(ts(2026, 1, 1, 0, 1)), Some(ts(2025, 12, 31, 23, 59))];
        assert_eq!(shot_date(pair), Some(day(2025, 12, 31)));
        assert_eq!(
            shot_date([None, Some(ts(2026, 3, 2, 10, 0))]),
            Some(day(2026, 3, 2))
        );
        assert_eq!(shot_date([None, None]), None);
        assert_eq!(shot_date([]), None);
    }

    #[test]
    fn plan_assigns_folders_and_counts_undated() {
        let root = Path::new("/photos");
        let dates = [
            Some(day(2026, 11, 14)),
            None,
            Some(day(2026, 11, 14)),
            Some(day(2025, 6, 1)),
        ];
        let p = plan(&dates, root, OrganizePattern::YearThenDay);
        assert_eq!(
            p.destinations,
            [
                Some(PathBuf::from("/photos/2026/2026-11-14")),
                None,
                Some(PathBuf::from("/photos/2026/2026-11-14")),
                Some(PathBuf::from("/photos/2025/2025-06-01")),
            ]
        );
        assert_eq!((p.folders, p.undated), (2, 1));
    }

    fn item(dir: &str, name: &str, date: Option<NaiveDate>) -> Candidate {
        Candidate {
            files: vec![PathBuf::from(dir).join(name)],
            date,
        }
    }

    #[test]
    fn tree_plan_moves_only_what_is_not_in_place() {
        let root = Path::new("/photos");
        let items = [
            // Already in place: nothing to do.
            item("/photos/2026/2026-11-14", "a.jpg", Some(day(2026, 11, 14))),
            // Misfiled in a subfolder: moves to the dated folder.
            item("/photos/old/trip", "b.jpg", Some(day(2026, 11, 14))),
            // Two photos on the same day in different subfolders: one folder.
            item("/photos/x", "c.jpg", Some(day(2026, 11, 14))),
            // Undated: stays put.
            item("/photos/old", "d.jpg", None),
        ];
        let plan = plan_tree(&items, root, OrganizePattern::YearThenDay);
        assert_eq!(plan.in_place, 1);
        assert_eq!(plan.undated, 1);
        assert_eq!(plan.folders, 1);
        assert_eq!(
            plan.moves,
            [
                (
                    vec![PathBuf::from("/photos/old/trip/b.jpg")],
                    PathBuf::from("/photos/2026/2026-11-14"),
                ),
                (
                    vec![PathBuf::from("/photos/x/c.jpg")],
                    PathBuf::from("/photos/2026/2026-11-14"),
                ),
            ]
        );
    }

    #[test]
    fn tree_plan_keeps_a_pair_together_and_second_run_is_empty() {
        let root = Path::new("/photos");
        let pair = Candidate {
            files: vec![
                PathBuf::from("/photos/raw/IMG_1.CR3"),
                PathBuf::from("/photos/raw/IMG_1.jpg"),
            ],
            date: Some(day(2025, 6, 1)),
        };
        let plan = plan_tree(&[pair], root, OrganizePattern::YearThenDay);
        assert_eq!(plan.moves[0].0.len(), 2);
        assert_eq!(plan.moves[0].1, Path::new("/photos/2025/2025-06-01"));

        // Once organized, the same photos are all in place.
        let organized = Candidate {
            files: vec![
                PathBuf::from("/photos/2025/2025-06-01/IMG_1.CR3"),
                PathBuf::from("/photos/2025/2025-06-01/IMG_1.jpg"),
            ],
            date: Some(day(2025, 6, 1)),
        };
        let again = plan_tree(&[organized], root, OrganizePattern::YearThenDay);
        assert!(again.moves.is_empty());
        assert_eq!(again.in_place, 1);
    }
}

//! How a list of files is ordered on screen. It never decides what downloads
//! first; that's the queue's order and each file's priority.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortBy {
    /// As added, or as the link lists them.
    Added,
    Name,
    Size,
    Date,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Order {
    pub by: SortBy,
    pub desc: bool,
    /// Under a heading for each folder.
    pub group: bool,
}

/// What the list of downloads can be sorted by, which are its columns.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Column {
    Name,
    Size,
    Status,
    Speed,
    Left,
    Added,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Sort {
    pub by: Column,
    pub desc: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Sort { by: Column::Added, desc: true }
    }
}

impl Sort {
    /// Picking the current one again turns it around.
    pub fn pick(&mut self, by: Column) {
        self.desc = if self.by == by { !self.desc } else { matches!(by, Column::Size | Column::Speed | Column::Added) };
        self.by = by;
    }
}

impl Default for Order {
    fn default() -> Self {
        Order { by: SortBy::Added, desc: false, group: false }
    }
}

impl Order {
    /// Picking the current one again turns it around. Sizes and dates start
    /// with the largest and newest.
    pub fn pick(&mut self, by: SortBy) {
        self.desc = if self.by == by { !self.desc } else { matches!(by, SortBy::Size | SortBy::Date) };
        self.by = by;
    }

    /// The places of `n` files in order, given each one's name, size and date,
    /// and its folder when grouping. Folders are ordered the same way.
    pub fn arrange<'a>(&self, n: usize, about: impl Fn(usize) -> (&'a str, u64, u64), folder: impl Fn(usize) -> &'a str) -> Vec<usize> {
        let turn = |o: Ordering| if self.desc { o.reverse() } else { o };
        let cmp = |a: (&str, u64, u64), b: (&str, u64, u64)| match self.by {
            SortBy::Added => Ordering::Equal,
            SortBy::Name => turn(natural(a.0, b.0)),
            SortBy::Size => turn(a.1.cmp(&b.1)).then_with(|| natural(a.0, b.0)),
            // Those without a date come last either way.
            SortBy::Date => (a.2 == 0).cmp(&(b.2 == 0)).then(turn(a.2.cmp(&b.2))).then_with(|| natural(a.0, b.0)),
        };
        let mut v: Vec<usize> = (0..n).collect();
        if self.by == SortBy::Added && self.desc {
            v.reverse();
        }
        v.sort_by(|a, b| cmp(about(*a), about(*b)));
        if self.group {
            let mut at = std::collections::HashMap::new();
            let mut groups: Vec<(&str, u64, u64)> = vec![];
            for i in &v {
                let (_, size, date) = about(*i);
                let g = *at.entry(folder(*i)).or_insert_with(|| {
                    groups.push((folder(*i), 0, 0));
                    groups.len() - 1
                });
                groups[g].1 += size;
                groups[g].2 = groups[g].2.max(date);
            }
            let mut order: Vec<usize> = (0..groups.len()).collect();
            order.sort_by(|a, b| cmp(groups[*a], groups[*b]));
            let mut rank = vec![0; groups.len()];
            order.iter().enumerate().for_each(|(r, g)| rank[*g] = r);
            v.sort_by_key(|i| rank[at[folder(*i)]]);
        }
        v
    }
}

/// Compares names the way people number them: "Part 2" before "part 10".
pub fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a, b);
    loop {
        let (Some(c), Some(d)) = (x.chars().next(), y.chars().next()) else { break };
        if c.is_ascii_digit() && d.is_ascii_digit() {
            let cut = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let ((m, restx), (n, resty)) = (x.split_at(cut(x)), y.split_at(cut(y)));
            let (m, n) = (m.trim_start_matches('0'), n.trim_start_matches('0'));
            match m.len().cmp(&n.len()).then_with(|| m.cmp(n)) {
                Ordering::Equal => (x, y) = (restx, resty),
                o => return o,
            }
        } else {
            match c.to_lowercase().cmp(d.to_lowercase()) {
                Ordering::Equal => (x, y) = (&x[c.len_utf8()..], &y[d.len_utf8()..]),
                o => return o,
            }
        }
    }
    x.len().cmp(&y.len()).then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_with_numbers() {
        let mut v = ["part 10", "Part 2", "part 02b", "Ärzte", "a", "B", "part"];
        v.sort_by(|a, b| natural(a, b));
        assert_eq!(v, ["a", "B", "part", "Part 2", "part 02b", "part 10", "Ärzte"]);
    }

    #[test]
    fn orders_and_groups() {
        // Name, size, date, folder.
        let f = [("b", 5, 30, "y"), ("a", 9, 0, "x"), ("c", 1, 20, "y"), ("d", 2, 10, "x")];
        let go = |by, desc, group| {
            let o = Order { by, desc, group };
            o.arrange(4, |i| (f[i].0, f[i].1, f[i].2), |i| f[i].3).iter().map(|i| f[*i].0).collect::<String>()
        };
        assert_eq!(go(SortBy::Added, false, false), "bacd");
        assert_eq!(go(SortBy::Added, true, false), "dcab");
        assert_eq!(go(SortBy::Name, false, false), "abcd");
        assert_eq!(go(SortBy::Size, true, false), "abdc");
        assert_eq!(go(SortBy::Date, true, false), "bcda");
        assert_eq!(go(SortBy::Date, false, false), "dcba", "no date comes last");
        assert_eq!(go(SortBy::Added, false, true), "bcad");
        assert_eq!(go(SortBy::Size, true, true), "adbc", "the larger folder first");
        let mut o = Order::default();
        o.pick(SortBy::Size);
        assert!(o.desc);
        o.pick(SortBy::Size);
        assert!(!o.desc);
    }
}

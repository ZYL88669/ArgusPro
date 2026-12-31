//! Local, transient reports only. Recycled files still occupy space on the volume.
use super::*;
const PAGE: usize = 40;
pub(super) fn net(before: (u64, u64), after: (u64, u64)) -> String {
    if before.0 == 0 || before.0 != after.0 {
        return "—".into();
    }
    let sign = match after.1.cmp(&before.1) {
        std::cmp::Ordering::Greater => "+",
        std::cmp::Ordering::Less => "−",
        _ => "",
    };
    format!("{sign}{}", bytes(after.1.abs_diff(before.1)))
}
#[derive(Default)]
pub(super) struct Report {
    before: (u64, u64),
    after: (u64, u64),
    estimate: u64,
    deleted: u64,
    recycled: u64,
    skipped: usize,
    entries: Vec<(String, &'static str)>,
}
impl Report {
    pub fn new(
        rows: &[Entry],
        ids: &[usize],
        done: &HashSet<usize>,
        reasons: &[&'static str],
        before: (u64, u64),
        after: (u64, u64),
    ) -> Self {
        let mut r = Self {
            before,
            after,
            ..Self::default()
        };
        for (pos, &i) in ids.iter().enumerate() {
            let e = &rows[i];
            let recycle = e.kind.group() == 1 && e.kind != Kind::Bin;
            if !recycle {
                r.estimate += e.size
            }
            let status = if !done.contains(&i) {
                r.skipped += 1;
                reasons.get(pos).copied().unwrap_or("skipped")
            } else if recycle {
                r.recycled += e.size;
                "recycled"
            } else {
                r.deleted += match &e.target {
                    Target::File(_, id) => id.bytes,
                    _ => e.size,
                };
                "done"
            };
            r.entries.push((e.title.clone(), status))
        }
        r
    }
    pub fn pages(&self) -> usize {
        self.entries.len().div_ceil(PAGE)
    }
    pub fn content(&self, page: usize) -> Div {
        let mut content = div().flex().flex_col().gap_2();
        let free = |v: (u64, u64)| if v.0 == 0 { "—".into() } else { bytes(v.1) };
        for (k, v) in [
            ("net", net(self.before, self.after)),
            (
                "available",
                format!("{} → {}", free(self.before), free(self.after)),
            ),
            ("estimate", bytes(self.estimate)),
            ("deleted", bytes(self.deleted)),
            ("recycled", bytes(self.recycled)),
            ("skipped", self.skipped.to_string()),
        ] {
            content = content.child(div().flex().justify_between().child(tr(k)).child(v))
        }
        let mut list = div()
            .id("cleanup-outcome-list")
            .max_h(px(175.))
            .overflow_y_scroll();
        for (name, state) in self.entries.iter().skip(page * PAGE).take(PAGE) {
            list = list.child(div().py_1().child(format!("{}  ·  {name}", tr(state))))
        }
        content.child(tr("resultHint")).child(list)
    }
}
impl Cleanup {
    pub(super) fn separate(&self, ids: &[usize]) -> bool {
        let kind = |i: &usize| self.data.rows.get(*i).map(|e| e.kind);
        ids.len() > 1
            && (ids.iter().any(|i| kind(i) == Some(Kind::Bin))
                || ids.iter().any(|i| kind(i) == Some(Kind::Backup))
                    && ids.iter().any(|i| kind(i) != Some(Kind::Backup)))
    }
    pub(super) fn remove_completed(&mut self, removed: &HashSet<usize>) {
        let moved = removed
            .iter()
            .any(|&i| self.data.rows[i].kind.group() == 1 && self.data.rows[i].kind != Kind::Bin);
        let mut selected = HashSet::new();
        let mut excluded = HashSet::new();
        let (mut src, mut dst) = (0, 0);
        self.data.rows.retain(|e| {
            // Never keep a stale permission to empty a bin whose contents just changed.
            let keep = !removed.contains(&src) && !(moved && e.kind == Kind::Bin);
            if keep {
                if self.selected.contains(&src) {
                    selected.insert(dst);
                }
                if self.excluded.contains(&src) {
                    excluded.insert(dst);
                }
                dst += 1
            }
            src += 1;
            keep
        });
        self.selected = selected;
        self.excluded = excluded;
    }
}
#[cfg(test)]
mod tests {
    use super::{Cleanup, HashSet, Kind, Report, demo, net};
    #[test]
    fn negative_change_and_recycling_are_not_gains() {
        let mut s = Cleanup {
            data: demo(false),
            ..Default::default()
        };
        let removed = HashSet::from([2]);
        let r = Report::new(&s.data.rows, &[2, 3], &removed, &[], (500, 125), (500, 100));
        assert_eq!((r.estimate, r.deleted, r.skipped), (0, 0, 1));
        assert_eq!(r.recycled, s.data.rows[2].size);
        assert_ne!(net(r.before, r.after), net(r.after, r.before));
        assert!(s.separate(&[2, 6]));
        s.selected.extend([3, 6]);
        s.excluded.insert(0);
        s.remove_completed(&removed);
        assert_eq!(s.selected, HashSet::from([2]));
        assert_eq!(s.quick(), vec![1]);
        assert!(!s.data.rows.iter().any(|e| e.kind == Kind::Bin));
    }
}

//! Two enabled exefs patches that write the same bytes of one module with different values: the one applied last wins, silently, and the
//! other mod is broken without a word. `overlaps` finds them (in application order, the order `patch_nso` applies), so the plan can log them
//! and the mods sheet can say which mods collide (`Documents/games/<id>/mods-conflicts.tsv`, written by `chain::plan`).

use crate::patch::Patch;

/// One collision: `first` is applied before `second` (the bytes end up as `second` writes them).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub first: String,
    pub second: String,
    pub first_mod: String,
    pub second_mod: String,
    /// the lowest colliding offset (module address space, as the patch names it)
    pub at: u64,
    /// how many bytes the two write differently
    pub bytes: u64,
}

/// The pairs of patches (of different patch files) whose writes overlap with different values. Writing the same value twice is no conflict
/// (two mods shipping the same fix). Each pair is reported once, with its lowest colliding offset and the number of differing bytes.
pub fn overlaps(patches: &[&Patch]) -> Vec<Conflict> {
    // every written byte range: (start, end, patch index, write index)
    let mut spans: Vec<(u64, u64, usize, usize)> = Vec::new();
    for (pi, p) in patches.iter().enumerate() {
        for (wi, (off, data)) in p.writes.iter().enumerate() {
            if *off < 0 || data.is_empty() {
                continue;
            }
            let start = *off as u64;
            spans.push((start, start.saturating_add(data.len() as u64), pi, wi));
        }
    }
    spans.sort_unstable();
    // pair (lower patch index, higher) -> (lowest offset, differing bytes)
    let mut found: std::collections::BTreeMap<(usize, usize), (u64, u64)> =
        std::collections::BTreeMap::new();
    for i in 0..spans.len() {
        let (s1, e1, p1, w1) = spans[i];
        for &(s2, e2, p2, w2) in &spans[i + 1..] {
            if s2 >= e1 {
                break;
            }
            if p1 == p2 || same_file(patches[p1], patches[p2]) {
                continue;
            }
            let (lo, hi) = (s2.max(s1), e1.min(e2));
            let a = &patches[p1].writes[w1].1;
            let b = &patches[p2].writes[w2].1;
            let diff = (lo..hi)
                .filter(|&x| a[(x - s1) as usize] != b[(x - s2) as usize])
                .count() as u64;
            if diff == 0 {
                continue;
            }
            let first_diff = (lo..hi)
                .find(|&x| a[(x - s1) as usize] != b[(x - s2) as usize])
                .unwrap_or(lo);
            let key = (p1.min(p2), p1.max(p2));
            let e = found.entry(key).or_insert((first_diff, 0));
            e.0 = e.0.min(first_diff);
            e.1 += diff;
        }
    }
    found
        .into_iter()
        .map(|((a, b), (at, bytes))| Conflict {
            first: patches[a].label(),
            second: patches[b].label(),
            first_mod: patches[a].mod_name.clone(),
            second_mod: patches[b].mod_name.clone(),
            at,
            bytes,
        })
        .collect()
}

/// Two entries of one patch file (a pchtxt's sections) are one author's choices, not a collision between mods.
fn same_file(a: &Patch, b: &Patch) -> bool {
    a.mod_name == b.mod_name && a.source == b.source
}

/// The report's rows: `module TAB first mod TAB first patch TAB second mod TAB second patch TAB 0xoffset TAB bytes`.
pub fn report_rows(module: &str, conflicts: &[Conflict]) -> Vec<String> {
    conflicts
        .iter()
        .map(|c| {
            let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
            format!(
                "{module}\t{}\t{}\t{}\t{}\t0x{:x}\t{}",
                clean(&c.first_mod),
                clean(&c.first),
                clean(&c.second_mod),
                clean(&c.second),
                c.at,
                c.bytes
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(m: &str, src: &str, name: &str, writes: Vec<(i128, Vec<u8>)>) -> Patch {
        Patch::new(m, src, name, "ABCD", true, writes)
    }

    #[test]
    fn overlapping_writes_with_different_bytes_are_a_conflict_in_application_order() {
        let a = p(
            "60fps",
            "exefs/main.pchtxt",
            "fps",
            vec![(0x1000, vec![1, 2, 3, 4])],
        );
        let b = p(
            "hud",
            "exefs/main.ips",
            "ips",
            vec![(0x1002, vec![9, 9, 9])],
        );
        let c = overlaps(&[&a, &b]);
        assert_eq!(c.len(), 1);
        assert_eq!(
            (c[0].first_mod.as_str(), c[0].second_mod.as_str()),
            ("60fps", "hud")
        );
        assert_eq!((c[0].at, c[0].bytes), (0x1002, 2));
        // the order is the application order, whatever the addresses
        let c = overlaps(&[&b, &a]);
        assert_eq!(
            (c[0].first_mod.as_str(), c[0].second_mod.as_str()),
            ("hud", "60fps")
        );
    }

    #[test]
    fn the_same_bytes_twice_adjacent_writes_and_one_files_sections_are_not_conflicts() {
        let a = p("a", "exefs/main.ips", "ips", vec![(0x10, vec![1, 2, 3])]);
        let same = p("b", "exefs/main.ips", "ips", vec![(0x11, vec![2, 3])]);
        let next = p("c", "exefs/main.ips", "ips", vec![(0x13, vec![7])]);
        let sec1 = p("d", "exefs/x.pchtxt", "s1", vec![(0x10, vec![5])]);
        let sec2 = p("d", "exefs/x.pchtxt", "s2", vec![(0x10, vec![6])]);
        assert!(overlaps(&[&a, &same, &next]).is_empty());
        assert!(overlaps(&[&sec1, &sec2]).is_empty());
        // the same mod's two different files do collide
        let other_file = p("d", "exefs/y.ips", "ips", vec![(0x10, vec![7])]);
        assert_eq!(overlaps(&[&sec1, &other_file]).len(), 1);
    }

    #[test]
    fn a_pair_is_reported_once_with_its_lowest_offset_and_all_its_differing_bytes() {
        let a = p(
            "a",
            "f.ips",
            "ips",
            vec![(0x100, vec![1; 4]), (0x200, vec![1; 4])],
        );
        let b = p(
            "b",
            "g.ips",
            "ips",
            vec![(0x202, vec![2; 4]), (0x101, vec![2; 1])],
        );
        let c = overlaps(&[&a, &b]);
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].at, c[0].bytes), (0x101, 3));
        assert_eq!(
            report_rows("main", &c),
            vec!["main\ta\ta/f.ips [ips]\tb\tb/g.ips [ips]\t0x101\t3".to_string()]
        );
    }

    #[test]
    fn negative_offsets_and_empty_writes_are_ignored() {
        let a = p("a", "f", "n", vec![(-5, vec![1, 2]), (0x10, vec![])]);
        let b = p("b", "g", "n", vec![(0, vec![3, 4])]);
        assert!(overlaps(&[&a, &b]).is_empty());
    }
}

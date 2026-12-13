//! RAM used by a process and all its descendants
//! (a modern browser starts several sub-processes).

use std::collections::HashSet;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

pub struct MemoryProbe {
    sys: System,
}

impl MemoryProbe {
    pub fn new() -> Self {
        Self { sys: System::new() }
    }

    /// RAM (MB) of `root` and its descendants. On Linux, proportional set size
    /// (PSS): libraries shared by the WebKit processes count once, not once per
    /// process as with the resident size. Elsewhere, resident size.
    pub fn tree_mb(&mut self, root: u32) -> u64 {
        let with_rss = !cfg!(target_os = "linux");
        let kind = if with_rss { ProcessRefreshKind::nothing().with_memory() } else { ProcessRefreshKind::nothing() };
        self.sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        let links: Vec<(u32, u32)> = self
            .sys
            .processes()
            .iter()
            .filter_map(|(pid, p)| p.parent().map(|parent| (pid.as_u32(), parent.as_u32())))
            .collect();
        let bytes: u64 = descendants(root, &links)
            .into_iter()
            .map(|pid| pss_bytes(pid).unwrap_or_else(|| self.sys.process(Pid::from_u32(pid)).map_or(0, |p| p.memory())))
            .sum();
        bytes / (1024 * 1024)
    }
}

/// `root` and every process descending from it, from `(pid, parent)` pairs in any order.
fn descendants(root: u32, links: &[(u32, u32)]) -> HashSet<u32> {
    let mut tree = HashSet::from([root]);
    loop {
        let before = tree.len();
        for &(pid, parent) in links {
            if tree.contains(&parent) {
                tree.insert(pid);
            }
        }
        if tree.len() == before {
            return tree;
        }
    }
}

/// `Pss:` line of `/proc/<pid>/smaps_rollup`, in bytes.
#[cfg(target_os = "linux")]
fn pss_bytes(pid: u32) -> Option<u64> {
    let rollup = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    parse_pss_kb(&rollup).map(|kb| kb * 1024)
}

#[cfg(not(target_os = "linux"))]
fn pss_bytes(_pid: u32) -> Option<u64> {
    None
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_pss_kb(rollup: &str) -> Option<u64> {
    rollup.lines().find_map(|line| line.strip_prefix("Pss:")).and_then(|rest| rest.split_whitespace().next()?.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_follows_unordered_links() {
        // 1 → 2 → 3 → 4, listed backwards; 9 is unrelated.
        let links = [(4, 3), (3, 2), (2, 1), (9, 8)];
        assert_eq!(descendants(1, &links), HashSet::from([1, 2, 3, 4]));
        assert_eq!(descendants(3, &links), HashSet::from([3, 4]));
        assert_eq!(descendants(42, &links), HashSet::from([42]));
    }

    #[test]
    fn pss_line_is_parsed() {
        let rollup = "55d0-7ffd ---p 00000000 00:00 0 [rollup]\nRss:  123456 kB\nPss:   65432 kB\nPss_Anon: 1 kB\n";
        assert_eq!(parse_pss_kb(rollup), Some(65432));
        assert_eq!(parse_pss_kb("Rss: 1 kB"), None);
    }
}

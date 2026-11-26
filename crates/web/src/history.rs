//! The SSH field's history: every ssh command line saved in a server entry,
//! newest first, so old `-L`/`-o` lines can be found again, even after their
//! entry is gone. Kept in localStorage (store.rs).

use std::collections::HashSet;
use std::ops::Range;

/// Lines kept; the oldest go first. Even with long lines this is a megabyte or
/// two of the ~5 MB browsers give a site's localStorage.
pub const MAX_ENTRIES: usize = 10_000;
/// Longer lines are not kept: nobody types those, something was pasted by mistake.
pub const MAX_LINE: usize = 4096;

#[derive(Default, Debug, Clone)]
pub struct History {
    entries: Vec<String>,
}

impl History {
    /// From saved entries, newest first; blanks, duplicates and the excess dropped.
    pub fn new(saved: Vec<String>) -> History {
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        for line in &saved {
            let line = line.trim();
            if entries.len() == MAX_ENTRIES {
                break;
            }
            if !line.is_empty() && line.len() <= MAX_LINE && seen.insert(squash(line)) {
                entries.push(line.to_string());
            }
        }
        History { entries }
    }

    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Puts `line` first, moving it there if it was already in (spacing aside).
    /// Returns whether anything changed.
    pub fn remember(&mut self, line: &str) -> bool {
        let line = line.trim();
        if line.is_empty() || line.len() > MAX_LINE {
            return false;
        }
        if self.entries.first().is_some_and(|e| e == line) {
            return false;
        }
        self.entries.retain(|e| !e.split_whitespace().eq(line.split_whitespace()));
        self.entries.insert(0, line.to_string());
        self.entries.truncate(MAX_ENTRIES);
        true
    }

    pub fn forget(&mut self, line: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e != line);
        self.entries.len() != before
    }

    /// Keeps the newest `n` (when storage is full).
    pub fn truncate(&mut self, n: usize) {
        self.entries.truncate(n);
    }

    /// The entries that contain every word of `query` (ignoring ASCII case),
    /// newest first, at most `limit` of them, and how many matched in all.
    pub fn search(&self, query: &str, limit: usize) -> (Vec<&str>, usize) {
        let words = words(query);
        let mut total = 0;
        let mut found = Vec::new();
        for e in &self.entries {
            let lower = e.to_ascii_lowercase();
            if words.iter().all(|w| lower.contains(w.as_str())) {
                total += 1;
                if found.len() < limit {
                    found.push(e.as_str());
                }
            }
        }
        (found, total)
    }
}

/// Where the words of `query` occur in `line`, merged and in order, for
/// highlighting. Byte ranges, always on character boundaries.
pub fn highlights(line: &str, query: &str) -> Vec<Range<usize>> {
    let lower = line.to_ascii_lowercase();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for w in words(query) {
        let mut from = 0;
        while let Some(i) = lower[from..].find(w.as_str()) {
            let start = from + i;
            ranges.push(start..start + w.len());
            from = start + w.len();
        }
    }
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in ranges {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

/// Adds commands to the shell history (`list` and `new` oldest first): an
/// earlier copy of a command goes, so each is kept once, where it was last
/// run. There's no limit; store.rs drops the oldest when storage is full.
pub fn add_commands(list: &mut Vec<String>, new: &[String]) {
    let new: Vec<&String> = new.iter().filter(|l| !l.trim().is_empty() && l.len() <= MAX_LINE).collect();
    if new.is_empty() {
        return;
    }
    let incoming: std::collections::HashSet<&str> = new.iter().map(|l| l.as_str()).collect();
    list.retain(|l| !incoming.contains(l.as_str()));
    for (i, line) in new.iter().enumerate() {
        // A command repeated within `new` is kept at its last place.
        if !new[i + 1..].contains(line) {
            list.push((*line).clone());
        }
    }
}

/// Splits `lines` into pieces whose JSON stays under `max` bytes (to send to
/// a node, which takes messages of up to 1 MiB). Always at least one piece.
pub fn pieces(lines: &[String], max: usize) -> Vec<&[String]> {
    let mut out = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, line) in lines.iter().enumerate() {
        // The line as a JSON string, and a comma.
        let n = serde_json::to_string(line).map(|j| j.len()).unwrap_or(line.len() * 6) + 1;
        if size + n > max && i > start {
            out.push(&lines[start..i]);
            (start, size) = (i, 0);
        }
        size += n;
    }
    out.push(&lines[start..]);
    out
}

fn words(query: &str) -> Vec<String> {
    query.split_whitespace().map(|w| w.to_ascii_lowercase()).collect()
}

/// The line with runs of spaces made one: lines that differ only in spacing
/// are the same command.
fn squash(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_first_without_duplicates() {
        let mut h = History::default();
        assert!(h.remember("-L 8080:localhost:80 me@a"));
        assert!(h.remember("me@b"));
        assert!(!h.remember("me@b"), "already the newest");
        assert!(h.remember("  -L 8080:localhost:80   me@a "), "same line, other spacing");
        assert_eq!(h.entries(), ["-L 8080:localhost:80   me@a", "me@b"]);
        assert!(!h.remember("   "));
        assert!(!h.remember(&"x".repeat(MAX_LINE + 1)));
        assert_eq!(h.len(), 2);
    }

    #[test]
    fn keeps_the_newest() {
        let saved = (0..MAX_ENTRIES + 5).rev().map(|i| format!("me@host{i}")).collect();
        let mut h = History::new(saved);
        assert_eq!(h.len(), MAX_ENTRIES);
        assert_eq!(h.entries()[0], format!("me@host{}", MAX_ENTRIES + 4));
        assert_eq!(h.entries()[MAX_ENTRIES - 1], "me@host5");
        assert!(h.remember("me@new"));
        assert_eq!(h.len(), MAX_ENTRIES);
        assert_eq!(h.entries()[MAX_ENTRIES - 1], "me@host6");
    }

    #[test]
    fn loads_in_order() {
        let h = History::new(vec!["new  x".into(), "".into(), "old".into(), " new x".into()]);
        assert_eq!(h.entries(), ["new  x", "old"]);
    }

    #[test]
    fn forget() {
        let mut h = History::new(vec!["a".into(), "b".into()]);
        assert!(h.forget("a"));
        assert!(!h.forget("a"));
        assert_eq!(h.entries(), ["b"]);
    }

    #[test]
    fn search_needs_every_word() {
        let h = History::new(vec![
            "-o ServerAliveInterval=15 -L 8080:localhost:80 me@office".into(),
            "-J jump.lan me@office2".into(),
            "-L 5432:db:5432 me@db".into(),
        ]);
        assert_eq!(h.search("", 10).1, 3);
        assert_eq!(h.search("-L", 10), (vec![h.entries()[0].as_str(), h.entries()[2].as_str()], 2));
        assert_eq!(h.search("office -l", 10).0, ["-o ServerAliveInterval=15 -L 8080:localhost:80 me@office"]);
        assert_eq!(h.search("SERVERALIVE", 10).1, 1);
        assert_eq!(h.search("nothing", 10).1, 0);
        // The count covers what the limit leaves out.
        assert_eq!(h.search("me@", 1), (vec![h.entries()[0].as_str()], 3));
    }

    #[test]
    fn shell_commands() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut list = v(&["ls", "make", "git status"]);
        add_commands(&mut list, &v(&["vim x", "ls", "", "vim x"]));
        assert_eq!(list, v(&["make", "git status", "ls", "vim x"]));
        add_commands(&mut list, &v(&["  ", "make"]));
        assert_eq!(list, v(&["git status", "ls", "vim x", "make"]));
    }

    #[test]
    fn pieces_stay_small() {
        let lines: Vec<String> = (0..1000).map(|i| format!("echo \"{i}\"")).collect();
        let p = pieces(&lines, 1000);
        assert!(p.len() > 10);
        assert_eq!(p.concat(), lines);
        for piece in &p {
            assert!(serde_json::to_string(piece).unwrap().len() <= 1000);
        }
        assert_eq!(pieces(&[], 1000), [&[] as &[String]]);
        let one = vec!["x".repeat(50)];
        assert_eq!(pieces(&one, 10), [&one[..]], "a line bigger than a piece still goes");
    }

    #[test]
    fn highlight_ranges() {
        // "80" twice in 8080, touching: one range.
        assert_eq!(highlights("-L 8080:localhost:80 me@x", "local 80"), vec![3..7, 8..13, 18..20]);
        // Overlapping words merge.
        assert_eq!(highlights("localhost", "local cal host"), vec![0..9]);
        assert_eq!(highlights("ME@X", "me"), vec![0..2]);
        // Non-ASCII stays on character boundaries.
        let line = "-o User=jürgen me@höst";
        for r in highlights(line, "ü @h st") {
            assert!(line.is_char_boundary(r.start) && line.is_char_boundary(r.end));
        }
        assert!(highlights("abc", "").is_empty());
    }
}

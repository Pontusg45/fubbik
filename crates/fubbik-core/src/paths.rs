//! File-overlap check between task path lists, used by the claim-next guard.

/// Literal prefix of a path pattern (text before the first glob character,
/// leading `./` removed) and whether the pattern contained a glob.
fn literal_prefix(pattern: &str) -> (&str, bool) {
    let p = pattern.strip_prefix("./").unwrap_or(pattern);
    match p.find(['*', '?', '[', '{']) {
        Some(i) => (&p[..i], true),
        None => (p, false),
    }
}

/// `short` covers `long` when equal, or `short` is a prefix of `long` ending
/// at a `/` boundary. A glob prefix (`src/a*`) is not boundary-terminated, so
/// a plain string prefix counts for it.
fn covers(short: (&str, bool), long: &str) -> bool {
    let (s, is_glob) = short;
    if !long.starts_with(s) {
        return false;
    }
    is_glob || s.len() == long.len() || s.ends_with('/') || long.as_bytes()[s.len()] == b'/'
}

fn pair_overlaps(a: &str, b: &str) -> bool {
    let (pa, pb) = (literal_prefix(a), literal_prefix(b));
    covers(pa, pb.0) || covers(pb, pa.0)
}

/// Whether two path lists may touch the same files. Empty lists never overlap.
pub fn overlaps(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| b.iter().any(|y| pair_overlaps(x, y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn empty_paths_never_overlap() {
        assert!(!overlaps(&[], &v(&["src/a"])));
        assert!(!overlaps(&v(&["src/a"]), &[]));
        assert!(!overlaps(&[], &[]));
    }

    #[test]
    fn dot_slash_prefix_is_ignored() {
        assert!(overlaps(&v(&["./src/a.rs"]), &v(&["src/a.rs"])));
    }

    #[test]
    fn sibling_prefix_is_not_overlap() {
        assert!(!overlaps(&v(&["src/a"]), &v(&["src/ab"])));
        assert!(overlaps(&v(&["src/a"]), &v(&["src/a/b.rs"])));
    }

    #[test]
    fn glob_covers_file() {
        assert!(overlaps(&v(&["src/**"]), &v(&["src/x.rs"])));
        assert!(overlaps(&v(&["src/x.rs"]), &v(&["src/**"])));
        assert!(!overlaps(&v(&["src/**"]), &v(&["web/x.rs"])));
    }

    #[test]
    fn same_file_overlaps() {
        assert!(overlaps(&v(&["src/a.rs"]), &v(&["src/a.rs"])));
    }
}

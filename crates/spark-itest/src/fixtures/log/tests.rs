use super::*;

#[test]
fn recent_lines_keep_the_latest() {
    let recent = RecentLines::default();
    for n in 0..=RecentLines::LIMIT {
        recent.push(n.to_string());
    }
    let lines = recent.take();
    assert_eq!(lines.len(), RecentLines::LIMIT);
    assert_eq!(lines.first().map(String::as_str), Some("1"));
    assert!(recent.take().is_empty());
}

#[test]
fn matches_since_counts_only_later_lines() {
    let recent = RecentLines::default();
    recent.push("check".to_string());
    let start = recent.pushed();
    assert_eq!(recent.matches_since(start, "check"), 0);
    recent.push("check".to_string());
    recent.push("other".to_string());
    assert_eq!(recent.matches_since(start, "check"), 1);
}

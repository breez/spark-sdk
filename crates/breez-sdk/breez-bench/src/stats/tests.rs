use super::*;

#[test]
fn test_percentile_single() {
    let durations = vec![Duration::from_millis(100)];
    assert_eq!(percentile(&durations, 50.0), Duration::from_millis(100));
}

#[test]
fn test_percentile_multiple() {
    let durations: Vec<Duration> = (1..=100).map(Duration::from_millis).collect();
    // Percentile uses linear interpolation: p50 of 1..=100 is index 49.5 -> interpolates to 50.5
    let p50 = percentile(&durations, 50.0);
    assert!(p50.as_millis() >= 50 && p50.as_millis() <= 51);
    let p99 = percentile(&durations, 99.0);
    assert!(p99.as_millis() >= 98 && p99.as_millis() <= 100);
}

#[test]
fn test_stats_from_durations() {
    let durations: Vec<Duration> = vec![
        Duration::from_millis(100),
        Duration::from_millis(200),
        Duration::from_millis(300),
        Duration::from_millis(400),
        Duration::from_millis(500),
    ];
    let stats = DurationStats::from_durations(&durations).unwrap();
    assert_eq!(stats.count, 5);
    assert_eq!(stats.min, Duration::from_millis(100));
    assert_eq!(stats.max, Duration::from_millis(500));
    assert_eq!(stats.mean, Duration::from_millis(300));
}

#[test]
fn test_nice_bucket_width() {
    // Small values (magnitude=1)
    assert_eq!(nice_bucket_width(1), 1); // 1.0 -> nice=1 -> 1
    assert_eq!(nice_bucket_width(3), 2); // 3.0 -> nice=2 -> 2
    assert_eq!(nice_bucket_width(7), 5); // 7.0 -> nice=5 -> 5
    assert_eq!(nice_bucket_width(9), 10); // 9.0 -> nice=10 -> 10

    // Values 10-99 (magnitude=10)
    assert_eq!(nice_bucket_width(15), 10); // 1.5 -> nice=1 -> 10
    assert_eq!(nice_bucket_width(25), 20); // 2.5 -> nice=2 -> 20
    assert_eq!(nice_bucket_width(45), 50); // 4.5 -> nice=5 -> 50
    assert_eq!(nice_bucket_width(80), 100); // 8.0 -> nice=10 -> 100

    // Values 100-999 (magnitude=100)
    assert_eq!(nice_bucket_width(150), 100); // 1.5 -> nice=1 -> 100
    assert_eq!(nice_bucket_width(350), 200); // 3.5 -> nice=2 -> 200
    assert_eq!(nice_bucket_width(500), 500); // 5.0 -> nice=5 -> 500
    assert_eq!(nice_bucket_width(800), 1000); // 8.0 -> nice=10 -> 1000
}

#[test]
fn test_histogram_from_durations() {
    let durations: Vec<Duration> = vec![
        Duration::from_millis(100),
        Duration::from_millis(150),
        Duration::from_millis(200),
        Duration::from_millis(250),
        Duration::from_millis(300),
        Duration::from_millis(500),
        Duration::from_millis(800),
        Duration::from_millis(1000),
    ];

    let histogram = Histogram::from_durations(&durations).unwrap();
    assert_eq!(histogram.total_count, 8);
    assert!(!histogram.buckets.is_empty());

    // All samples should be counted
    let total_in_buckets: usize = histogram.buckets.iter().map(|b| b.count).sum();
    assert_eq!(total_in_buckets, 8);
}

#[test]
fn test_histogram_with_explicit_buckets() {
    let durations: Vec<Duration> = vec![
        Duration::from_millis(50),
        Duration::from_millis(150),
        Duration::from_millis(250),
        Duration::from_millis(350),
        Duration::from_millis(450),
    ];

    let histogram = Histogram::from_durations_with_buckets(&durations, 0, 500, 100).unwrap();

    assert_eq!(histogram.total_count, 5);
    assert_eq!(histogram.buckets.len(), 5);

    // Check bucket counts (0-100: 1, 100-200: 1, 200-300: 1, 300-400: 1, 400-500: 1)
    assert_eq!(histogram.buckets[0].count, 1); // 50
    assert_eq!(histogram.buckets[1].count, 1); // 150
    assert_eq!(histogram.buckets[2].count, 1); // 250
    assert_eq!(histogram.buckets[3].count, 1); // 350
    assert_eq!(histogram.buckets[4].count, 1); // 450
}

#[test]
fn test_histogram_render() {
    let durations: Vec<Duration> = vec![
        Duration::from_millis(100),
        Duration::from_millis(100),
        Duration::from_millis(100),
        Duration::from_millis(200),
        Duration::from_millis(300),
    ];

    let histogram = Histogram::from_durations_with_buckets(&durations, 0, 400, 100).unwrap();
    let rendered = histogram.render("Test Histogram", 20);

    // Should contain title and data
    assert!(rendered.contains("Test Histogram"));
    assert!(rendered.contains("│"));
    assert!(rendered.contains("█"));
}

#[test]
fn test_histogram_empty() {
    let durations: Vec<Duration> = vec![];
    assert!(Histogram::from_durations(&durations).is_none());
}

#[test]
fn test_histogram_single_value() {
    let durations = vec![Duration::from_millis(500)];
    let histogram = Histogram::from_durations(&durations).unwrap();

    assert_eq!(histogram.total_count, 1);
    assert!(!histogram.buckets.is_empty());
    let total_in_buckets: usize = histogram.buckets.iter().map(|b| b.count).sum();
    assert_eq!(total_in_buckets, 1);
}

#[test]
fn test_format_range() {
    assert_eq!(format_range(0, 100), "0ms-100ms");
    assert_eq!(format_range(500, 1000), "500ms-1.0s");
    assert_eq!(format_range(1000, 2000), "1.0s-2.0s");
    assert_eq!(format_range(60000, 120000), "1.0m-2.0m");
}

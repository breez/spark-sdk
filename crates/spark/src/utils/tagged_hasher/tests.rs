use super::*;

#[test]
fn test_different_tags_produce_different_hashes() {
    let hash1 = TaggedHasher::new(&["spark", "a"])
        .add_bytes(&[1, 2, 3])
        .hash();
    let hash2 = TaggedHasher::new(&["spark", "b"])
        .add_bytes(&[1, 2, 3])
        .hash();
    assert_ne!(hash1, hash2);
}

#[test]
fn test_empty_vs_nonempty_bytes() {
    let hash_none = TaggedHasher::new(&["test"]).hash();
    let hash_empty = TaggedHasher::new(&["test"]).add_bytes(&[]).hash();
    assert_ne!(hash_none, hash_empty);
}

#[test]
fn test_order_matters() {
    let hash1 = TaggedHasher::new(&["test"])
        .add_bytes(&[1])
        .add_bytes(&[2])
        .hash();
    let hash2 = TaggedHasher::new(&["test"])
        .add_bytes(&[2])
        .add_bytes(&[1])
        .hash();
    assert_ne!(hash1, hash2);
}

#[test]
fn test_map_ordering() {
    let mut map = BTreeMap::new();
    map.insert("b".to_string(), vec![2]);
    map.insert("a".to_string(), vec![1]);

    let hash1 = TaggedHasher::new(&["test"])
        .add_map_string_to_bytes(&map)
        .hash();

    // Same map, different insertion order should produce same hash
    let mut map2 = BTreeMap::new();
    map2.insert("a".to_string(), vec![1]);
    map2.insert("b".to_string(), vec![2]);

    let hash2 = TaggedHasher::new(&["test"])
        .add_map_string_to_bytes(&map2)
        .hash();

    assert_eq!(hash1, hash2);
}

#[test]
fn test_add_string() {
    let hash1 = TaggedHasher::new(&["test"]).add_string("hello").hash();
    let hash2 = TaggedHasher::new(&["test"]).add_bytes(b"hello").hash();
    // add_string and add_bytes should produce the same result for ASCII strings
    assert_eq!(hash1, hash2);
}

#[test]
fn test_add_u64() {
    let hash1 = TaggedHasher::new(&["test"]).add_u64(12345).hash();
    let hash2 = TaggedHasher::new(&["test"]).add_u64(12345).hash();
    assert_eq!(hash1, hash2);

    let hash3 = TaggedHasher::new(&["test"]).add_u64(12346).hash();
    assert_ne!(hash1, hash3);
}

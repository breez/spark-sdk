use bitcoin::hashes::{Hash, HashEngine, sha256};
use std::collections::BTreeMap;

/// A hasher that implements BIP-340 tagged hashing with length-prefixed values.
///
/// The hash is computed using the BIP-340 tagged hash pattern:
/// - tagHash = SHA256(serializeTag(tag))
/// - result = SHA256(tagHash || tagHash || serialized values)
///
/// Each value is serialized as `[8-byte BE length][value bytes]`.
///
/// # Example
///
/// ```ignore
/// use spark::utils::tagged_hasher::TaggedHasher;
///
/// let hash = TaggedHasher::new(&["spark", "deposit", "proof_of_possession"])
///     .add_bytes(&[1, 2, 3])
///     .add_bytes(b"hello")
///     .hash();
/// ```
pub(crate) struct TaggedHasher {
    tag_hash: [u8; 32],
    values: Vec<u8>,
}

impl TaggedHasher {
    /// Creates a new `TaggedHasher` with the given hierarchical domain tag.
    ///
    /// The tag is a hierarchical path, such as `["spark", "deposit", "proof_of_possession"]`.
    pub(crate) fn new(tag: &[&str]) -> Self {
        Self {
            tag_hash: Self::compute_tag_hash(tag),
            values: Vec::new(),
        }
    }

    /// Adds a byte slice to the hash computation.
    ///
    /// The bytes are serialized as `[8-byte BE length][value bytes]`.
    #[must_use]
    pub(crate) fn add_bytes(mut self, bytes: &[u8]) -> Self {
        self.write_length_prefixed(bytes);
        self
    }

    /// Adds a string to the hash computation.
    ///
    /// The string is encoded as UTF-8 bytes and serialized as `[8-byte BE length][UTF-8 bytes]`.
    #[must_use]
    pub(crate) fn add_string(mut self, s: &str) -> Self {
        self.write_length_prefixed(s.as_bytes());
        self
    }

    /// Adds a u64 value to the hash computation.
    ///
    /// The value is serialized as `[8-byte BE length (always 8)][8-byte BE value]`.
    #[must_use]
    pub(crate) fn add_u64(mut self, value: u64) -> Self {
        let value_bytes = value.to_be_bytes();
        self.write_length_prefixed(&value_bytes);
        self
    }

    /// Adds a map of string keys to byte values to the hash computation.
    ///
    /// The map is hashed in a deterministic order: first the count of entries,
    /// then each key-value pair sorted by key bytes.
    ///
    /// Format: `[count (u64)][key1 (string)][value1 (bytes)][key2 (string)][value2 (bytes)]...`
    #[must_use]
    pub(crate) fn add_map_string_to_bytes(mut self, map: &BTreeMap<String, Vec<u8>>) -> Self {
        // Add count
        self = self.add_u64(map.len() as u64);

        // BTreeMap iterates in sorted order by key, but we need to sort by key bytes
        let mut pairs: Vec<_> = map.iter().collect();
        pairs.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

        for (key, value) in pairs {
            self = self.add_string(key);
            self = self.add_bytes(value);
        }

        self
    }

    /// Returns the raw signable message: `tagHash || tagHash || values`.
    ///
    /// Use this when you need to pass the message to a signing function
    /// that will hash it before signing.
    pub(crate) fn signable_message(self) -> Vec<u8> {
        let mut msg = Vec::with_capacity(self.values.len().saturating_add(64));
        msg.extend_from_slice(&self.tag_hash);
        msg.extend_from_slice(&self.tag_hash);
        msg.extend_from_slice(&self.values);
        msg
    }

    /// Computes and returns the final SHA256 hash.
    ///
    /// This is equivalent to `SHA256(signable_message())`.
    pub(crate) fn hash(self) -> sha256::Hash {
        sha256::Hash::hash(&self.signable_message())
    }

    /// Computes the tag hash from a hierarchical tag.
    ///
    /// Format: For each component, `[8-byte BE length][UTF-8 bytes]`
    fn compute_tag_hash(tag: &[&str]) -> [u8; 32] {
        let mut engine = sha256::HashEngine::default();

        for component in tag {
            let component_bytes = component.as_bytes();
            let length_bytes = (component_bytes.len() as u64).to_be_bytes();
            engine.input(&length_bytes);
            engine.input(component_bytes);
        }

        sha256::Hash::from_engine(engine).to_byte_array()
    }

    /// Writes a value with an 8-byte big-endian length prefix.
    fn write_length_prefixed(&mut self, bytes: &[u8]) {
        let length_bytes = (bytes.len() as u64).to_be_bytes();
        self.values.extend_from_slice(&length_bytes);
        self.values.extend_from_slice(bytes);
    }
}

#[cfg(test)]
mod tests;

//! Hash algorithms and the multi-algorithm hash collection.
//!
//! V1.0 supports SHA-256/384/512, SHA3-256/384/512 and SM3. A single device
//! read stream feeds every selected hasher exactly once.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::Digest;

/// The supported hash algorithms with their canonical (user facing) names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Algorithm {
    Sha256,
    Sha384,
    Sha512,
    Sha3_256,
    Sha3_384,
    Sha3_512,
    Sm3,
}

impl Algorithm {
    /// Canonical order used across GUI, CLI and reports.
    pub const ALL: [Algorithm; 7] = [
        Algorithm::Sha256,
        Algorithm::Sha384,
        Algorithm::Sha512,
        Algorithm::Sha3_256,
        Algorithm::Sha3_384,
        Algorithm::Sha3_512,
        Algorithm::Sm3,
    ];

    /// Canonical name as shown in UI, CLI and reports.
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Algorithm::Sha256 => "SHA-256",
            Algorithm::Sha384 => "SHA-384",
            Algorithm::Sha512 => "SHA-512",
            Algorithm::Sha3_256 => "SHA3-256",
            Algorithm::Sha3_384 => "SHA3-384",
            Algorithm::Sha3_512 => "SHA3-512",
            Algorithm::Sm3 => "SM3",
        }
    }

    /// Digest size in bits.
    pub const fn digest_bits(self) -> u32 {
        match self {
            Algorithm::Sha256 => 256,
            Algorithm::Sha384 => 384,
            Algorithm::Sha512 => 512,
            Algorithm::Sha3_256 => 256,
            Algorithm::Sha3_384 => 384,
            Algorithm::Sha3_512 => 512,
            Algorithm::Sm3 => 256,
        }
    }

    /// Digest size in bytes.
    pub const fn digest_bytes(self) -> usize {
        (self.digest_bits() / 8) as usize
    }

    /// Standard reference for the algorithm (used in reports; accurate FIPS wording).
    pub const fn standard_reference(self) -> &'static str {
        match self {
            Algorithm::Sha256 | Algorithm::Sha384 | Algorithm::Sha512 => "NIST FIPS 180-4",
            Algorithm::Sha3_256 | Algorithm::Sha3_384 | Algorithm::Sha3_512 => "NIST FIPS 202",
            Algorithm::Sm3 => "GB/T 32905-2016（中国国密标准，非 NIST FIPS）",
        }
    }

    /// Parse a CLI / report name. Accepts common aliases, case-insensitive.
    pub fn parse(value: &str) -> Option<Self> {
        let normalized: String = value
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| *c != '-' && *c != '_' && *c != ' ')
            .collect();
        match normalized.as_str() {
            "sha256" => Some(Algorithm::Sha256),
            "sha384" => Some(Algorithm::Sha384),
            "sha512" => Some(Algorithm::Sha512),
            "sha3256" => Some(Algorithm::Sha3_256),
            "sha3384" => Some(Algorithm::Sha3_384),
            "sha3512" => Some(Algorithm::Sha3_512),
            "sm3" => Some(Algorithm::Sm3),
            _ => None,
        }
    }
}

impl std::fmt::Display for Algorithm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.canonical_name())
    }
}

impl Serialize for Algorithm {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.canonical_name())
    }
}

impl<'de> Deserialize<'de> for Algorithm {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Algorithm::parse(&value)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown hash algorithm: {value}")))
    }
}

/// One algorithm's final digest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HashResult {
    pub algorithm: Algorithm,
    /// Lowercase hexadecimal digest (no separators).
    pub digest_hex: String,
    pub digest_bits: u32,
    /// `true` only when the digest covers the complete target range.
    pub complete: bool,
}

impl HashResult {
    pub fn digest_bytes(&self) -> usize {
        self.digest_hex.len() / 2
    }
}

enum Hasher {
    Sha256(sha2::Sha256),
    Sha384(sha2::Sha384),
    Sha512(sha2::Sha512),
    Sha3_256(sha3::Sha3_256),
    Sha3_384(sha3::Sha3_384),
    Sha3_512(sha3::Sha3_512),
    Sm3(sm3::Sm3),
}

impl Hasher {
    fn new(algorithm: Algorithm) -> Self {
        match algorithm {
            Algorithm::Sha256 => Hasher::Sha256(sha2::Sha256::new()),
            Algorithm::Sha384 => Hasher::Sha384(sha2::Sha384::new()),
            Algorithm::Sha512 => Hasher::Sha512(sha2::Sha512::new()),
            Algorithm::Sha3_256 => Hasher::Sha3_256(sha3::Sha3_256::new()),
            Algorithm::Sha3_384 => Hasher::Sha3_384(sha3::Sha3_384::new()),
            Algorithm::Sha3_512 => Hasher::Sha3_512(sha3::Sha3_512::new()),
            Algorithm::Sm3 => Hasher::Sm3(sm3::Sm3::new()),
        }
    }

    fn algorithm(&self) -> Algorithm {
        match self {
            Hasher::Sha256(_) => Algorithm::Sha256,
            Hasher::Sha384(_) => Algorithm::Sha384,
            Hasher::Sha512(_) => Algorithm::Sha512,
            Hasher::Sha3_256(_) => Algorithm::Sha3_256,
            Hasher::Sha3_384(_) => Algorithm::Sha3_384,
            Hasher::Sha3_512(_) => Algorithm::Sha3_512,
            Hasher::Sm3(_) => Algorithm::Sm3,
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Hasher::Sha256(h) => h.update(data),
            Hasher::Sha384(h) => h.update(data),
            Hasher::Sha512(h) => h.update(data),
            Hasher::Sha3_256(h) => h.update(data),
            Hasher::Sha3_384(h) => h.update(data),
            Hasher::Sha3_512(h) => h.update(data),
            Hasher::Sm3(h) => h.update(data),
        }
    }

    fn finalize(self) -> Vec<u8> {
        match self {
            Hasher::Sha256(h) => h.finalize().to_vec(),
            Hasher::Sha384(h) => h.finalize().to_vec(),
            Hasher::Sha512(h) => h.finalize().to_vec(),
            Hasher::Sha3_256(h) => h.finalize().to_vec(),
            Hasher::Sha3_384(h) => h.finalize().to_vec(),
            Hasher::Sha3_512(h) => h.finalize().to_vec(),
            Hasher::Sm3(h) => h.finalize().to_vec(),
        }
    }
}

/// A collection of hashers sharing one input stream.
pub struct HashCollection {
    hashers: Vec<Hasher>,
}

impl HashCollection {
    /// Create a collection. Duplicate algorithms are ignored (first occurrence order kept).
    pub fn new(algorithms: impl IntoIterator<Item = Algorithm>) -> Self {
        let mut seen = Vec::new();
        let mut hashers = Vec::new();
        for algorithm in algorithms {
            if seen.contains(&algorithm) {
                continue;
            }
            seen.push(algorithm);
            hashers.push(Hasher::new(algorithm));
        }
        HashCollection { hashers }
    }

    pub fn is_empty(&self) -> bool {
        self.hashers.is_empty()
    }

    pub fn algorithms(&self) -> Vec<Algorithm> {
        self.hashers.iter().map(Hasher::algorithm).collect()
    }

    /// Feed the same bytes to every hasher (single read, multi-algorithm).
    pub fn update(&mut self, data: &[u8]) {
        for hasher in &mut self.hashers {
            hasher.update(data);
        }
    }

    /// Produce final digests. Callers must only use this after the complete
    /// target range has been read successfully.
    pub fn finalize(self) -> Vec<HashResult> {
        self.hashers
            .into_iter()
            .map(|hasher| {
                let algorithm = hasher.algorithm();
                let digest = hasher.finalize();
                HashResult {
                    algorithm,
                    digest_hex: hex::encode(digest),
                    digest_bits: algorithm.digest_bits(),
                    complete: true,
                }
            })
            .collect()
    }
}

/// Convenience helper used by tests and small callers.
pub fn hash_bytes(algorithms: &[Algorithm], data: &[u8]) -> Vec<HashResult> {
    let mut collection = HashCollection::new(algorithms.iter().copied());
    collection.update(data);
    collection.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest_hex(algorithm: Algorithm, data: &[u8]) -> String {
        hash_bytes(&[algorithm], data).pop().unwrap().digest_hex
    }

    #[test]
    fn standard_vectors_abc() {
        // NIST FIPS 180-4 / FIPS 202 test vectors and the GB/T 32905 SM3 vector.
        let cases = [
            (
                Algorithm::Sha256,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ),
            (
                Algorithm::Sha384,
                "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7",
            ),
            (
                Algorithm::Sha512,
                "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
            ),
            (
                Algorithm::Sha3_256,
                "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532",
            ),
            (
                Algorithm::Sha3_384,
                "ec01498288516fc926459f58e2c6ad8df9b473cb0fc08c2596da7cf0e49be4b298d88cea927ac7f539f1edf228376d25",
            ),
            (
                Algorithm::Sha3_512,
                "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0",
            ),
            (
                Algorithm::Sm3,
                "66c7f0f462eeedd9d1f2d46bdc10e4e24167c4875cf2f7a2297da02b8f4ba8e0",
            ),
        ];
        for (algorithm, expected) in cases {
            assert_eq!(
                digest_hex(algorithm, b"abc"),
                expected,
                "{algorithm} test vector"
            );
        }
    }

    #[test]
    fn standard_vectors_empty() {
        let cases = [
            (Algorithm::Sha256, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
            (
                Algorithm::Sha384,
                "38b060a751ac96384cd9327eb1b1e36a21fdb71114be07434c0cc7bf63f6e1da274edebfe76f65fbd51ad2f14898b95b",
            ),
            (
                Algorithm::Sha512,
                "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e",
            ),
            (Algorithm::Sha3_256, "a7ffc6f8bf1ed76651c14756a061d662f580ff4de43b49fa82d80a4b80f8434a"),
            (
                Algorithm::Sha3_384,
                "0c63a75b845e4f7d01107d852e4c2485c51a50aaaa94fc61995e71bbee983a2ac3713831264adb47fb6bd1e058d5f004",
            ),
            (
                Algorithm::Sha3_512,
                "a69f73cca23a9ac5c8b567dc185a756e97c982164fe25859e0d1dcc1475c80a615b2123af1f5f94c11e3e9402c3ac558f500199d95b6d3e301758586281dcd26",
            ),
            (Algorithm::Sm3, "1ab21d8355cfa17f8e61194831e81a8f22bec8c728fefb747ed035eb5082aa2b"),
        ];
        for (algorithm, expected) in cases {
            assert_eq!(
                digest_hex(algorithm, b""),
                expected,
                "{algorithm} empty vector"
            );
        }
    }

    #[test]
    fn standard_vectors_multiblock() {
        // SHA-256 of one million 'a' (FIPS 180-4 example).
        let million_a = vec![b'a'; 1_000_000];
        assert_eq!(
            digest_hex(Algorithm::Sha256, &million_a),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );

        // SM3 GB/T 32905 vector: "abcd" repeated 16 times (64 bytes).
        let abcd = b"abcd".repeat(16);
        assert_eq!(
            digest_hex(Algorithm::Sm3, &abcd),
            "debe9ff92275b8a138604889c18e5a4d6fdb70e5387e5765293dcba39c0c5732"
        );
    }

    fn pseudo_random(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| ((i.wrapping_mul(31).wrapping_add(7)) % 251) as u8)
            .collect()
    }

    #[test]
    fn chunked_updates_match_single_shot() {
        let data = pseudo_random(300_017);
        let chunk_sizes = [1usize, 3, 511, 512, 4096, 65537];
        for algorithm in Algorithm::ALL {
            let single = digest_hex(algorithm, &data);
            for chunk in chunk_sizes {
                let mut collection = HashCollection::new([algorithm]);
                for part in data.chunks(chunk) {
                    collection.update(part);
                }
                let result = collection.finalize().pop().unwrap();
                assert_eq!(result.digest_hex, single, "{algorithm} chunk size {chunk}");
                assert_eq!(result.digest_hex.len(), algorithm.digest_bytes() * 2);
            }
        }
    }

    #[test]
    fn multi_algorithm_matches_individual() {
        let data = pseudo_random(200_003);
        let multi = hash_bytes(&Algorithm::ALL, &data);
        assert_eq!(multi.len(), Algorithm::ALL.len());
        for (result, algorithm) in multi.iter().zip(Algorithm::ALL) {
            assert_eq!(result.algorithm, algorithm);
            let single = hash_bytes(&[algorithm], &data).pop().unwrap();
            assert_eq!(result.digest_hex, single.digest_hex);
        }
    }

    #[test]
    fn duplicate_algorithms_are_deduplicated() {
        let collection = HashCollection::new([Algorithm::Sha256, Algorithm::Sha256]);
        assert_eq!(collection.algorithms(), vec![Algorithm::Sha256]);
        let empty = HashCollection::new([]);
        assert!(empty.is_empty());
    }

    #[test]
    fn algorithm_names_and_parsing() {
        for algorithm in Algorithm::ALL {
            assert_eq!(
                Algorithm::parse(algorithm.canonical_name()),
                Some(algorithm)
            );
            assert_eq!(algorithm.to_string(), algorithm.canonical_name());
        }
        assert_eq!(Algorithm::parse("sha256"), Some(Algorithm::Sha256));
        assert_eq!(Algorithm::parse("SHA3_512"), Some(Algorithm::Sha3_512));
        assert_eq!(Algorithm::parse("sha3-256"), Some(Algorithm::Sha3_256));
        assert_eq!(Algorithm::parse("blake3"), None);
        assert_eq!(Algorithm::parse(""), None);
        // Serialization uses canonical names.
        assert_eq!(
            serde_json::to_string(&Algorithm::Sha3_384).unwrap(),
            "\"SHA3-384\""
        );
        let parsed: Algorithm = serde_json::from_str("\"SM3\"").unwrap();
        assert_eq!(parsed, Algorithm::Sm3);
    }

    #[test]
    fn digest_bit_lengths() {
        for algorithm in Algorithm::ALL {
            let result = hash_bytes(&[algorithm], b"x").pop().unwrap();
            assert_eq!(result.digest_hex.len(), algorithm.digest_bytes() * 2);
            assert_eq!(result.digest_bits, algorithm.digest_bits());
        }
    }
}

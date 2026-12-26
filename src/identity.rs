use anyhow::{bail, Result};
use data_encoding::BASE32_NOPAD;
use uuid::Uuid;

/// Fixed hardcoded UUIDv5 namespace for all deterministic AKS entity IDs.
/// Changing this namespace would invalidate every issued AKS ID.
pub const AKS_NAMESPACE: Uuid = Uuid::from_bytes([
    0x7a, 0x3b, 0x91, 0x4e, 0x5c, 0x2d, 0x4f, 0x8a, 0x9b, 0x16, 0x6e, 0x0f, 0x3c, 0x82, 0xd4, 0x51,
]);

/// Exact constants from AnimeHostService/lib/helpers/uniqueIdHelper.js.
const LEGACY_P: u128 = 1_000_000_007;
const LEGACY_A: u128 = 1_580_030_173;
const LEGACY_B: u128 = 59_260_789;
const LEGACY_MAX: u64 = 999_999_999;

fn deterministic_id(prefix: &str, key: &str) -> String {
    let uuid = Uuid::new_v5(&AKS_NAMESPACE, key.as_bytes());
    let encoded = BASE32_NOPAD.encode(uuid.as_bytes()).to_ascii_lowercase();
    format!("{prefix}_{encoded}")
}

pub fn aks_subject_id_from_bgm(bgm_id: i64) -> String {
    deterministic_id("aks_subj", &format!("bangumi:subject:{bgm_id}"))
}

pub fn aks_episode_id_from_bgm(bgm_id: i64) -> String {
    deterministic_id("aks_ep", &format!("bangumi:episode:{bgm_id}"))
}

pub fn aks_person_id_from_bgm(bgm_id: i64) -> String {
    deterministic_id("aks_person", &format!("bangumi:person:{bgm_id}"))
}

pub fn aks_character_id_from_bgm(bgm_id: i64) -> String {
    deterministic_id("aks_char", &format!("bangumi:character:{bgm_id}"))
}

pub fn aks_id_from_external(
    prefix: &str,
    provider: &str,
    entity_type: &str,
    ext_id: &str,
) -> String {
    deterministic_id(prefix, &format!("{provider}:{entity_type}:{ext_id}"))
}

pub fn aks_work_id(seed: &str) -> String {
    deterministic_id("aks_work", &format!("work:{seed}"))
}

pub fn is_valid_aks_id(id: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "aks_work_",
        "aks_subj_",
        "aks_ep_",
        "aks_person_",
        "aks_char_",
    ];
    PREFIXES.iter().any(|prefix| {
        id.strip_prefix(prefix)
            .map(|rest| {
                rest.len() == 26
                    && rest
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
            })
            .unwrap_or(false)
    })
}

fn mod_pow(mut base: u128, mut exp: u128, modulus: u128) -> u128 {
    let mut result = 1u128;
    base %= modulus;
    while exp > 0 {
        if exp & 1 == 1 {
            result = (result * base) % modulus;
        }
        base = (base * base) % modulus;
        exp >>= 1;
    }
    result
}

/// Exact port of `UniqueIdHelper.generateNumericIdBaseOnId` in AnimeHostService.
pub fn encode_legacy_bgm_id(n: u64) -> Result<u64> {
    if !(1..=LEGACY_MAX).contains(&n) {
        bail!("Legacy Bangumi ID input must be between 1 and {LEGACY_MAX}, got {n}");
    }
    let mut obfuscated = ((n as u128) * LEGACY_A + LEGACY_B) % LEGACY_P;
    if obfuscated == 0 {
        obfuscated = 1;
    }
    Ok(obfuscated as u64)
}

/// Exact port of `UniqueIdHelper.reverseNumericId` in AnimeHostService.
pub fn decode_legacy_bgm_id(obfuscated: u64) -> Result<u64> {
    if obfuscated == 0 || (obfuscated as u128) >= LEGACY_P {
        bail!(
            "Legacy obfuscated ID must be between 1 and {}, got {obfuscated}",
            LEGACY_P - 1
        );
    }
    let a_inv = mod_pow(LEGACY_A, LEGACY_P - 2, LEGACY_P);
    let shifted = ((obfuscated as u128) + LEGACY_P - LEGACY_B) % LEGACY_P;
    let original = (shifted * a_inv) % LEGACY_P;
    Ok(original as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_aks_ids_are_opaque_and_valid() {
        let s1 = aks_subject_id_from_bgm(369304);
        let s2 = aks_subject_id_from_bgm(369304);
        let e1 = aks_episode_id_from_bgm(369304);
        assert_eq!(s1, s2);
        assert_ne!(s1, e1);
        assert!(s1.starts_with("aks_subj_"));
        assert!(e1.starts_with("aks_ep_"));
        assert!(is_valid_aks_id(&s1));
        assert!(is_valid_aks_id(&e1));
        assert!(!is_valid_aks_id("369304"));
        assert!(!is_valid_aks_id("aks_subj_invalid"));
    }

    #[test]
    fn legacy_host_subject_and_episode_roundtrip() {
        // Host Anime.id used generateNumericIdBaseOnId(bgmSubjectId) -> decode recovers raw BGM ID.
        for raw_bgm_id in [1u64, 42, 294993, 369304, 400602, 999_999_999] {
            let encoded = encode_legacy_bgm_id(raw_bgm_id).unwrap();
            let decoded = decode_legacy_bgm_id(encoded).unwrap();
            assert_eq!(decoded, raw_bgm_id);
        }

        // Host AnimeEpisode.js mistakenly called reverseNumericId(rawEpisodeId).
        // Therefore, inverting a stored Host episode ID requires encode_legacy_bgm_id.
        let raw_ep_id = 1_123_456u64;
        let stored_host_ep_id = decode_legacy_bgm_id(raw_ep_id).unwrap();
        let recovered_raw_ep_id = encode_legacy_bgm_id(stored_host_ep_id).unwrap();
        assert_eq!(recovered_raw_ep_id, raw_ep_id);
    }

    #[test]
    fn legacy_known_vectors() {
        let enc_1 = encode_legacy_bgm_id(1).unwrap();
        // (1 * 1580030173 + 59260789) % 1000000007 = 1639290962 % 1000000007 = 639290955
        assert_eq!(enc_1, 639_290_955);
        assert_eq!(decode_legacy_bgm_id(639_290_955).unwrap(), 1);
    }
}

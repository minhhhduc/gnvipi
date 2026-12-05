//! Port of `internal/providerstore` secret crypto: AES-256-GCM sealed under
//! the master key, bound to the provider key identity with additional
//! authenticated data, with key versions for rotation.

use std::collections::BTreeMap;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;

/// Fixed AES-GCM nonce length in bytes.
pub const SECRET_NONCE_SIZE: usize = 12;
/// Required raw master key length in bytes.
pub const MASTER_KEY_SIZE: usize = 32;
/// Scope sentinel for shared keys.
pub const ZERO_SCOPE_OWNER: &str = "00000000-0000-0000-0000-000000000000";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyringError {
    MissingMasterKey,
    InvalidMasterKey,
    UnknownKeyVersion(i32),
    InvalidNonce,
    InvalidCiphertext,
    Decrypt,
}

impl std::fmt::Display for KeyringError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingMasterKey => write!(f, "providerstore: master key is not configured"),
            Self::InvalidMasterKey => write!(f, "providerstore: invalid master key"),
            Self::UnknownKeyVersion(version) => {
                write!(f, "providerstore: unknown master key version: {version}")
            }
            Self::InvalidNonce => write!(f, "providerstore: invalid secret nonce"),
            Self::InvalidCiphertext => write!(f, "providerstore: invalid secret ciphertext"),
            Self::Decrypt => write!(f, "providerstore: secret decryption failed"),
        }
    }
}

impl std::error::Error for KeyringError {}

#[derive(Debug, Clone)]
struct MasterKey {
    version: i32,
    key: [u8; MASTER_KEY_SIZE],
}

/// Current encryption key plus rotation history.
#[derive(Debug, Clone)]
pub struct Keyring {
    current: MasterKey,
    previous: BTreeMap<i32, [u8; MASTER_KEY_SIZE]>,
}

fn copy_master_key(raw: &[u8]) -> Result<[u8; MASTER_KEY_SIZE], KeyringError> {
    if raw.len() != MASTER_KEY_SIZE {
        return Err(KeyringError::InvalidMasterKey);
    }
    let mut key = [0u8; MASTER_KEY_SIZE];
    key.copy_from_slice(raw);
    Ok(key)
}

impl Keyring {
    /// Builds a keyring; `previous` entries are decryption-only.
    pub fn new(
        current_version: i32,
        current: &[u8],
        previous: &[(i32, Vec<u8>)],
    ) -> Result<Self, KeyringError> {
        if current_version <= 0 {
            return Err(KeyringError::InvalidMasterKey);
        }
        let mut previous_keys = BTreeMap::new();
        for (version, raw) in previous {
            if *version <= 0 || *version == current_version {
                return Err(KeyringError::InvalidMasterKey);
            }
            previous_keys.insert(*version, copy_master_key(raw)?);
        }
        Ok(Self {
            current: MasterKey {
                version: current_version,
                key: copy_master_key(current)?,
            },
            previous: previous_keys,
        })
    }

    pub fn current_version(&self) -> i32 {
        self.current.version
    }

    /// Additional authenticated data binding ciphertext to the key identity.
    pub fn secret_aad(key_id: &str, scope_owner: &str, scheme: &str, version: i32) -> Vec<u8> {
        let scope_owner = if scope_owner.is_empty() {
            ZERO_SCOPE_OWNER
        } else {
            scope_owner
        };
        format!("gnvipi:provider-key:v1:{key_id}:{scope_owner}:{scheme}:{version}").into_bytes()
    }

    /// Seals `plaintext` for one provider key, returning ciphertext, nonce and
    /// the master-key version used.
    pub fn encrypt(
        &self,
        plaintext: &[u8],
        key_id: &str,
        scope_owner: &str,
        scheme: &str,
    ) -> Result<(Vec<u8>, [u8; SECRET_NONCE_SIZE], i32), KeyringError> {
        let mut nonce = [0u8; SECRET_NONCE_SIZE];
        getrandom::getrandom(&mut nonce).map_err(|_| KeyringError::InvalidNonce)?;
        let aad = Self::secret_aad(key_id, scope_owner, scheme, self.current.version);
        let cipher = Aes256Gcm::new_from_slice(&self.current.key)
            .map_err(|_| KeyringError::InvalidMasterKey)?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| KeyringError::Decrypt)?;
        Ok((ciphertext, nonce, self.current.version))
    }

    /// Opens ciphertext for one provider key. Unknown versions, malformed
    /// nonces and authentication failures are hard errors; callers must not
    /// fall back to another credential.
    pub fn decrypt(
        &self,
        ciphertext: &[u8],
        nonce: &[u8],
        key_id: &str,
        scope_owner: &str,
        scheme: &str,
        key_version: i32,
    ) -> Result<Vec<u8>, KeyringError> {
        if key_version <= 0 {
            return Err(KeyringError::UnknownKeyVersion(key_version));
        }
        if nonce.len() != SECRET_NONCE_SIZE {
            return Err(KeyringError::InvalidNonce);
        }
        if ciphertext.is_empty() {
            return Err(KeyringError::InvalidCiphertext);
        }
        let key = if key_version == self.current.version {
            &self.current.key
        } else {
            self.previous
                .get(&key_version)
                .ok_or(KeyringError::UnknownKeyVersion(key_version))?
        };
        let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| KeyringError::InvalidMasterKey)?;
        let aad = Self::secret_aad(key_id, scope_owner, scheme, key_version);
        cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| KeyringError::Decrypt)
    }
}

/// Decodes a base64 32-byte master key, accepting padded/unpadded standard
/// and URL alphabets for operator convenience.
pub fn decode_master_key(raw: &str) -> Result<Vec<u8>, KeyringError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(KeyringError::MissingMasterKey);
    }
    for engine in [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD] {
        if let Ok(decoded) = engine.decode(raw) {
            if decoded.len() != MASTER_KEY_SIZE {
                return Err(KeyringError::InvalidMasterKey);
            }
            return Ok(decoded);
        }
    }
    Err(KeyringError::InvalidMasterKey)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyring() -> Keyring {
        Keyring::new(1, &[7u8; 32], &[]).expect("keyring")
    }

    #[test]
    fn round_trips_secret_bound_to_its_identity() {
        let keyring = keyring();
        let (ciphertext, nonce, version) = keyring
            .encrypt(b"sk-live", "key-1", "owner-1", "bearer")
            .expect("encrypt");
        assert_eq!(version, 1);
        let plaintext = keyring
            .decrypt(&ciphertext, &nonce, "key-1", "owner-1", "bearer", version)
            .expect("decrypt");
        assert_eq!(plaintext, b"sk-live");
    }

    #[test]
    fn aad_prevents_cross_key_or_scheme_decryption() {
        let keyring = keyring();
        let (ciphertext, nonce, version) = keyring
            .encrypt(b"secret", "key-1", "owner-1", "bearer")
            .expect("encrypt");
        assert_eq!(
            keyring.decrypt(&ciphertext, &nonce, "key-2", "owner-1", "bearer", version),
            Err(KeyringError::Decrypt)
        );
        assert_eq!(
            keyring.decrypt(&ciphertext, &nonce, "key-1", "owner-1", "basic", version),
            Err(KeyringError::Decrypt)
        );
    }

    #[test]
    fn empty_scope_owner_uses_the_zero_sentinel() {
        assert_eq!(
            Keyring::secret_aad("key-1", "", "bearer", 1),
            format!("gnvipi:provider-key:v1:key-1:{ZERO_SCOPE_OWNER}:bearer:1").into_bytes()
        );
    }

    #[test]
    fn rejects_unknown_versions_and_malformed_input() {
        let keyring = keyring();
        let (ciphertext, nonce, _) = keyring
            .encrypt(b"secret", "key-1", "owner-1", "bearer")
            .expect("encrypt");
        assert_eq!(
            keyring.decrypt(&ciphertext, &nonce, "key-1", "owner-1", "bearer", 9),
            Err(KeyringError::UnknownKeyVersion(9))
        );
        assert_eq!(
            keyring.decrypt(&ciphertext, &nonce[..6], "key-1", "owner-1", "bearer", 1),
            Err(KeyringError::InvalidNonce)
        );
        assert_eq!(
            keyring.decrypt(&[], &nonce, "key-1", "owner-1", "bearer", 1),
            Err(KeyringError::InvalidCiphertext)
        );
    }

    #[test]
    fn previous_versions_still_decrypt_after_rotation() {
        let old = Keyring::new(1, &[1u8; 32], &[]).expect("old");
        let (ciphertext, nonce, version) = old
            .encrypt(b"secret", "key-1", "owner-1", "bearer")
            .expect("encrypt");
        let rotated = Keyring::new(2, &[2u8; 32], &[(1, vec![1u8; 32])]).expect("rotated");
        assert_eq!(
            rotated
                .decrypt(&ciphertext, &nonce, "key-1", "owner-1", "bearer", version)
                .expect("decrypt"),
            b"secret"
        );
        let (_, _, new_version) = rotated
            .encrypt(b"next", "key-1", "owner-1", "bearer")
            .expect("encrypt");
        assert_eq!(new_version, 2);
    }

    #[test]
    fn decodes_every_accepted_base64_form() {
        let raw = [9u8; 32];
        for encoded in [
            STANDARD.encode(raw),
            STANDARD_NO_PAD.encode(raw),
            URL_SAFE.encode(raw),
            URL_SAFE_NO_PAD.encode(raw),
        ] {
            assert_eq!(decode_master_key(&encoded).expect("decode"), raw.to_vec());
        }
        assert_eq!(decode_master_key("  "), Err(KeyringError::MissingMasterKey));
        assert_eq!(
            decode_master_key("zzzz"),
            Err(KeyringError::InvalidMasterKey)
        );
        assert_eq!(
            decode_master_key(&STANDARD.encode([1u8; 16])),
            Err(KeyringError::InvalidMasterKey)
        );
    }
}

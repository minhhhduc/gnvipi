//! Port of `internal/auth` password and token primitives: Argon2id PHC
//! hashing with an optional HMAC-SHA256 pepper, the password policy checks,
//! API-token generation/format, and scope semantics.
//!
//! Not ported here: the common-password denylist (embedded 10k list), DB
//! queries and the login lockout/session tables; those follow with the auth
//! store milestone.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::fmt;

// --- password hashing -------------------------------------------------------

pub const ARGON2_VERSION: u32 = 19;
const MAX_ARGON2_MEMORY: u32 = 256 * 1024;
const MAX_ARGON2_ITERATIONS: u32 = 10;
const MAX_ARGON2_PARALLELISM: u8 = 16;
const MAX_ARGON2_SALT_LENGTH: u32 = 64;
const MAX_ARGON2_KEY_LENGTH: u32 = 64;
pub const MIN_PASSWORD: usize = 12;
pub const MAX_PASSWORD: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    PasswordTooShort,
    PasswordTooLong,
    PasswordContainsIdentity,
    InvalidPhc,
    HashFailed,
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PasswordTooShort => write!(
                f,
                "auth: password must be at least {MIN_PASSWORD} characters"
            ),
            Self::PasswordTooLong => write!(
                f,
                "auth: password must be at most {MAX_PASSWORD} characters"
            ),
            Self::PasswordContainsIdentity => write!(
                f,
                "auth: password must not contain the username or email local part"
            ),
            Self::InvalidPhc => write!(f, "auth: invalid password hash"),
            Self::HashFailed => write!(f, "auth: password hashing failed"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Argon2id parameters stored in the PHC string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Params {
    pub memory: u32,
    pub iterations: u32,
    pub parallelism: u8,
    pub salt_length: u32,
    pub key_length: u32,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            memory: 65_536,
            iterations: 3,
            parallelism: 2,
            salt_length: 16,
            key_length: 32,
        }
    }
}

impl Params {
    pub fn validate(&self) -> Result<(), AuthError> {
        if !(8_192..=MAX_ARGON2_MEMORY).contains(&self.memory)
            || self.iterations == 0
            || self.iterations > MAX_ARGON2_ITERATIONS
            || self.parallelism == 0
            || self.parallelism > MAX_ARGON2_PARALLELISM
            || !(8..=MAX_ARGON2_SALT_LENGTH).contains(&self.salt_length)
            || !(16..=MAX_ARGON2_KEY_LENGTH).contains(&self.key_length)
        {
            return Err(AuthError::InvalidPhc);
        }
        Ok(())
    }
}

/// Applies the optional HMAC-SHA256 pepper before Argon2id, so the pepper is
/// not subject to Argon2's input length limits.
pub fn preprocess_password(password: &str, pepper: &[u8]) -> Vec<u8> {
    if pepper.is_empty() {
        return password.as_bytes().to_vec();
    }
    let mut mac = Hmac::<Sha256>::new_from_slice(pepper).expect("hmac accepts any key length");
    mac.update(password.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn argon2(params: Params) -> Result<argon2::Argon2<'static>, AuthError> {
    let params = argon2::Params::new(
        params.memory,
        params.iterations,
        u32::from(params.parallelism),
        Some(params.key_length as usize),
    )
    .map_err(|_| AuthError::InvalidPhc)?;
    Ok(argon2::Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        params,
    ))
}

fn decode_phc_segment(segment: &str) -> Option<Vec<u8>> {
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    use base64::Engine;
    STANDARD_NO_PAD.decode(segment).ok()
}

/// Returns a PHC Argon2id string:
/// `$argon2id$v=19$m=...,t=...,p=...$<salt>$<hash>`.
pub fn hash_password(password: &str, params: Params, pepper: &[u8]) -> Result<String, AuthError> {
    params.validate()?;
    let mut salt = vec![0u8; params.salt_length as usize];
    getrandom::getrandom(&mut salt).map_err(|_| AuthError::HashFailed)?;
    let mut key = vec![0u8; params.key_length as usize];
    argon2(params)?
        .hash_password_into(&preprocess_password(password, pepper), &salt, &mut key)
        .map_err(|_| AuthError::HashFailed)?;
    use base64::engine::general_purpose::STANDARD_NO_PAD;
    use base64::Engine;
    Ok(format!(
        "$argon2id$v={ARGON2_VERSION}$m={},t={},p={}${}${}",
        params.memory,
        params.iterations,
        params.parallelism,
        STANDARD_NO_PAD.encode(salt),
        STANDARD_NO_PAD.encode(key)
    ))
}

/// Checks `password` against the encoded PHC string. Also reports whether the
/// stored hash used a different parameter set (a rehash is due).
pub fn verify_password(
    password: &str,
    encoded: &str,
    params: Params,
    pepper: &[u8],
) -> Result<(bool, bool), AuthError> {
    let parsed = parse_phc(encoded)?;
    let mut derived = vec![0u8; parsed.key.len()];
    argon2(parsed.params)?
        .hash_password_into(
            &preprocess_password(password, pepper),
            &parsed.salt,
            &mut derived,
        )
        .map_err(|_| AuthError::HashFailed)?;
    use subtle::ConstantTimeEq;
    let ok: bool = derived.ct_eq(&parsed.key).into();
    Ok((ok, needs_rehash(encoded, params)))
}

/// True when the encoded hash was produced with different parameters.
pub fn needs_rehash(encoded: &str, params: Params) -> bool {
    match parse_phc(encoded) {
        Ok(parsed) => {
            parsed.params.memory != params.memory
                || parsed.params.iterations != params.iterations
                || parsed.params.parallelism != params.parallelism
                || parsed.params.salt_length != params.salt_length
                || parsed.params.key_length != params.key_length
        }
        Err(_) => true,
    }
}

struct ParsedPhc {
    params: Params,
    salt: Vec<u8>,
    key: Vec<u8>,
}

fn parse_phc(encoded: &str) -> Result<ParsedPhc, AuthError> {
    let parts: Vec<&str> = encoded.split('$').collect();
    if parts.len() != 6 || !parts[0].is_empty() || parts[1] != "argon2id" {
        return Err(AuthError::InvalidPhc);
    }
    if parts[2] != format!("v={ARGON2_VERSION}") {
        return Err(AuthError::InvalidPhc);
    }
    let mut params = Params {
        memory: 0,
        iterations: 0,
        parallelism: 0,
        salt_length: 0,
        key_length: 0,
    };
    for field in parts[3].split(',') {
        let (key, value) = field.split_once('=').ok_or(AuthError::InvalidPhc)?;
        let number: u32 = value.parse().map_err(|_| AuthError::InvalidPhc)?;
        match key {
            "m" => params.memory = number,
            "t" => params.iterations = number,
            "p" => {
                if number > 255 {
                    return Err(AuthError::InvalidPhc);
                }
                params.parallelism = number as u8;
            }
            _ => return Err(AuthError::InvalidPhc),
        }
    }
    let salt = decode_phc_segment(parts[4]).ok_or(AuthError::InvalidPhc)?;
    let key = decode_phc_segment(parts[5]).ok_or(AuthError::InvalidPhc)?;
    params.salt_length = salt.len() as u32;
    params.key_length = key.len() as u32;
    params.validate()?;
    Ok(ParsedPhc { params, salt, key })
}

/// Validates a password against the policy (the common-password denylist is
/// part of the auth-store milestone).
pub fn validate_password(
    password: &str,
    username: &str,
    email_local_part: &str,
) -> Result<(), AuthError> {
    let length = password.chars().count();
    if length < MIN_PASSWORD {
        return Err(AuthError::PasswordTooShort);
    }
    if length > MAX_PASSWORD {
        return Err(AuthError::PasswordTooLong);
    }
    let lower = password.to_lowercase();
    for identity in [username, email_local_part] {
        let identity = identity.trim().to_lowercase();
        if identity.len() >= 3 && lower.contains(&identity) {
            return Err(AuthError::PasswordContainsIdentity);
        }
    }
    Ok(())
}

// --- API tokens -------------------------------------------------------------

pub const TOKEN_KIND_GATEWAY: &str = "gateway";
pub const TOKEN_KIND_ADMIN: &str = "admin";
pub const SCOPE_READ: &str = "read";
pub const SCOPE_WRITE: &str = "write";

pub fn token_kind_valid(kind: &str) -> bool {
    kind == TOKEN_KIND_GATEWAY || kind == TOKEN_KIND_ADMIN
}

pub fn scope_valid(scope: &str) -> bool {
    scope == SCOPE_READ || scope == SCOPE_WRITE
}

/// Write implies read.
pub fn scope_allows(got: &str, want: &str) -> bool {
    if want == SCOPE_WRITE {
        got == SCOPE_WRITE
    } else {
        got == SCOPE_READ || got == SCOPE_WRITE
    }
}

/// Generates a raw API token and its display prefix. The prefix is the kind
/// marker plus the first six base64url characters.
pub fn generate_api_token(kind: &str) -> Result<(String, String), AuthError> {
    let marker = if kind == TOKEN_KIND_ADMIN {
        "adm_"
    } else {
        "gw_"
    };
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).map_err(|_| AuthError::HashFailed)?;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let body = URL_SAFE_NO_PAD.encode(buf);
    if body.len() < 6 {
        return Err(AuthError::HashFailed);
    }
    let prefix = format!("{marker}{}", &body[..6]);
    Ok((format!("{marker}{body}"), prefix))
}

/// SHA-256 digest of a raw token, as stored by the database.
pub fn token_digest(raw: &str) -> [u8; 32] {
    use sha2::Digest;
    Sha256::digest(raw.as_bytes()).into()
}

/// Constant-time token comparison against a stored digest.
pub fn token_matches(raw: &str, expected: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    let digest = token_digest(raw);
    digest.len() == expected.len() && digest.ct_eq(expected).into()
}

/// Random session identifier, base64url without padding.
pub fn new_session_token() -> Result<String, AuthError> {
    let mut buf = [0u8; 32];
    getrandom::getrandom(&mut buf).map_err(|_| AuthError::HashFailed)?;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cheap_params() -> Params {
        // Test-only parameters: fast but still structurally valid.
        Params {
            memory: 8_192,
            iterations: 1,
            parallelism: 1,
            salt_length: 16,
            key_length: 32,
        }
    }

    #[test]
    fn params_validate_the_documented_bounds() {
        assert!(Params::default().validate().is_ok());
        for bad in [
            Params {
                memory: 1024,
                ..Params::default()
            },
            Params {
                iterations: 0,
                ..Params::default()
            },
            Params {
                iterations: 11,
                ..Params::default()
            },
            Params {
                parallelism: 0,
                ..Params::default()
            },
            Params {
                parallelism: 17,
                ..Params::default()
            },
            Params {
                salt_length: 4,
                ..Params::default()
            },
            Params {
                key_length: 8,
                ..Params::default()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn hashes_and_verifies_with_the_pepper() {
        let params = cheap_params();
        let pepper = b"pepper";
        let encoded = hash_password("correct horse battery", params, pepper).expect("hash");
        assert!(encoded.starts_with("$argon2id$v=19$m=8192,t=1,p=1$"));
        assert_eq!(
            verify_password("correct horse battery", &encoded, params, pepper),
            Ok((true, false))
        );
        assert_eq!(
            verify_password("wrong password", &encoded, params, pepper),
            Ok((false, false))
        );
        // A different pepper cannot verify the hash.
        assert_eq!(
            verify_password("correct horse battery", &encoded, params, b"other"),
            Ok((false, false))
        );
    }

    #[test]
    fn detects_parameter_changes_that_require_a_rehash() {
        let encoded = hash_password("pw", cheap_params(), b"").expect("hash");
        assert!(!needs_rehash(&encoded, cheap_params()));
        assert!(needs_rehash(
            &encoded,
            Params {
                iterations: 2,
                ..cheap_params()
            }
        ));
        assert!(needs_rehash("not-a-phc", cheap_params()));
    }

    #[test]
    fn rejects_malformed_phc_strings() {
        for raw in [
            "",
            "$argon2id$v=19$m=8192,t=1,p=1$onlyfive",
            "$argon2i$v=19$m=8192,t=1,p=1$AA$AA",
            "$argon2id$v=18$m=8192,t=1,p=1$AA$AA",
            "$argon2id$v=19$m=1,t=1,p=1$AA$AA",
            "$argon2id$v=19$m=8192,t=1,p=1$not base64$AA",
        ] {
            assert!(parse_phc(raw).is_err(), "{raw}");
        }
    }

    #[test]
    fn password_policy_enforces_length_and_identity() {
        assert_eq!(
            validate_password("short", "user", "mail"),
            Err(AuthError::PasswordTooShort)
        );
        assert_eq!(
            validate_password(&"x".repeat(129), "user", "mail"),
            Err(AuthError::PasswordTooLong)
        );
        assert_eq!(
            validate_password("abcdefghijkluser", "user", "mail"),
            Err(AuthError::PasswordContainsIdentity)
        );
        assert!(validate_password("a long enough secret", "user", "mail").is_ok());
    }

    #[test]
    fn api_tokens_carry_the_kind_marker_and_a_display_prefix() {
        let (raw, prefix) = generate_api_token(TOKEN_KIND_GATEWAY).expect("token");
        assert!(raw.starts_with("gw_"));
        assert_eq!(raw.len(), 3 + 43);
        assert_eq!(prefix.len(), 3 + 6);
        assert!(raw.starts_with(&prefix));

        let (admin, admin_prefix) = generate_api_token(TOKEN_KIND_ADMIN).expect("token");
        assert!(admin.starts_with("adm_"));
        assert!(admin.starts_with(&admin_prefix));
        assert!(token_kind_valid(TOKEN_KIND_GATEWAY));
        assert!(!token_kind_valid("root"));
    }

    #[test]
    fn token_digest_matches_only_the_original_token() {
        let digest = token_digest("gw_abc");
        assert!(token_matches("gw_abc", &digest));
        assert!(!token_matches("gw_abd", &digest));
        assert!(!token_matches("gw_abc", &digest[..16]));
    }

    #[test]
    fn scopes_and_session_tokens_behave() {
        assert!(scope_allows(SCOPE_WRITE, SCOPE_READ));
        assert!(scope_allows(SCOPE_WRITE, SCOPE_WRITE));
        assert!(scope_allows(SCOPE_READ, SCOPE_READ));
        assert!(!scope_allows(SCOPE_READ, SCOPE_WRITE));
        let session = new_session_token().expect("session");
        assert_eq!(session.len(), 43);
    }
}

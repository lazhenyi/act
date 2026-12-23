//! `ACTIONS_RUNTIME_TOKEN` JWT creation and validation.
//!
//! Mirrors `pkg/common/auth.go:45-111 @9ae6f10` (HS256 tokens carrying
//! `scp: Actions.Results:<run>:<job>`) with an explicit clock parameter so
//! tests and the runner stay deterministic. The module lives in
//! `act-artifacts` because the artifact server validates these tokens while
//! `act-runner` issues them; the runner's `auth` module re-exports this API.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Failure while creating or validating an authorization token.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// The signing key was empty; Go rejects validation with this message.
    #[error("no authorization key configured")]
    NoAuthorizationKey,
    /// The `Authorization` header was not a non-empty `Bearer` value.
    #[error("missing bearer token")]
    MissingBearerToken,
    /// The token did not have three dot-separated segments.
    #[error("token contains an invalid number of segments")]
    MalformedToken,
    /// The JWT header did not declare HS256.
    #[error("unexpected signing method: {0}")]
    UnexpectedSigningMethod(String),
    /// Header or payload was not valid base64url/JSON.
    #[error("invalid token: {0}")]
    InvalidToken(String),
    /// The HMAC signature did not match the signing key.
    #[error("signature is invalid")]
    InvalidSignature,
    /// The current time is before the `nbf` claim.
    #[error("token is not valid yet")]
    NotValidYet,
    /// The current time is at or after the `exp` claim.
    #[error("token has expired")]
    TokenExpired,
}

/// Creates an `ACTIONS_RUNTIME_TOKEN` style JWT signed with `key` (HS256).
///
/// Mirrors `CreateSignedAuthorizationToken` in `pkg/common/auth.go:47-79
/// @9ae6f10`. `now_unix` replaces Go's `time.Now()` so callers control the
/// clock; `exp` is 24 hours after `now_unix` and `nbf` is `now_unix`.
///
/// # Panics
///
/// Never panics in practice: HMAC-SHA256 accepts keys of any length, which is
/// an invariant of the `hmac` crate's constructor.
#[must_use]
pub fn create_signed_authorization_token(
    key: &[u8],
    task_id: i64,
    run_id: i64,
    job_id: i64,
    now_unix: i64,
) -> String {
    let ac = json!([{"Scope": "", "Permission": 2}]).to_string();
    let claims = json!({
        "exp": now_unix + 24 * 60 * 60,
        "nbf": now_unix,
        "scp": format!("Actions.Results:{run_id}:{job_id}"),
        "TaskID": task_id,
        "RunID": run_id,
        "JobID": job_id,
        "ac": ac,
    });
    let header = json!({"alg": "HS256", "typ": "JWT"}).to_string();
    let signing_input = format!(
        "{}.{}",
        encode_unpadded(header.as_bytes()),
        encode_unpadded(claims.to_string().as_bytes())
    );
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(signing_input.as_bytes());
    let signature = mac.finalize().into_bytes();
    format!("{signing_input}.{}", encode_unpadded(&signature))
}

/// Validates an `Authorization: Bearer <token>` header and returns the run id.
///
/// Mirrors `ValidateAuthorizationToken` in `pkg/common/auth.go:84-111
/// @9ae6f10`: an empty key never validates, the scheme matches
/// case-insensitively, only HS256 is accepted, the HMAC signature must match,
/// and `nbf`/`exp` are checked against `now_unix`.
///
/// # Errors
///
/// Returns [`AuthError`] for a missing/invalid header, unsupported algorithm,
/// bad signature, malformed claims, or expired/not-yet-valid token.
pub fn validate_authorization_token(
    key: &[u8],
    authorization_header: &str,
    now_unix: i64,
) -> Result<i64, AuthError> {
    if key.is_empty() {
        return Err(AuthError::NoAuthorizationKey);
    }
    let Some((scheme, raw)) = authorization_header.split_once(' ') else {
        return Err(AuthError::MissingBearerToken);
    };
    if !scheme.eq_ignore_ascii_case("Bearer") || raw.trim().is_empty() {
        return Err(AuthError::MissingBearerToken);
    }
    validate_token(key, raw.trim(), now_unix)
}

/// Validates a raw JWT string (without the `Bearer ` prefix).
///
/// # Errors
///
/// Returns [`AuthError`] when the token is malformed, uses another algorithm,
/// has an invalid signature, or fails the time claims at `now_unix`.
///
/// # Panics
///
/// Never panics in practice: HMAC-SHA256 accepts keys of any length, which is
/// an invariant of the `hmac` crate's constructor.
pub fn validate_token(key: &[u8], token: &str, now_unix: i64) -> Result<i64, AuthError> {
    if key.is_empty() {
        return Err(AuthError::NoAuthorizationKey);
    }
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(AuthError::MalformedToken);
    }
    let header_bytes = decode_unpadded(parts[0])?;
    let payload_bytes = decode_unpadded(parts[1])?;
    let signature = decode_unpadded(parts[2])?;
    let header: Value = serde_json::from_slice(&header_bytes)
        .map_err(|err| AuthError::InvalidToken(err.to_string()))?;
    let algorithm = header.get("alg").and_then(Value::as_str).unwrap_or("");
    if algorithm != "HS256" {
        let shown = header
            .get("alg")
            .map(Value::to_string)
            .unwrap_or_else(|| "null".to_owned());
        return Err(AuthError::UnexpectedSigningMethod(shown));
    }
    let signing_input = format!("{}.{}", parts[0], parts[1]);
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(signing_input.as_bytes());
    if mac.verify_slice(&signature).is_err() {
        return Err(AuthError::InvalidSignature);
    }
    let payload: Value = serde_json::from_slice(&payload_bytes)
        .map_err(|err| AuthError::InvalidToken(err.to_string()))?;
    if let Some(nbf) = numeric_date(&payload, "nbf")?
        && now_unix < nbf
    {
        return Err(AuthError::NotValidYet);
    }
    if let Some(exp) = numeric_date(&payload, "exp")?
        && now_unix >= exp
    {
        return Err(AuthError::TokenExpired);
    }
    let run_id = payload.get("RunID").and_then(Value::as_i64).unwrap_or(0);
    Ok(run_id)
}

/// Decodes the payload of `token` without verifying its signature.
///
/// Provided for diagnostics and tests; callers must not trust the claims for
/// authorization decisions.
///
/// # Errors
///
/// Returns [`AuthError`] when the token shape or payload JSON is invalid.
pub fn parse_unverified_claims(token: &str) -> Result<Value, AuthError> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(AuthError::MalformedToken);
    }
    let payload_bytes = decode_unpadded(parts[1])?;
    serde_json::from_slice(&payload_bytes).map_err(|err| AuthError::InvalidToken(err.to_string()))
}

fn numeric_date(payload: &Value, field: &str) -> Result<Option<i64>, AuthError> {
    match payload.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .or_else(|| value.as_f64().map(|number| number as i64))
            .map(Some)
            .ok_or_else(|| AuthError::InvalidToken(format!("invalid {field} claim"))),
    }
}

fn encode_unpadded(input: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(input)
}

fn decode_unpadded(input: &str) -> Result<Vec<u8>, AuthError> {
    URL_SAFE_NO_PAD
        .decode(input.as_bytes())
        .map_err(|_| AuthError::InvalidToken("illegal base64 data".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_round_trips_and_carries_run_id_scope() {
        let token = create_signed_authorization_token(b"key", 7, 7, 7, 1000);
        assert_eq!(
            validate_authorization_token(b"key", &format!("Bearer {token}"), 1000).unwrap(),
            7
        );
        let claims = parse_unverified_claims(&token).unwrap();
        assert_eq!(claims["scp"], "Actions.Results:7:7");
        assert_eq!(claims["RunID"], 7);
        assert_eq!(claims["TaskID"], 7);
        assert_eq!(claims["JobID"], 7);
        assert_eq!(claims["exp"], 1000 + 86_400);
        assert_eq!(claims["nbf"], 1000);
    }

    #[test]
    fn validation_rejects_bad_inputs() {
        let token = create_signed_authorization_token(b"key", 1, 1, 1, 1000);
        assert_eq!(
            validate_authorization_token(b"", &format!("Bearer {token}"), 1000),
            Err(AuthError::NoAuthorizationKey)
        );
        assert_eq!(
            validate_authorization_token(b"key", "Token abc", 1000),
            Err(AuthError::MissingBearerToken)
        );
        assert_eq!(
            validate_authorization_token(b"key", &format!("Bearer {token}"), 1000),
            Ok(1)
        );
        assert_eq!(
            validate_authorization_token(b"key", &format!("bearer {token}"), 1000),
            Ok(1)
        );
        assert_eq!(
            validate_authorization_token(b"other", &format!("Bearer {token}"), 1000),
            Err(AuthError::InvalidSignature)
        );
        assert_eq!(
            validate_authorization_token(b"key", &format!("Bearer {token}"), 1000 + 86_400),
            Err(AuthError::TokenExpired)
        );
        assert_eq!(
            validate_authorization_token(b"key", &format!("Bearer {token}"), 999),
            Err(AuthError::NotValidYet)
        );
        assert_eq!(
            validate_authorization_token(b"key", "Bearer abc", 1000),
            Err(AuthError::MalformedToken)
        );
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_case_2() {
        let mut mac = HmacSha256::new_from_slice(b"Jefe").expect("key");
        mac.update(b"what do ya want for nothing?");
        let digest = mac.finalize().into_bytes();
        let mut hex = String::new();
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
        }
        assert_eq!(
            hex,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}

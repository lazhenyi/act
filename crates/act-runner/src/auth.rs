//! `ACTIONS_RUNTIME_TOKEN` JWT creation and validation.
//!
//! The implementation lives in `act-artifacts` so the artifact server can
//! validate tokens without depending on the runner; this module re-exports the
//! runner's public `auth` API. Tokens are HS256-signed and carry the
//! `scp: Actions.Results:<run>:<job>` claim.

pub use act_artifacts::{
    AuthError, create_signed_authorization_token, parse_unverified_claims,
    validate_authorization_token, validate_token,
};

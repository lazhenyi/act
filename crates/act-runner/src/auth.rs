//! `ACTIONS_RUNTIME_TOKEN` JWT creation and validation.
//!
//! The implementation lives in `act-artifacts` so the artifact server can
//! validate tokens without depending on the runner; this module preserves the
//! runner's public `auth` API by re-exporting it. Mirrors
//! `pkg/common/auth.go:45-111 @9ae6f10` (HS256 tokens carrying
//! `scp: Actions.Results:<run>:<job>`).

pub use act_artifacts::{
    AuthError, create_signed_authorization_token, parse_unverified_claims,
    validate_authorization_token, validate_token,
};

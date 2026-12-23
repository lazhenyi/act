//! Pure `${{ }}` expression engine for GitHub Actions.
//!
//! Owns lexing, parsing, evaluation, and the value and coercion rules that
//! turn an expression such as `${{ github.event_name == 'push' }}` into a
//! value. The engine performs no I/O and reads no clock or environment:
//! callers pass every input explicitly, which keeps evaluation deterministic
//! and cheap to test.
//!
//! In the workspace it depends only on `act-core` and is consumed by
//! `act-runner` for step conditions, interpolation, and trigger evaluation.

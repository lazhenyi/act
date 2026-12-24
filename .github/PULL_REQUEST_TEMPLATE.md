## Summary

<!-- What changed and why? Link the related issue if one exists. -->

## Testing

<!-- Describe the tests or commands you ran. -->

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `cargo doc --workspace --no-deps`
- [ ] CLI surface check (`scripts/compare-cli-surface.ps1`), when the CLI surface changed

## Checklist

- [ ] Documentation updated when behavior, flags, or configuration changed
- [ ] No secrets, tokens, or credentials added to code, fixtures, scripts, or logs
- [ ] Comments and docs follow the standards in `AGENTS.md`

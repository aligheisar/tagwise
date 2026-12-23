# Validation

Before handing off changes, run the same checks as the CI `validate` job from
the repository root with stable Rust, rustfmt, and Clippy.

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

See [.github/workflows/ci.yml](.github/workflows/ci.yml) for the current CI commands.

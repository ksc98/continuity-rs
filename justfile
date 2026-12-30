check:
    cargo fmt --check
    cargo clippy --locked --all-targets -- -D warnings
    cargo test --locked
    env -u WAYLAND_DISPLAY xvfb-run -a cargo test --locked x11_roundtrip -- --ignored

install:
    cargo install --locked --path . --root "$HOME/.local"

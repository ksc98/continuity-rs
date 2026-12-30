.PHONY: check install install-radio

check:
	cargo fmt --check
	cargo clippy --locked --all-targets -- -D warnings
	cargo test --locked
	env -u WAYLAND_DISPLAY xvfb-run -a cargo test --locked x11_roundtrip -- --ignored

install:
	cargo install --locked --path . --root "$(HOME)/.local"

install-radio:
	cargo build --release --locked --bin continuity-radio
	sudo install -Dm755 target/release/continuity-radio /usr/local/libexec/continuity-radio

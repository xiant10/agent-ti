# The targets every t10 sub project has (the workspace's proposals/dev-loop.md).
# CI runs make ci.
# make test needs nothing running.

.PHONY: build lint test ci

build:
	cargo build --locked

lint:
	cargo fmt --check
	cargo clippy --all-targets --locked -- -D warnings

test:
	cargo test --locked

ci: lint test

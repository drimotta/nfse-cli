# SPDX-License-Identifier: GPL-3.0-only
.PHONY: test
test:
	cargo test
	cargo clippy --all-targets -- -D warnings
	cargo fmt --check

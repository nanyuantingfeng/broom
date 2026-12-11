.PHONY: app app-debug release-pkg run demo test check

app:
	./scripts/bundle.sh --release

app-debug:
	./scripts/bundle.sh --debug

release-pkg:
	./scripts/package-release.sh

run:
	cargo run --release -p broom-app

demo:
	cargo run -p broom-app -- --demo

check:
	cargo check --workspace --all-targets

test:
	cargo test -p disk-core

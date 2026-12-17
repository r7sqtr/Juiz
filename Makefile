.PHONY: build test itest app run clean

build:
	RUSTFLAGS="$(RUSTFLAGS) --remap-path-prefix=$(HOME)=~" cargo build --locked --release -p juiz

test:
	cargo test --workspace

itest:
	JUIZ_ITEST=1 cargo test --workspace

app:
	./scripts/bundle-macos.sh release

run: app
	/usr/bin/open dist/Juiz.app

clean:
	cargo clean

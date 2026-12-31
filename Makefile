.PHONY: build check test status install deploy deploy-android deploy-pi4 deploy-echo-dot deploy-nexus-6p deploy-esp32 deploy-all hil

PREFIX ?= $(HOME)/.local

build:
	@cargo build --workspace --exclude mayphus-android

check:
	@cargo clippy --workspace --exclude mayphus-android --all-targets -- -D warnings
	@cargo clippy -p mayphus-cli --features media,edge --all-targets -- -D warnings
	@cargo check -p mayphus --no-default-features
	@cargo check -p mayphus-tools --no-default-features
	@cargo check -p mayphus-stage --no-default-features
	@cargo check -p mayphus-stage --no-default-features --features server
	@cargo check -p mayphus-stage --no-default-features --features media
	@cargo check -p mayphus-cli --no-default-features --features edge
	@cargo check -p mayphus-android
	@cargo check -p mayphus-android --features vision

test:
	@cargo test -p mayphus --all-features
	@cargo test -p mayphus-tools --all-features
	@cargo test -p mayphus-sense
	@cargo test -p mayphus-voice
	@cargo test -p mayphus-sip
	@cargo test -p mayphus-a2ui-parse
	@cargo test -p mayphus-stage --all-features
	@cargo test -p mayphus-mcp
	@cargo test -p mayphus-edge
	@cargo test -p mayphus-cli --features media,edge
	@cd ports/android && python3 -m unittest discover -s test -p "test_*.py"
	@cd ports/echo-dot && python3 -m unittest discover -s test -p "test_*.py"
	@cd ports/nexus-6p && python3 -m unittest discover -s test -p "test_*.py"

hil:
	@MAYPHUS_REPO_DIR="$(CURDIR)" python3 ops/hil_verify.py $(HIL_ARGS)

status:
	@cargo run -q -p mayphus-cli -- status $(STATUS_URL)

install:
	@cargo build -p mayphus-cli --release $(if $(FEATURES),--features $(FEATURES),)
	@if [ "$$(uname -s)" = "Darwin" ]; then \
	  SIGN_ID="$${MAYPHUS_CODESIGN_ID:-$$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Apple Development:[^"]*\)".*/\1/p' | head -n1)}"; \
	  if [ -n "$$SIGN_ID" ]; then \
	    codesign --force --sign "$$SIGN_ID" --identifier org.mayphus.node "$(CURDIR)/target/release/mayphus" && \
	    echo "signed $(CURDIR)/target/release/mayphus with $$SIGN_ID (org.mayphus.node)"; \
	  fi; \
	fi
	@mkdir -p "$(PREFIX)/bin"
	@ln -sf "$(CURDIR)/target/release/mayphus" "$(PREFIX)/bin/mayphus"
	@echo "installed $(PREFIX)/bin/mayphus -> $(CURDIR)/target/release/mayphus"

deploy:
	@bash ops/deploy.sh

deploy-android:
	@cd ports/android && make deploy

deploy-pi4:
	@bash ops/deploy-pi4.sh

deploy-echo-dot:
	@cd ports/echo-dot && make deploy

deploy-nexus-6p:
	@cd ports/nexus-6p && make deploy

deploy-esp32:
	@bash ports/esp32/scripts/build_and_flash.sh

deploy-all: deploy deploy-pi4 deploy-android
	@if adb devices 2>/dev/null | grep -q "device$$"; then $(MAKE) deploy-echo-dot; else echo "[deploy-all] echo-dot USB not attached; skipping deploy-echo-dot"; fi

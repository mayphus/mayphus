.PHONY: build check test status install deploy deploy-android deploy-pi4 deploy-echo-dot deploy-esp32

MAYPHUS_HOME ?= ../mayphus-home
PREFIX ?= $(HOME)/.local
PROFILE ?= default

build:
	@MAYPHUS_PROFILE=$(PROFILE) cargo build --workspace --exclude mayphus-android

check:
	@cargo clippy --workspace --exclude mayphus-android --all-targets -- -D warnings
	@cargo clippy -p mayphus-cli --features media,edge --all-targets -- -D warnings
	@cargo check -p mayphus-core --no-default-features
	@cargo check -p mayphus-cli --no-default-features --features echo-dsp

test:
	@cargo test -p mayphus-core --all-features
	@cargo test -p mayphus-cli --features media,edge
	@node core/tests/web_ui_render.mjs
	@cd devices/android && python3 -m unittest discover -s test -p "test_*.py"
	@cd devices/echo-dot && python3 -m unittest discover -s test -p "test_*.py"

status:
	@cargo run -q -p mayphus-cli -- status $(STATUS_URL)

install:
	@MAYPHUS_PROFILE=$(PROFILE) cargo build -p mayphus-cli --release $(if $(FEATURES),--features $(FEATURES),)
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
	@test -f "$(MAYPHUS_HOME)/ops/deploy.sh" || { echo "ERROR: $(MAYPHUS_HOME)/ops/deploy.sh not found (set MAYPHUS_HOME)"; exit 1; }
	@MAYPHUS_PROFILE=$(PROFILE) MAYPHUS_REPO_DIR="$(CURDIR)" bash "$(MAYPHUS_HOME)/ops/deploy.sh"

deploy-android:
	@cd devices/android && MAYPHUS_PROFILE=$(PROFILE) make deploy

deploy-pi4:
	@test -f "$(MAYPHUS_HOME)/ops/deploy-pi4.sh" || { echo "ERROR: $(MAYPHUS_HOME)/ops/deploy-pi4.sh not found (set MAYPHUS_HOME)"; exit 1; }
	@MAYPHUS_PROFILE=$(PROFILE) MAYPHUS_REPO_DIR="$(CURDIR)" bash "$(MAYPHUS_HOME)/ops/deploy-pi4.sh"

deploy-echo-dot:
	@cd devices/echo-dot && MAYPHUS_PROFILE=$(PROFILE) make deploy

deploy-esp32:
	@MAYPHUS_PROFILE=$(PROFILE) bash devices/esp32/scripts/build_and_flash.sh

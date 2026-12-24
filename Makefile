.PHONY: build check test status install deploy deploy-android deploy-pi4 deploy-echo-dot deploy-esp32

MAYPHUS_HOME ?= ../mayphus-home
PREFIX ?= $(HOME)/.local
PROFILE ?= default

build:
	@MAYPHUS_PROFILE=$(PROFILE) cargo build --workspace --exclude mayphus-android

check:
	@cargo clippy --workspace --exclude mayphus-android --all-targets -- -D warnings
	@cargo check -p mayphus-core --no-default-features
	@cargo check -p mayphus-node --no-default-features --features echo-dsp

test:
	@cargo test --workspace --exclude mayphus-android
	@cd platforms/android && python3 -m unittest discover -s test -p "test_*.py"
	@cd platforms/echo-dot && python3 -m unittest discover -s test -p "test_*.py"

status:
	@cargo run -q -p mayphus-node -- status $(STATUS_URL)

install:
	@MAYPHUS_PROFILE=$(PROFILE) cargo build -p mayphus-node --release $(if $(FEATURES),--features $(FEATURES),)
	@mkdir -p "$(PREFIX)/bin"
	@ln -sf "$(CURDIR)/target/release/mayphus" "$(PREFIX)/bin/mayphus"
	@echo "installed $(PREFIX)/bin/mayphus -> $(CURDIR)/target/release/mayphus"

deploy:
	@test -f "$(MAYPHUS_HOME)/ops/deploy.sh" || { echo "ERROR: $(MAYPHUS_HOME)/ops/deploy.sh not found (set MAYPHUS_HOME)"; exit 1; }
	@MAYPHUS_PROFILE=$(PROFILE) MAYPHUS_REPO_DIR="$(CURDIR)" bash "$(MAYPHUS_HOME)/ops/deploy.sh"

deploy-android:
	@cd platforms/android && MAYPHUS_PROFILE=$(PROFILE) make deploy

deploy-pi4:
	@test -f "$(MAYPHUS_HOME)/ops/deploy-pi4.sh" || { echo "ERROR: $(MAYPHUS_HOME)/ops/deploy-pi4.sh not found (set MAYPHUS_HOME)"; exit 1; }
	@MAYPHUS_PROFILE=$(PROFILE) MAYPHUS_REPO_DIR="$(CURDIR)" bash "$(MAYPHUS_HOME)/ops/deploy-pi4.sh"

deploy-echo-dot:
	@cd platforms/echo-dot && MAYPHUS_PROFILE=$(PROFILE) make deploy

deploy-esp32:
	@MAYPHUS_PROFILE=$(PROFILE) bash platforms/esp32/scripts/build_and_flash.sh

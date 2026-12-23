.PHONY: build test status install deploy deploy-android deploy-tv deploy-echo-dot deploy-mac

MAYPHUS_HOME ?= ../mayphus-home
PREFIX ?= $(HOME)/.local
PROFILE ?= default

build:
	@MAYPHUS_PROFILE=$(PROFILE) cargo build --workspace --exclude mayphus-android

test:
	@cargo test --workspace --exclude mayphus-android
	@cd platforms/android && python3 -m unittest discover -s test -p "test_*.py"
	@cd platforms/echo-dot && python3 -m unittest discover -s test -p "test_*.py"
	@if [ "$$(uname -s)" = "Darwin" ]; then $(MAKE) -C platforms/mac test; fi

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

deploy-tv:
	@test -f "$(MAYPHUS_HOME)/ops/deploy-tv.sh" || { echo "ERROR: $(MAYPHUS_HOME)/ops/deploy-tv.sh not found (set MAYPHUS_HOME)"; exit 1; }
	@MAYPHUS_PROFILE=$(PROFILE) MAYPHUS_REPO_DIR="$(CURDIR)" bash "$(MAYPHUS_HOME)/ops/deploy-tv.sh"

deploy-echo-dot:
	@cd platforms/echo-dot && MAYPHUS_PROFILE=$(PROFILE) make deploy

deploy-mac:
	@$(MAKE) -C platforms/mac deploy

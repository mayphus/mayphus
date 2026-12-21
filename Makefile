.PHONY: build test status deploy deploy-android deploy-tv deploy-echo-dot

MAYPHUS_HOME ?= ../mayphus-home

build:
	@cargo build --workspace --exclude mayphus-android

test:
	@cargo test --workspace --exclude mayphus-android
	@cd platforms/android && python3 -m unittest discover -s test -p "test_*.py"
	@cd platforms/echo-dot && python3 -m unittest discover -s test -p "test_*.py"

status:
	@cargo run -q -p mayphus-node -- status $(STATUS_URL)

deploy:
	@test -f "$(MAYPHUS_HOME)/ops/deploy.sh" || { echo "ERROR: $(MAYPHUS_HOME)/ops/deploy.sh not found (set MAYPHUS_HOME)"; exit 1; }
	@MAYPHUS_REPO_DIR="$(CURDIR)" bash "$(MAYPHUS_HOME)/ops/deploy.sh"

deploy-android:
	@cd platforms/android && make deploy

deploy-tv:
	@test -f "$(MAYPHUS_HOME)/ops/deploy-tv.sh" || { echo "ERROR: $(MAYPHUS_HOME)/ops/deploy-tv.sh not found (set MAYPHUS_HOME)"; exit 1; }
	@MAYPHUS_REPO_DIR="$(CURDIR)" bash "$(MAYPHUS_HOME)/ops/deploy-tv.sh"

deploy-echo-dot:
	@cd platforms/echo-dot && make deploy

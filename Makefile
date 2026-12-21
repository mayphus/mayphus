.PHONY: build test deploy deploy-android deploy-tv deploy-echo-dot

build:
	@cargo build --workspace --exclude mayphus-android

test:
	@cargo test --workspace --exclude mayphus-android
	@cd platforms/android && python3 -m unittest discover -s test -p "test_*.py"
	@cd platforms/echo-dot && python3 -m unittest discover -s test -p "test_*.py"

deploy:
	@bash ops/deploy.sh

deploy-android:
	@cd platforms/android && make deploy

deploy-tv:
	@bash ops/deploy-tv.sh

deploy-echo-dot:
	@cd platforms/echo-dot && make deploy

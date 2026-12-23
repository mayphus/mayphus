.PHONY: build test deploy

APP_BUNDLE := build/Mayphus.app
BINARY := $(APP_BUNDLE)/Contents/MacOS/mayphus-mac
INSTALL_APP := $(HOME)/Applications/Mayphus.app
LAUNCH_AGENT := $(HOME)/Library/LaunchAgents/org.mayphus.mac.plist

build:
	@mkdir -p "$(APP_BUNDLE)/Contents/MacOS"
	@swiftc -O -framework AppKit -framework WebKit -framework AVFoundation -framework ApplicationServices mayphus-mac.swift -o "$(BINARY)"
	@cp Info.plist "$(APP_BUNDLE)/Contents/Info.plist"
	@codesign --force --sign - --identifier org.mayphus.mac "$(APP_BUNDLE)"

test: build
	@"$(BINARY)" --self-test

deploy: build
	@mkdir -p "$(HOME)/Applications" "$(HOME)/Library/LaunchAgents" "$(HOME)/.mayphus/logs"
	@rm -rf "$(INSTALL_APP)"
	@cp -R "$(APP_BUNDLE)" "$(INSTALL_APP)"
	@codesign --force --sign - --identifier org.mayphus.mac "$(INSTALL_APP)"
	@sed "s|__HOME__|$(HOME)|g" org.mayphus.mac.plist > "$(LAUNCH_AGENT)"
	@launchctl bootout "gui/$$(id -u)/org.mayphus.mac" 2>/dev/null || true
	@launchctl bootstrap "gui/$$(id -u)" "$(LAUNCH_AGENT)"
	@launchctl kickstart -k "gui/$$(id -u)/org.mayphus.mac"
	@echo "deployed $(INSTALL_APP) and started org.mayphus.mac"

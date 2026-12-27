.PHONY: build test status wifi boot-hook deploy

build:
	@bash scripts/build.sh

test:
	@python3 -m unittest discover -s test -p "test_*.py"

status:
	@bash scripts/status.sh

wifi:
	@bash scripts/wifi.sh

boot-hook:
	@bash scripts/install-boot-hook.sh

deploy:
	@bash deploy.sh

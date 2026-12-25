.PHONY: build build-appliance build-phone build-tv build-all test status deploy install-phone install-tv

build: build-appliance

build-appliance:
	@FLAVOR=appliance bash scripts/build.sh

build-phone:
	@FLAVOR=phone bash scripts/build.sh

build-tv:
	@FLAVOR=tv bash scripts/build.sh

build-all:
	@FLAVOR=all bash scripts/build.sh

test:
	@python3 -m unittest discover -s test -p "test_*.py"

status:
	@bash scripts/status.sh

deploy:
	@FLAVOR=appliance bash deploy.sh

install-phone:
	@FLAVOR=phone bash deploy.sh

install-tv:
	@FLAVOR=tv bash deploy.sh

legacy_tmpdir = $(if $(filter command line,$(origin TMPDIR)),$(TMPDIR),/Users/josh/d/gcsf/.work/tmp)
legacy_env = env TMPDIR="$(legacy_tmpdir)"
INSTALL ?= /Users/josh/d/gcsf/.work/tmp/f1-install
SIGN_IDENTITY ?= GCSF Local Signing

.DEFAULT_GOAL := all
include dev/Makefile.rust

.PHONY: all build release doctor test sign install test-mounted test-live clean

all: build

build:
	mkdir -p "$(legacy_tmpdir)"
	$(legacy_env) swift build

release:
	mkdir -p "$(legacy_tmpdir)"
	$(legacy_env) swift build -c release

doctor:
	mkdir -p "$(legacy_tmpdir)"
	$(legacy_env) bash doctor/doctor.sh

test:
	$(legacy_env) swift test

sign: build
	$(legacy_env) codesign --force --sign "$(SIGN_IDENTITY)" --identifier com.joshuarli.gcsf.cli .build/debug/gcsf

install: release
	mkdir -p "$(INSTALL)"
	cp "$(CURDIR)/.build/release/gcsf" "$(INSTALL)/gcsf"
	$(legacy_env) codesign --force --sign "$(SIGN_IDENTITY)" --identifier com.joshuarli.gcsf.cli "$(INSTALL)/gcsf"
	@printf 'installed %s\n' "$(INSTALL)/gcsf"

test-mounted:
	$(legacy_env) tests/fuse/test_mounted.sh all

test-live: sign
	@test -n "$(SESSION)" -a -n "$(MOUNTPOINT)" || { echo "usage: make test-live SESSION=default MOUNTPOINT=\$$HOME/Volumes/gcsf-default" >&2; exit 2; }
	$(legacy_env) tests/fuse/test_live.sh "$(SESSION)" "$(MOUNTPOINT)"

clean:
	rm -rf "$(CURDIR)/.build"
	rm -f "$(INSTALL)/gcsf"

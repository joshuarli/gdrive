TMPDIR := /Users/josh/d/gcsf/.work/tmp
INSTALL ?= /Users/josh/d/gcsf/.work/tmp/f1-install
SIGN_IDENTITY ?= GCSF Local Signing
legacy_targets := all build release doctor test sign install test-mounted test-live clean
$(legacy_targets): export TMPDIR := $(TMPDIR)

.DEFAULT_GOAL := all
include dev/Makefile.rust

.PHONY: all build release doctor test sign install test-mounted test-live clean

all: build

build:
	mkdir -p "$(TMPDIR)"
	swift build

release:
	mkdir -p "$(TMPDIR)"
	swift build -c release

doctor:
	mkdir -p "$(TMPDIR)"
	bash doctor/doctor.sh

test:
	swift test

sign: build
	codesign --force --sign "$(SIGN_IDENTITY)" --identifier com.joshuarli.gcsf.cli .build/debug/gcsf

install: release
	mkdir -p "$(INSTALL)"
	cp "$(CURDIR)/.build/release/gcsf" "$(INSTALL)/gcsf"
	codesign --force --sign "$(SIGN_IDENTITY)" --identifier com.joshuarli.gcsf.cli "$(INSTALL)/gcsf"
	@printf 'installed %s\n' "$(INSTALL)/gcsf"

test-mounted:
	tests/fuse/test_mounted.sh all

test-live: sign
	@test -n "$(SESSION)" -a -n "$(MOUNTPOINT)" || { echo "usage: make test-live SESSION=default MOUNTPOINT=\$$HOME/Volumes/gcsf-default" >&2; exit 2; }
	tests/fuse/test_live.sh "$(SESSION)" "$(MOUNTPOINT)"

clean:
	rm -rf "$(CURDIR)/.build"
	rm -f "$(INSTALL)/gcsf"

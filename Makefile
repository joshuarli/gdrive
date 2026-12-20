# GCSF: the primary product is the Rust direct-transfer CLI.
# Swift/C/macFUSE sources remain only as a historical recovery oracle;
# their targets are explicitly legacy-* and are not the default.
include dev/Makefile.rust

INSTALL ?= /Users/josh/d/gcsf/.work/tmp/f1-install

.DEFAULT_GOAL := all

.PHONY: all build release test lint fmt install clean legacy-build legacy-test legacy-release legacy-install

all: build

build: rust-build

release: rust-build

test: rust-test

lint: rust-lint

fmt: rust-fmt

# Install the Rust binary. No signing, no Swift, no macFUSE.
install:
	mkdir -p "$(INSTALL)"
	@if [ -n "$(RUST_TARGET)" ] && [ -f "$(CURDIR)/target/$(RUST_TARGET)/release/gcsf" ]; then \
		cp "$(CURDIR)/target/$(RUST_TARGET)/release/gcsf" "$(INSTALL)/gcsf"; \
	else \
		cp "$(CURDIR)/target/release/gcsf" "$(INSTALL)/gcsf"; \
	fi
	@printf 'installed %s\n' "$(INSTALL)/gcsf"

clean:
	rm -f "$(INSTALL)/gcsf"
	rm -rf "$(CURDIR)/target"

# ---- Legacy Swift/C/macFUSE oracle (historical only) ----
legacy_tmpdir = $(if $(filter command line,$(origin TMPDIR)),$(TMPDIR),/Users/josh/d/gcsf/.work/tmp)
legacy_env = env TMPDIR="$(legacy_tmpdir)"

legacy-build:
	mkdir -p "$(legacy_tmpdir)"
	$(legacy_env) swift build

legacy-release:
	mkdir -p "$(legacy_tmpdir)"
	$(legacy_env) swift build -c release

legacy-test:
	$(legacy_env) swift test

legacy-install: legacy-release
	mkdir -p "$(INSTALL)"
	cp "$(CURDIR)/.build/release/gcsf" "$(INSTALL)/gcsf"

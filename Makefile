CARGO ?= cargo
TARGET ?=
PREFIX ?= $(HOME)/.local
INSTALL ?= $(PREFIX)/bin
REVISION ?= $(shell git rev-parse --verify HEAD 2>/dev/null)
CARGO_TARGET_DIR ?= $(CURDIR)/target
CARGO_ARGS = --locked $(if $(TARGET),--target $(TARGET))
BINARY = $(CARGO_TARGET_DIR)/$(if $(TARGET),$(TARGET)/)dist/gdrive

export CARGO_TARGET_DIR
export GDRIVE_REVISION = $(REVISION)

.PHONY: build test lint release install fetch-ci test-ci clean

build:
	$(CARGO) build $(CARGO_ARGS)

test:
	mkdir -p .work/tmp
	TMPDIR="$(CURDIR)/.work/tmp" $(CARGO) test $(CARGO_ARGS) --all-targets

lint:
	CARGO_BUILD_WARNINGS=deny cargo check $(CARGO_ARGS) --all-targets

release:
	$(CARGO) build $(CARGO_ARGS) --profile dist

install: release
	mkdir -p "$(INSTALL)"
	cp "$(BINARY)" "$(INSTALL)/.gdrive.new"
	mv -f "$(INSTALL)/.gdrive.new" "$(INSTALL)/gdrive"

CI_IMAGE = ghcr.io/joshuarli/musl-toolchain@sha256:c0219cb1f54adf5f28879ca646b21363ef2a0aefcd0b5d08654712ef061454c6
CI_CARGO_HOME = $(CURDIR)/.work/ci-cargo
CI_OUT = $(CURDIR)/.work/ci-out
CI_RUN = docker run --rm --init --mount "type=bind,src=$(CURDIR),dst=/work,readonly" \
  --mount "type=bind,src=$(CI_CARGO_HOME),dst=/ci-cargo" \
  --env CARGO_HOME=/ci-cargo --env CARGO_TARGET_DIR=/tmp/target \
  --env GDRIVE_REVISION="$(REVISION)"

# The Linux gate needs the network only to fetch crates.
fetch-ci:
	mkdir -p "$(CI_CARGO_HOME)"
	$(CI_RUN) $(CI_IMAGE) cargo fetch --locked

# Leaves the verified static binary in .work/ci-out.
test-ci:
	mkdir -p "$(CI_OUT)"
	$(CI_RUN) --network none --mount "type=bind,src=$(CI_OUT),dst=/out" \
	  $(CI_IMAGE) sh scripts/ci-linux.sh

clean:
	rm -rf -- ./target

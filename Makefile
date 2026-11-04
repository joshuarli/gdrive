TMPDIR := /Users/josh/d/gcsf/.work/tmp
DD := /Users/josh/d/gcsf/.work/tmp/f1-dd
INSTALL := /Users/josh/d/gcsf/.work/tmp/f1-install
export TMPDIR

.PHONY: all build release doctor test smoke install mount umount test-live sign clean

all: build

build: SWIFT_CONFIGURATION := debug
build: XCODE_CONFIGURATION := Debug
release: SWIFT_CONFIGURATION := release
release: XCODE_CONFIGURATION := Release

build release:
	mkdir -p "$(TMPDIR)" "$(DD)"
	swift build -c $(SWIFT_CONFIGURATION)
	xcodebuild -project GCSF.xcodeproj -scheme GCSFHost -configuration $(XCODE_CONFIGURATION) \
		-destination 'platform=macOS,arch=arm64' \
		-derivedDataPath "$(DD)" \
		CODE_SIGNING_ALLOWED=NO \
		CODE_SIGNING_REQUIRED=NO \
		CODE_SIGN_IDENTITY= \
		AD_HOC_CODE_SIGNING_ALLOWED=NO \
		CODE_SIGN_INJECT_BASE_ENTITLEMENTS=NO

doctor:
	mkdir -p "$(TMPDIR)"
	bash doctor/doctor.sh

test:
	swift test

sign:
	codesign --force --sign "GCSF Local Signing" --identifier com.joshuarli.gcsf.cli .build/debug/gcsf

smoke:
	@echo "smoke is parked" >&2
	@exit 1

install: release
	mkdir -p "$(INSTALL)"
	cp "$(CURDIR)/.build/release/gcsf" "$(INSTALL)/gcsf"
	codesign --force --sign "GCSF Local Signing" --identifier com.joshuarli.gcsf.cli "$(INSTALL)/gcsf"
	rm -rf "$(INSTALL)/GCSFHost.app"
	cp -R "$(DD)/Build/Products/Release/GCSFHost.app" "$(INSTALL)/GCSFHost.app"

mount:
	@echo "mount is parked" >&2
	@exit 1

umount:
	@echo "umount is parked" >&2
	@exit 1

test-live:
	@echo "test-live is parked" >&2
	@exit 1

clean:
	rm -rf "$(CURDIR)/.build" "$(DD)" "$(TMPDIR)/f0-doctor" "$(TMPDIR)/f0-doctor-swiftc.log" "$(INSTALL)"

# android-oem-bridge workspace Makefile
#
# Targets mirror the repository validation gate and the release packaging
# layout used by .github/workflows/release-artifacts.yml.

.PHONY: build test lint bench fmt doc package-check cross-compile

# Default target: build the workspace.
build:
	cargo build --workspace

# Run the full workspace test suite (unit + integration + doc tests).
test:
	cargo test --workspace

# Lint all workspace targets; warnings are denied to match CI/validation gate.
lint:
	cargo clippy --workspace --all-targets -- -D warnings

# Ensure benchmarks compile (no benchmark execution).
bench:
	cargo bench --no-run

# Check formatting for the whole workspace.
fmt:
	cargo fmt --all -- --check

# Build workspace API documentation without external dependencies.
doc:
	cargo doc --workspace --no-deps

# Verify the clean release bundle layout used by .github/workflows/release-artifacts.yml.
# This does not build release artifacts; it checks that the source/package inputs exist
# and that the runtime/source bundle compositions are well-defined.
package-check:
	@set -eu; \
	echo "== release packaging inputs =="; \
	for p in Cargo.toml Cargo.lock Makefile README.md LICENSE crates docs .github/workflows/release-artifacts.yml; do \
		test -e "$$p" || { echo "missing required packaging input: $$p" >&2; exit 1; }; \
	done; \
	echo "== runtime bundle (expected contents) =="; \
	printf '%s\n' libproxy_bridge.so README.md LICENSE SHA256SUMS.txt; \
	echo "== clean source bundle (expected contents) =="; \
	printf '%s\n' Cargo.toml Cargo.lock Makefile README.md LICENSE SHA256SUMS.txt crates/ docs/; \
	echo "== forbidden in clean source bundle =="; \
	printf '%s\n' .github/ .opencode/ .devcontainer/ AGENTS.md CLAUDE.md .gitattributes .gitignore; \
	echo "ok"

# Best-effort Android cross-compile for proxy-bridge when the NDK is installed.
ANDROID_NDK_HOME ?= $(ANDROID_SDK_ROOT)/ndk/26.1.10909125
ANDROID_NDK_BIN := $(ANDROID_NDK_HOME)/toolchains/llvm/prebuilt/linux-x86_64/bin

cross-compile:
	@if [ ! -x "$(ANDROID_NDK_BIN)/aarch64-linux-android21-clang" ] || [ ! -x "$(ANDROID_NDK_BIN)/x86_64-linux-android21-clang" ]; then \
		echo "Android NDK not found at $(ANDROID_NDK_HOME); skipping Android cross-compile"; \
	else \
		CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$(ANDROID_NDK_BIN)/aarch64-linux-android21-clang \
			cargo build -p proxy-bridge --target aarch64-linux-android; \
		CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER=$(ANDROID_NDK_BIN)/x86_64-linux-android21-clang \
			cargo build -p proxy-bridge --target x86_64-linux-android; \
	fi

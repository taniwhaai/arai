#!/bin/sh
# Arai installer — https://arai.taniwha.ai
# Usage: curl -sSf https://arai.taniwha.ai/install | sh
#
# Options (via environment variables):
#   ARAI_FULL=1         Install the full binary (with enrichment, ~32MB)
#   ARAI_VERSION=v0.1.0 Install a specific version
#   ARAI_INSTALL_DIR=   Override install directory (default: ~/.local/bin)

set -e

REPO="taniwhaai/arai"
BINARY_NAME="arai"

main() {
    detect_platform
    get_version
    select_binary
    download_binary
    verify_checksum
    stage_binary
    check_starts
    install_binary
    print_success
}

detect_platform() {
    OS="$(uname -s)"
    ARCH="$(uname -m)"

    case "$OS" in
        Linux)  PLATFORM_OS="linux" ;;
        Darwin) PLATFORM_OS="darwin" ;;
        MINGW*|MSYS*|CYGWIN*)
            PLATFORM_OS="windows"
            BINARY_NAME="arai.exe"
            ;;
        *)
            echo "Error: Unsupported operating system: $OS"
            exit 1
            ;;
    esac

    case "$ARCH" in
        x86_64|amd64)   PLATFORM_ARCH="x86_64" ;;
        aarch64|arm64)  PLATFORM_ARCH="aarch64" ;;
        *)
            echo "Error: Unsupported architecture: $ARCH"
            exit 1
            ;;
    esac

    PLATFORM="${PLATFORM_OS}-${PLATFORM_ARCH}"
    if [ "$PLATFORM" = "windows-aarch64" ]; then
        echo "Error: No native Windows ARM64 release is available."
        echo "Use the Windows x86_64 binary under emulation or build from source."
        exit 1
    fi
    echo "  Detected platform: ${PLATFORM}"
}

get_version() {
    if [ -n "$ARAI_VERSION" ]; then
        VERSION="$ARAI_VERSION"
    else
        echo "  Fetching latest version..."
        VERSION=$(curl -sSf "https://api.github.com/repos/${REPO}/releases/latest" \
            | grep '"tag_name"' \
            | head -1 \
            | sed 's/.*"tag_name": *"\([^"]*\)".*/\1/')

        if [ -z "$VERSION" ]; then
            echo "Error: Could not determine latest version."
            echo "Try setting ARAI_VERSION=v0.1.0 explicitly."
            exit 1
        fi
    fi

    echo "  Version: ${VERSION}"
}

select_binary() {
    if [ "${ARAI_FULL:-0}" = "1" ]; then
        VARIANT="arai-full"
        echo "  Variant: full (with enrichment)"
    else
        VARIANT="arai"
        echo "  Variant: lean"
    fi

    if [ "$PLATFORM_OS" = "windows" ]; then
        FILENAME="${VARIANT}-${PLATFORM}.exe"
    else
        FILENAME="${VARIANT}-${PLATFORM}"
    fi

    DOWNLOAD_URL="https://github.com/${REPO}/releases/download/${VERSION}/${FILENAME}"
}

download_binary() {
    TMPDIR=$(mktemp -d)
    TMPFILE="${TMPDIR}/${BINARY_NAME}"

    echo "  Downloading ${FILENAME}..."
    HTTP_CODE=$(curl -sL -w "%{http_code}" -o "$TMPFILE" "$DOWNLOAD_URL")

    if [ "$HTTP_CODE" != "200" ]; then
        echo "Error: Download failed (HTTP ${HTTP_CODE})"
        echo "URL: ${DOWNLOAD_URL}"
        echo ""
        echo "Available at: https://github.com/${REPO}/releases"
        rm -rf "$TMPDIR"
        exit 1
    fi

    chmod +x "$TMPFILE"
}

# Verify SHA-256 of the downloaded binary against checksums.txt published with
# the release.  Aborts if checksums.txt is missing, the file isn't listed, or
# the hash doesn't match.  Setting ARAI_SKIP_CHECKSUM=1 is supported as an
# escape hatch but should only be used during local development against
# unsigned dev builds.
verify_checksum() {
    if [ "${ARAI_SKIP_CHECKSUM:-0}" = "1" ]; then
        echo "  ⚠ Skipping checksum verification (ARAI_SKIP_CHECKSUM=1)"
        return
    fi

    CHECKSUMS_URL="https://github.com/${REPO}/releases/download/${VERSION}/checksums.txt"
    CHECKSUMS_FILE="${TMPDIR}/checksums.txt"

    echo "  Fetching checksums..."
    if ! curl -sSfL -o "$CHECKSUMS_FILE" "$CHECKSUMS_URL"; then
        echo "Error: could not fetch ${CHECKSUMS_URL}"
        echo "  This release is missing checksums.txt — refusing to install."
        echo "  Set ARAI_SKIP_CHECKSUM=1 to bypass (NOT recommended)."
        rm -rf "$TMPDIR"
        exit 1
    fi

    EXPECTED=$(grep "  ${FILENAME}\$" "$CHECKSUMS_FILE" | awk '{print $1}')
    if [ -z "$EXPECTED" ]; then
        echo "Error: ${FILENAME} not present in checksums.txt"
        rm -rf "$TMPDIR"
        exit 1
    fi

    if command -v sha256sum >/dev/null 2>&1; then
        ACTUAL=$(sha256sum "$TMPFILE" | awk '{print $1}')
    elif command -v shasum >/dev/null 2>&1; then
        ACTUAL=$(shasum -a 256 "$TMPFILE" | awk '{print $1}')
    else
        echo "Error: no sha256sum or shasum command available — cannot verify"
        rm -rf "$TMPDIR"
        exit 1
    fi

    if [ "$ACTUAL" != "$EXPECTED" ]; then
        echo "Error: checksum mismatch for ${FILENAME}"
        echo "  expected: ${EXPECTED}"
        echo "  actual:   ${ACTUAL}"
        rm -rf "$TMPDIR"
        exit 1
    fi
    echo "  ✓ Checksum verified (sha256: ${EXPECTED})"
}

# Move the download next to its destination. The temporary folder may not allow
# programs to run, and a rename within one folder replaces the old file at once.
stage_binary() {
    if [ -n "$ARAI_INSTALL_DIR" ]; then
        INSTALL_DIR="$ARAI_INSTALL_DIR"
    elif [ "$(id -u)" = "0" ]; then
        INSTALL_DIR="/usr/local/bin"
    else
        INSTALL_DIR="${HOME}/.local/bin"
    fi
    INSTALLED_PATH="${INSTALL_DIR}/${BINARY_NAME}"

    mkdir -p "$INSTALL_DIR"
    STAGE_DIR=$(mktemp -d "${INSTALL_DIR}/.arai-new.XXXXXX")
    trap 'rm -rf "$STAGE_DIR"' EXIT
    trap 'exit 1' HUP INT TERM
    mv "$TMPFILE" "${STAGE_DIR}/${BINARY_NAME}"
    rm -rf "$TMPDIR"
}

# Run the download once before it replaces a working program. A build that
# cannot start here (it needs a newer glibc, say) still passes its checksum, and
# installing it would leave every hook failing open, silently. `arai upgrade`
# makes the same check. Standard input is closed off because `curl | sh` feeds
# this script through it.
check_starts() {
    START_ERROR="${STAGE_DIR}/start-error"
    START_STATUS=0
    START_OUTPUT=$("${STAGE_DIR}/${BINARY_NAME}" --version 2>"$START_ERROR" </dev/null) || START_STATUS=$?
    case "${START_STATUS} ${START_OUTPUT}" in
        "0 arai "*)
            echo "  ✓ Starts on this system (${START_OUTPUT})"
            return
            ;;
    esac

    echo "Error: ${FILENAME} ${VERSION} does not start on this system, so it was not installed."
    REASON=$(grep -v '^[[:space:]]*$' "$START_ERROR" | head -1)
    if [ -z "$REASON" ]; then
        REASON="Running it with --version gave no version."
    fi
    echo "  ${REASON}"
    if [ "$PLATFORM_OS" = "linux" ] && [ "$START_STATUS" = "127" ]; then
        echo "  Arai's Linux builds need glibc, which Alpine Linux, for example, does not have."
    fi
    if [ -e "$INSTALLED_PATH" ]; then
        echo "  The existing ${INSTALLED_PATH} was not changed."
    fi
    echo ""
    if [ "${ARAI_FULL:-0}" = "1" ]; then
        echo "  The full build needs a newer system than the standard one."
        echo "  To install the standard build, run this again without ARAI_FULL=1."
    fi
    echo "  To try another release, set ARAI_VERSION. To build it here: cargo install arai"
    exit 1
}

install_binary() {
    # Older Windows installers wrote an extensionless arai. Git Bash resolves
    # that before arai.exe, so retain it outside PATH before installing the new
    # filename. Keep the previous file (including custom wrappers) recoverable.
    LEGACY_ARAI=""
    if [ "$PLATFORM_OS" = "windows" ]; then
        # MSYS `test -e arai` also finds arai.exe. Enumerate actual names to
        # avoid backing up the new executable again on every reinstall.
        for INSTALLED_FILE in "${INSTALL_DIR}"/arai*; do
            if [ "${INSTALLED_FILE##*/}" = "arai" ]; then
                LEGACY_ARAI="$INSTALLED_FILE"
            fi
        done
    fi
    if [ -n "$LEGACY_ARAI" ]; then
        if [ -d "$LEGACY_ARAI" ]; then
            echo "Error: $LEGACY_ARAI is a directory; refusing to move it."
            exit 1
        fi
        PREVIOUS_DIR=$(mktemp -d "${INSTALL_DIR}/.arai-previous.XXXXXX")
        mv "$LEGACY_ARAI" "${PREVIOUS_DIR}/arai"
        echo "  Previous extensionless arai retained at ${PREVIOUS_DIR}/arai"
    fi
    mv "${STAGE_DIR}/${BINARY_NAME}" "$INSTALLED_PATH"
}

print_success() {
    echo ""
    echo "  ✓ Arai installed to ${INSTALLED_PATH}"
    echo ""

    # Check if install dir is in PATH
    case ":$PATH:" in
        *":${INSTALL_DIR}:"*) ;;
        *)
            echo "  ⚠ ${INSTALL_DIR} is not in your PATH."
            echo "  Add it with:"
            echo ""
            echo "    export PATH=\"${INSTALL_DIR}:\$PATH\""
            echo ""
            echo "  Or add that line to your ~/.bashrc or ~/.zshrc"
            echo ""
            ;;
    esac

    echo "  Get started:"
    echo ""
    echo "    cd your-project"
    echo "    arai init"
    echo ""
}

main

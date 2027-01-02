#!/usr/bin/env node
"use strict";

const { execFileSync, spawnSync } = require("child_process");
const fs = require("fs");
const path = require("path");
const os = require("os");

const REPO = "taniwhaai/arai";

function main() {
  const platform = detectPlatform();
  const version = getVersion();
  const binaryName = getBinaryDownloadName(platform);
  const url = `https://github.com/${REPO}/releases/download/v${version}/${binaryName}`;
  const checksumsUrl = `https://github.com/${REPO}/releases/download/v${version}/checksums.txt`;
  const binDir = path.join(__dirname, "bin");

  console.log(`  Downloading arai v${version} for ${platform}...`);

  // Work in a folder beside the destination, so that a failed install leaves an
  // existing program alone. bin/arai remains the npm launcher.
  fs.mkdirSync(binDir, { recursive: true });
  const staging = fs.mkdtempSync(path.join(binDir, ".arai-new-"));
  try {
    const staged = path.join(staging, getLocalBinaryName());
    download(url, staged, version);
    verifyChecksum(staged, path.join(staging, "checksums.txt"), checksumsUrl, binaryName);
    if (process.platform !== "win32") {
      fs.chmodSync(staged, 0o755);
    }
    checkStarts(staged, version);
    fs.renameSync(staged, path.join(binDir, getLocalBinaryName()));
  } finally {
    fs.rmSync(staging, { recursive: true, force: true });
  }

  console.log(`  \u2713 arai v${version} installed`);
}

function download(url, file, version) {
  try {
    execFileSync("curl", ["-sL", "--fail", "-o", file, url], { stdio: "pipe" });
  } catch (e) {
    throw new Error(
      `Failed to download from ${url}\n` +
        `  You can install manually: https://github.com/${REPO}/releases`
    );
  }

  // Verify file was actually downloaded
  const size = fs.statSync(file).size;
  if (size < 10000) {
    throw new Error(
      `Downloaded file is too small (${size} bytes).\n` +
        `  Check that release v${version} exists at:\n` +
        `  https://github.com/${REPO}/releases`
    );
  }
}

// Verify SHA-256 against checksums.txt published with the release.
// ARAI_SKIP_CHECKSUM=1 escape hatch matches install.sh; intended only for
// local dev against unsigned builds.
function verifyChecksum(file, checksumsPath, checksumsUrl, binaryName) {
  if (process.env.ARAI_SKIP_CHECKSUM === "1") {
    console.warn("  \u26a0 Skipping checksum verification (ARAI_SKIP_CHECKSUM=1)");
    return;
  }

  try {
    execFileSync("curl", ["-sL", "--fail", "-o", checksumsPath, checksumsUrl], {
      stdio: "pipe",
    });
  } catch (e) {
    throw new Error(
      `Failed to fetch checksums.txt from ${checksumsUrl}\n` +
        "  This release is missing checksums.txt \u2014 refusing to install.\n" +
        "  Set ARAI_SKIP_CHECKSUM=1 to bypass (NOT recommended)."
    );
  }

  const expected = parseChecksum(fs.readFileSync(checksumsPath, "utf8"), binaryName);
  if (!expected) {
    throw new Error(`${binaryName} not present in checksums.txt`);
  }

  const crypto = require("crypto");
  const actual = crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex");
  if (actual !== expected) {
    throw new Error(
      `Checksum mismatch for ${binaryName}\n` +
        `    expected: ${expected}\n` +
        `    actual:   ${actual}`
    );
  }
  console.log(`  \u2713 Checksum verified`);
}

// Run the download once before it replaces a working program. A build that
// cannot start here (it needs a newer glibc, say) still passes its checksum, and
// installing it would leave every hook failing open, silently. Failing here
// makes npm put the previous version back. `arai upgrade` and install.sh make
// the same check.
function checkStarts(file, version) {
  const result = spawnSync(file, ["--version"], {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    windowsHide: true,
  });
  // A clean exit is not enough: on Unix, a file that is not a program is handed
  // to the shell, which can run it as an empty script and report success.
  if (!result.error && result.status === 0 && /\d+\.\d+/.test(result.stdout)) {
    return;
  }
  const reason = result.error
    ? result.error.message
    : result.stderr.split(/\r?\n/).find((line) => line.trim()) ||
      "Running it with --version gave no version.";
  // The file is there, so ENOENT means that its system loader is not.
  const glibc = process.platform === "linux" && result.error?.code === "ENOENT"
    ? "  Arai's Linux builds need glibc, which Alpine Linux, for example, does not have.\n"
    : "";
  throw new Error(
    `arai v${version} does not start on this system, so it was not installed.\n` +
      `  ${reason.trim()}\n` +
      glibc +
      "  To try another release: npm install -g @taniwhaai/arai@<version>\n" +
      "  To build it here instead: cargo install arai"
  );
}

// Parse a `sha256sum` output line for the given filename.  Format is
// `<64hex>  <filename>` per GNU coreutils.  Returns the hex digest or null.
function parseChecksum(content, filename) {
  for (const line of content.split(/\r?\n/)) {
    const match = line.match(/^([a-f0-9]{64})\s+(.+)$/i);
    if (match && match[2].trim() === filename) {
      return match[1].toLowerCase();
    }
  }
  return null;
}

function detectPlatform(platform = os.platform(), arch = os.arch()) {
  if (platform === "win32" && arch === "arm64") {
    throw new Error(
      "Windows ARM64 native binaries are not available. Use x64 Node.js under Windows x64 emulation, or build Arai from source with Cargo."
    );
  }

  let osName;
  switch (platform) {
    case "linux":
      osName = "linux";
      break;
    case "darwin":
      osName = "darwin";
      break;
    case "win32":
      osName = "windows";
      break;
    default:
      throw new Error(`Unsupported platform: ${platform}`);
  }

  let archName;
  switch (arch) {
    case "x64":
      archName = "x86_64";
      break;
    case "arm64":
      archName = "aarch64";
      break;
    default:
      throw new Error(`Unsupported architecture: ${arch}`);
  }

  return `${osName}-${archName}`;
}

function getBinaryDownloadName(platform) {
  if (platform.startsWith("windows")) {
    return `arai-${platform}.exe`;
  }
  return `arai-${platform}`;
}

function getLocalBinaryName() {
  return process.platform === "win32" ? "arai-native.exe" : "arai-native";
}

function getVersion() {
  const pkg = JSON.parse(
    fs.readFileSync(path.join(__dirname, "package.json"), "utf8")
  );
  return pkg.version;
}

if (require.main === module) {
  try {
    main();
  } catch (error) {
    console.error(`  ${error.message}`);
    process.exitCode = 1;
  }
}

module.exports = { detectPlatform, getBinaryDownloadName, parseChecksum };

#!/usr/bin/env bash
#
# Notarize the macOS .dmg of a drafted release, staple the ticket to it, put it back,
# and rebuild the checksums over what is actually published.
#
# For the manual notarization route: CI signs the bundle but has no notary credentials,
# so the .dmg in the draft release is signed and un-notarized. This finishes the job
# from a Mac that holds the credentials in a keychain profile.
#
#   xcrun notarytool store-credentials "NGINTIP" \
#     --apple-id <apple-id> --team-id <team-id> --password <app-specific-password>
#
# Usage:
#   scripts/notarize-release.sh v0.4.0 [keychain-profile]
#
# The order below is the whole point. Stapling REWRITES the .dmg, so a checksum taken
# before it is a checksum of a file nobody will ever download. SHA256SUMS.txt is
# therefore rebuilt from the stapled file, last.

set -euo pipefail

TAG="${1:?usage: notarize-release.sh <tag> [keychain-profile]}"
PROFILE="${2:-NGINTIP}"

command -v gh >/dev/null || { echo "need the gh CLI" >&2; exit 1; }
command -v xcrun >/dev/null || { echo "need Xcode command line tools" >&2; exit 1; }
[ "$(uname)" = "Darwin" ] || { echo "notarization only runs on macOS" >&2; exit 1; }

# Resolved before leaving the checkout: gh works out the repository from the git
# remote, and every command below runs from a temp directory that has no remote.
REPO="$(gh repo view --json nameWithOwner -q .nameWithOwner)"

WORK="$(mktemp -d "${TMPDIR:-/tmp}/ngintip-notarize.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
cd "$WORK"

echo "==> Downloading the assets of $TAG"
# Draft releases are reachable by tag to anyone who can see the repository.
gh release download "$TAG" --repo "$REPO" --pattern '*.dmg' --dir . --clobber
DMG="$(ls -1 ./*.dmg 2>/dev/null | head -1)"
[ -n "${DMG:-}" ] || { echo "no .dmg in release $TAG" >&2; exit 1; }
echo "    $(basename "$DMG")"
# The CLI, from 0.6.0 on. Older tags have none and that is not an error.
gh release download "$TAG" --repo "$REPO" --pattern 'ngintip-*-macos-universal.zip' \
  --dir . --clobber 2>/dev/null || true
CLI_ZIP="$(ls -1 ./ngintip-*-macos-universal.zip 2>/dev/null | head -1)"
[ -z "${CLI_ZIP:-}" ] || echo "    $(basename "$CLI_ZIP")"

echo "==> Checking it is signed before asking Apple to vouch for it"
# Notarization of an unsigned bundle fails deep inside Apple's service with a report
# that has to be fetched separately. Catching it here costs a second.
codesign -dv --verbose=2 "$DMG" 2>&1 | grep -E 'Authority|TeamIdentifier' || {
  echo "that .dmg is not signed; notarizing it would fail" >&2
  exit 1
}

echo "==> Submitting to Apple (this waits, and can take several minutes)"
if ! xcrun notarytool submit "$DMG" --keychain-profile "$PROFILE" --wait; then
  echo >&2
  echo "Rejected. The reason is in the log, not in the line above:" >&2
  echo "  xcrun notarytool history --keychain-profile \"$PROFILE\"" >&2
  echo "  xcrun notarytool log <submission-id> --keychain-profile \"$PROFILE\"" >&2
  exit 1
fi

echo "==> Stapling the ticket (this rewrites the .dmg)"
xcrun stapler staple "$DMG"
xcrun stapler validate "$DMG"

echo "==> What Gatekeeper will say about it"
MOUNT="$(mktemp -d "$WORK/mnt.XXXXXX")"
hdiutil attach "$DMG" -nobrowse -quiet -mountpoint "$MOUNT"
APP="$(ls -1d "$MOUNT"/*.app | head -1)"
# "source=Notarized Developer ID" is the line that means a user sees no warning at all.
spctl -a -vvv -t install "$APP" 2>&1 || true
hdiutil detach "$MOUNT" -quiet
# Detaching leaves the empty directory, and the checksums below are built from this very
# directory, so it has to go rather than merely be unmounted.
rmdir "$MOUNT" 2>/dev/null || true

# The CLI is a bare Mach-O executable inside a zip, and the difference from the .dmg
# matters: `stapler` attaches a ticket to a bundle, a disk image or an installer package,
# and there is nowhere on an executable to put one. So this one is notarized and NOT
# stapled, which means Gatekeeper asks Apple the first time it runs. Online it is silent;
# offline, the very first run of a freshly downloaded copy is refused. Shipping it
# un-notarized instead would mean telling people to run `xattr -d`, which teaches the one
# habit a tool like this should not be teaching.
#
# Nothing rewrites the zip, so its checksum is the same before and after and it does not
# need re-uploading.
if [ -n "${CLI_ZIP:-}" ]; then
  echo "==> Submitting the CLI (notarized, not stapled: see the note in this script)"
  # Unpacked before it is checked. `codesign` reads Mach-O binaries and bundles, and a
  # .zip is neither, so handing it the archive answered "code object is not signed at
  # all" every single time. On 0.6.0 that skipped a CLI which was correctly signed with
  # a Developer ID, hardened runtime and a timestamp, and reported it as unsigned: a
  # check that cannot pass is worse than no check, because it reads like an answer.
  CLI_DIR="$(mktemp -d "$WORK/cli.XXXXXX")"
  ditto -x -k "$CLI_ZIP" "$CLI_DIR"
  CLI_BIN="$(find "$CLI_DIR" -type f -perm -u+x | head -1)"
  if [ -z "$CLI_BIN" ] || ! codesign -dv --verbose=2 "$CLI_BIN" 2>&1 | grep -E 'Authority|TeamIdentifier'; then
    echo "    that CLI is not signed; skipping it rather than failing the .dmg" >&2
    CLI_ZIP=""
  fi
  rm -rf "$CLI_DIR"
fi
if [ -n "${CLI_ZIP:-}" ]; then
  if ! xcrun notarytool submit "$CLI_ZIP" --keychain-profile "$PROFILE" --wait; then
    echo "    CLI notarization was rejected; the .dmg above is still fine." >&2
    echo "    xcrun notarytool log <submission-id> --keychain-profile \"$PROFILE\"" >&2
    exit 1
  fi
fi

echo "==> Putting the stapled .dmg back and rebuilding the checksums"
gh release upload "$TAG" "$DMG" --repo "$REPO" --clobber

# Every other asset is downloaded only so the checksum file covers the whole release,
# not just the file that changed.
gh release download "$TAG" --repo "$REPO" --dir . --clobber --pattern '*' || true
rm -f SHA256SUMS.txt
# Everything that is left, rather than a list of extensions: 0.6.0 added a CLI binary and
# a zip, and a list would have quietly left both out of the file people verify against.
# SHA256SUMS.txt is removed first, so this is exactly the published assets.
#
# Regular files only, and sorted so the file reads the same every time. A plain `*` swept
# in the mount point from the Gatekeeper check above and `shasum` exited 1 on a directory,
# after Apple had already accepted the build: the stapled .dmg never went back up and the
# checksums were never rebuilt. Nothing was corrupted, because the failure came before
# either upload, but the whole notarization had to be run again.
#
# It excludes itself, which `rm -f` above does not achieve: the shell creates the file
# for the redirect BEFORE `find` runs, so the first fixed version listed SHA256SUMS.txt
# with e3b0c442..., the hash of nothing at all. The old glob did not have that problem
# because `*` is expanded before the redirect, which is exactly the kind of difference
# that is invisible until it is in a published file.
find . -maxdepth 1 -type f ! -name SHA256SUMS.txt -print0 | sort -z | xargs -0 shasum -a 256 | sed 's|\./||' > SHA256SUMS.txt
cat SHA256SUMS.txt
gh release upload "$TAG" SHA256SUMS.txt --repo "$REPO" --clobber

echo
echo "Done. $TAG is notarized, stapled and its checksums match what is published."
echo "It is still a DRAFT: publishing is what tells every running copy there is an update."

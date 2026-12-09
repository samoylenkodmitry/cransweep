#!/usr/bin/env bash
# Makes the Cransweep download: the app inside a disk image that shows the Applications folder.
#
# Usage: scripts/release-app.sh [--ad-hoc]
#   --ad-hoc  signs with an ad-hoc signature and skips Apple's check. This is the build of a CI run
#             that has no signing secrets. macOS then refuses the app on other Macs until the
#             quarantine flag is removed.
#
# Without --ad-hoc the app and the disk image are signed with CRANSWEEP_SIGN_IDENTITY, notarized by
# Apple and stapled. Notarization takes the App Store Connect API key from CRANSWEEP_ASC_KEY (the
# .p8 file), CRANSWEEP_ASC_KEY_ID and CRANSWEEP_ASC_ISSUER_ID.
#
# CRANSWEEP_VERSION sets the version. It defaults to the version in Cargo.toml.
#
# Output: target/release/cransweep-<version>.dmg
set -euo pipefail
cd "$(dirname "$0")/.."

mode=notarize
case "${1:-}" in
  --ad-hoc) mode=ad-hoc ;;
  '') ;;
  *) echo "Unknown argument: $1" >&2; exit 1 ;;
esac

version="${CRANSWEEP_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
export CRANSWEEP_VERSION="$version"

if [[ "$mode" == ad-hoc ]]; then
  CRANSWEEP_SIGN_IDENTITY=- scripts/bundle-macos.sh
else
  : "${CRANSWEEP_SIGN_IDENTITY:?Missing CRANSWEEP_SIGN_IDENTITY}"
  notary_auth=(--key "${CRANSWEEP_ASC_KEY:?}" --key-id "${CRANSWEEP_ASC_KEY_ID:?}" --issuer "${CRANSWEEP_ASC_ISSUER_ID:?}")
  scripts/bundle-macos.sh
fi

app="target/Cransweep.app"
work="target/release/dmg"
dmg="target/release/cransweep-${version}.dmg"

# Apple checks the app first, so a copy taken out of the disk image also opens offline
if [[ "$mode" == notarize ]]; then
  zip="target/release/cransweep-notarize.zip"
  ditto -c -k --keepParent "$app" "$zip"
  xcrun notarytool submit "$zip" "${notary_auth[@]}" --wait
  xcrun stapler staple "$app"
fi

rm -rf "$work" "$dmg"
mkdir -p "$work"
ditto "$app" "$work/Cransweep.app"
ln -s /Applications "$work/Applications"
hdiutil create -volname Cransweep -srcfolder "$work" -fs HFS+ -format UDZO -quiet "$dmg"

if [[ "$mode" == notarize ]]; then
  codesign --sign "$CRANSWEEP_SIGN_IDENTITY" --timestamp "$dmg"
  xcrun notarytool submit "$dmg" "${notary_auth[@]}" --wait
  xcrun stapler staple "$dmg"
  spctl --assess --type open --context context:primary-signature -vv "$dmg"
fi
echo "built $dmg"

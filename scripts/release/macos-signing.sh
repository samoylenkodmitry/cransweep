#!/usr/bin/env bash
# Puts the Developer ID identity from the CI secrets into a keychain of its own for one run
# (prepare) and removes it after the run (cleanup). scripts/bundle-macos.sh signs with the identity
# that prepare writes to CRANSWEEP_SIGN_IDENTITY.
set -euo pipefail

prepare() {
  : "${P12_BASE64:?Missing CRANSWEEP_MACOS_DEVID_P12_BASE64}"
  : "${P12_PASSWORD:?Missing CRANSWEEP_MACOS_DEVID_P12_PASSWORD}"
  : "${RUNNER_TEMP:?Missing RUNNER_TEMP}"
  : "${GITHUB_ENV:?Missing GITHUB_ENV}"
  umask 077
  CRANSWEEP_SIGN_STATE=$(mktemp -d "$RUNNER_TEMP/cransweep-developer-id.XXXXXX")
  CRANSWEEP_SIGN_KEYCHAIN="$CRANSWEEP_SIGN_STATE/signing.keychain-db"
  CRANSWEEP_SIGN_KEYCHAIN_PASS=$(openssl rand -base64 32)
  export CRANSWEEP_SIGN_KEYCHAIN_PASS
  echo "::add-mask::$CRANSWEEP_SIGN_KEYCHAIN_PASS"
  printf 'CRANSWEEP_SIGN_STATE=%s\nCRANSWEEP_SIGN_KEYCHAIN=%s\n' \
    "$CRANSWEEP_SIGN_STATE" "$CRANSWEEP_SIGN_KEYCHAIN" >> "$GITHUB_ENV"
  trap 'rm -f "$CRANSWEEP_SIGN_STATE"/*.p12 "$CRANSWEEP_SIGN_STATE"/*.pem' EXIT
  printf '%s' "$P12_BASE64" | base64 -d > "$CRANSWEEP_SIGN_STATE/input.p12"

  # Import only the identity from the secret. Bundled CA certificates must not
  # shadow the runner's system trust anchors or Apple's current intermediate.
  # Older Keychain exports use RC2, which OpenSSL 3 reads via its legacy provider.
  local read_options=(-passin env:P12_PASSWORD)
  local pkcs12_help
  pkcs12_help=$(openssl pkcs12 -help 2>&1 || true)
  if [[ "$pkcs12_help" == *"-legacy"* ]]; then
    read_options+=(-legacy)
  fi
  openssl pkcs12 -in "$CRANSWEEP_SIGN_STATE/input.p12" "${read_options[@]}" \
    -clcerts -nokeys -out "$CRANSWEEP_SIGN_STATE/leaf.pem"
  test "$(grep -c 'BEGIN CERTIFICATE' "$CRANSWEEP_SIGN_STATE/leaf.pem")" = 1
  openssl pkcs12 -in "$CRANSWEEP_SIGN_STATE/input.p12" "${read_options[@]}" \
    -nocerts -out "$CRANSWEEP_SIGN_STATE/key.pem" -passout env:CRANSWEEP_SIGN_KEYCHAIN_PASS
  openssl pkcs12 -export -in "$CRANSWEEP_SIGN_STATE/leaf.pem" \
    -inkey "$CRANSWEEP_SIGN_STATE/key.pem" -passin env:CRANSWEEP_SIGN_KEYCHAIN_PASS \
    -out "$CRANSWEEP_SIGN_STATE/identity.p12" -passout env:CRANSWEEP_SIGN_KEYCHAIN_PASS

  security create-keychain -p "$CRANSWEEP_SIGN_KEYCHAIN_PASS" "$CRANSWEEP_SIGN_KEYCHAIN"
  security set-keychain-settings -ut 21600 "$CRANSWEEP_SIGN_KEYCHAIN"
  security unlock-keychain -p "$CRANSWEEP_SIGN_KEYCHAIN_PASS" "$CRANSWEEP_SIGN_KEYCHAIN"
  local keep=("$CRANSWEEP_SIGN_KEYCHAIN")
  while IFS= read -r existing; do
    [ -n "$existing" ] && keep+=("$existing")
  done < <(security list-keychains -d user | sed 's/^[[:space:]]*"//;s/"$//')
  security list-keychains -d user -s "${keep[@]}"

  local intermediate="$CRANSWEEP_SIGN_STATE/DeveloperIDG2CA.cer"
  curl --proto '=https' --tlsv1.2 --retry 5 --retry-connrefused \
    --location --silent --show-error --fail --output "$intermediate" \
    https://www.apple.com/certificateauthority/DeveloperIDG2CA.cer
  local expected=f16cd3c54c7f83cea4bf1a3e6a0819c8aaa8e4a1528fd144715f350643d2df3a
  test "$(shasum -a 256 "$intermediate" | cut -d' ' -f1)" = "$expected"
  security add-certificates -k "$CRANSWEEP_SIGN_KEYCHAIN" "$intermediate"
  security import "$CRANSWEEP_SIGN_STATE/identity.p12" -k "$CRANSWEEP_SIGN_KEYCHAIN" \
    -P "$CRANSWEEP_SIGN_KEYCHAIN_PASS" -T /usr/bin/codesign -f pkcs12
  security set-key-partition-list -S apple-tool:,apple:,codesign: \
    -s -k "$CRANSWEEP_SIGN_KEYCHAIN_PASS" "$CRANSWEEP_SIGN_KEYCHAIN" >/dev/null
  security find-certificate -a -Z -c 'Developer ID Certification Authority' "$CRANSWEEP_SIGN_KEYCHAIN" \
    | grep -E 'SHA-256 hash:|"labl"'

  # A codeSign-only evaluation can fetch a missing issuer and conceal a broken
  # local chain. Check local certificates, then actually exercise the private key.
  security verify-cert -L -p basic -c "$CRANSWEEP_SIGN_STATE/leaf.pem" -k "$CRANSWEEP_SIGN_KEYCHAIN"
  local identity
  identity=$(openssl x509 -in "$CRANSWEEP_SIGN_STATE/leaf.pem" -noout -fingerprint -sha1 | cut -d= -f2 | tr -d ':')
  security find-identity -v -p codesigning "$CRANSWEEP_SIGN_KEYCHAIN" \
    | grep -F "$identity" | grep -F 'Developer ID Application:'
  cp /usr/bin/true "$CRANSWEEP_SIGN_STATE/signing-probe"
  codesign --force --options runtime --timestamp --keychain "$CRANSWEEP_SIGN_KEYCHAIN" \
    --sign "$identity" "$CRANSWEEP_SIGN_STATE/signing-probe"
  codesign --verify --strict "$CRANSWEEP_SIGN_STATE/signing-probe"
  printf 'CRANSWEEP_SIGN_IDENTITY=%s\n' "$identity" >> "$GITHUB_ENV"
}

cleanup() {
  [ -n "${CRANSWEEP_SIGN_STATE:-}" ] || return 0
  case "$CRANSWEEP_SIGN_STATE" in
    "${RUNNER_TEMP:?}"/cransweep-developer-id.*) ;;
    *) echo 'Refusing to clean an unexpected signing directory' >&2; return 1 ;;
  esac
  local result=0
  if [ -f "${CRANSWEEP_SIGN_KEYCHAIN:-}" ]; then
    local keep=()
    while IFS= read -r existing; do
      [ "$existing" = "$CRANSWEEP_SIGN_KEYCHAIN" ] || keep+=("$existing")
    done < <(security list-keychains -d user | sed 's/^[[:space:]]*"//;s/"$//')
    if [ "${#keep[@]}" -gt 0 ]; then
      security list-keychains -d user -s "${keep[@]}" || result=1
    else
      security list-keychains -d user -s || result=1
    fi
    security delete-keychain "$CRANSWEEP_SIGN_KEYCHAIN" || result=1
  fi
  rm -rf "$CRANSWEEP_SIGN_STATE"
  return "$result"
}

case "${1:-}" in
  prepare) prepare ;;
  cleanup) cleanup ;;
  *) echo 'Usage: macos-signing.sh prepare|cleanup' >&2; exit 2 ;;
esac

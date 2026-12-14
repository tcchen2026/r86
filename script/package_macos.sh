#!/bin/bash
# Package the app built by build_macos.sh. Only --release contacts Apple.
set -euo pipefail
apple=$(cd "$(dirname "$0")/../apple" && pwd)
out="$apple/build"
app="$out/r86.app"
case ${1-} in
    '')
        dmg="$out/r86.dmg"
        signing=(--sign - --timestamp=none)
        ;;
    --release)
        : "${MACOS_DEVELOPER_ID_P12:?}" "${MACOS_DEVELOPER_ID_PASSWORD:?}"
        : "${ASC_KEY_ID:?}" "${ASC_ISSUER_ID:?}" "${ASC_KEY_P8:?}"
        dmg="$out/r86-macOS-arm64.dmg"
        temp=$(mktemp -d "${RUNNER_TEMP:?}/r86-sign.XXXXXX")
        keychain="$temp/signing.keychain-db"
        cleanup() {
            security delete-keychain "$keychain" >/dev/null 2>&1 || true
            rm -rf "$temp"
        }
        trap cleanup EXIT
        printf '%s' "$MACOS_DEVELOPER_ID_P12" | base64 --decode > "$temp/cert.p12"
        printf '%s\n' "$ASC_KEY_P8" > "$temp/AuthKey.p8"
        unset MACOS_DEVELOPER_ID_P12 ASC_KEY_P8
        password=$(openssl rand -hex 24)
        previous=$(security list-keychains -d user)
        security create-keychain -p "$password" "$keychain"
        security unlock-keychain -p "$password" "$keychain"
        security import "$temp/cert.p12" -k "$keychain" -P "$MACOS_DEVELOPER_ID_PASSWORD" -T /usr/bin/codesign
        unset MACOS_DEVELOPER_ID_PASSWORD
        rm "$temp/cert.p12"
        security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" >/dev/null
        identity=$(security find-identity -v -p codesigning "$keychain" | awk '/"Developer ID Application: / {print $2}')
        if [[ ! $identity =~ ^[[:xdigit:]]{40}$ ]]; then
            echo "Expected one valid Developer ID Application identity in the P12." >&2
            exit 1
        fi
        # codesign uses the user search list for the certificate chain. Keep
        # existing paths intact. delete-keychain removes our entry on exit.
        search=("$keychain")
        while IFS='"' read -r _ path _; do
            if [[ -n $path ]]; then search+=("$path"); fi
        done <<< "$previous"
        security list-keychains -d user -s "${search[@]}"
        if ! security find-identity -v -p codesigning | grep -F " $identity " >/dev/null; then
            echo "The imported Developer ID is missing from the user keychain search list." >&2
            exit 1
        fi
        signing=(--sign "$identity" --timestamp)
        ;;
    *) echo "usage: $0 [--release]" >&2; exit 2 ;;
esac

[[ $(lipo -archs "$app/Contents/MacOS/r86") == arm64 ]]
codesign --force "${signing[@]}" --options runtime --entitlements "$apple/r86/r86.entitlements" "$app"
codesign --verify --strict --verbose=2 "$app"

rm -rf "$out/dmg" "$dmg"
mkdir "$out/dmg"
ditto "$app" "$out/dmg/r86.app"
ln -s /Applications "$out/dmg/Applications"
hdiutil create -quiet -volname r86 -srcfolder "$out/dmg" -format UDZO "$dmg"
rm -rf "$out/dmg"

if [[ ${1-} == --release ]]; then
    codesign "${signing[@]}" --identifier io.github.tcchen2026.r86.dmg "$dmg"
    codesign --verify --strict "$dmg"
    auth=(--key "$temp/AuthKey.p8" --key-id "$ASC_KEY_ID" --issuer "$ASC_ISSUER_ID")
    result="$temp/submission.json"
    if ! xcrun notarytool submit "$dmg" "${auth[@]}" --wait --timeout 45m --output-format json > "$result" ||
        [[ $(plutil -extract status raw -o - "$result") != Accepted ]]; then
        cat "$result" >&2
        if id=$(plutil -extract id raw -o - "$result" 2>/dev/null); then
            xcrun notarytool log "$id" "${auth[@]}" >&2 || true
        fi
        exit 1
    fi
    cat "$result"
    xcrun stapler staple "$dmg"
    xcrun stapler validate "$dmg"
    spctl --assess --type open --context context:primary-signature --verbose=2 "$dmg"
fi
echo "$app"
echo "$dmg"

#!/bin/sh
# Builds the desktop app, dist/Kulube.app, and a zip of it: the app with the engine inside it (the kulube program in
# Contents/MacOS, where the app finds it beside itself; the agent and the kernel, which are Linux's, in
# Contents/Resources, where kulube finds them), its icon and the licenses. Publishes nothing.
#
#   scripts/desktop.sh
#
#   KULUBE_SIGN_IDENTITY   codesign identity (default "-", ad hoc: the app then opens only on the Mac that built it;
#                          Gatekeeper stops it anywhere else)
#   KULUBE_NOTARY_PROFILE  a notarytool keychain profile; with a Developer ID identity the app is notarized and the
#                          ticket stapled to it, so that it opens on other Macs
#   KULUBE_BUNDLE_ID       the bundle identifier (default io.github.esmworks.kulube); macOS keeps an app's settings and
#                          permissions under it, so it should not change once the app is released
#   KULUBE_KERNEL_IMAGE    the kernel to ship (default kernel/Image, which kernel/make.sh writes)
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' apps/desktop/Cargo.toml | head -1)
identity=${KULUBE_SIGN_IDENTITY:--}
bundle_id=${KULUBE_BUNDLE_ID:-io.github.esmworks.kulube}
kernel=${KULUBE_KERNEL_IMAGE:-$root/kernel/Image}
agent=aarch64-unknown-linux-musl
app=$root/dist/Kulube.app
zip=$root/dist/Kulube-$version-macos-arm64.zip

[ "$(uname -s)-$(uname -m)" = Darwin-arm64 ] || { echo "the app is built on an Apple silicon Mac" >&2; exit 1; }
[ -f "$kernel" ] || { echo "no kernel at $kernel; build it with kernel/make.sh" >&2; exit 1; }

# One build at a time: each takes the machine's cores.
cargo build --release --locked -p kulube
cargo build --release --locked -p kulube-agent --target "$agent"
(cd apps/desktop && cargo build --release --locked)

rm -rf "$app" "$zip" "$zip.sha256"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources/licenses"
cp apps/desktop/target/release/kulube-desktop "$app/Contents/MacOS/kulube-desktop"
cp target/release/kulube "$app/Contents/MacOS/kulube"
cp "target/$agent/release/kulube-agent" "$app/Contents/Resources/kulube-agent"
cp "$kernel" "$app/Contents/Resources/kulube-kernel"
cp kernel/config "$app/Contents/Resources/kulube-kernel.config"
cp apps/desktop/assets/Kulube.icns "$app/Contents/Resources/Kulube.icns"
cp LICENSE NOTICE "$app/Contents/Resources/"
python3 scripts/licenses.py "$app/Contents/Resources/THIRD_PARTY_LICENSES" \
    aarch64-apple-darwin "$agent" --in apps/desktop aarch64-apple-darwin
# The interface toolkit embeds fonts and other assets whose licenses are kept beside them, not in its crates' folders.
theme=$(cd apps/desktop && cargo metadata --format-version 1 --filter-platform aarch64-apple-darwin | python3 -c '
import json, pathlib, sys
packages = json.load(sys.stdin)["packages"]
print(next(pathlib.Path(p["manifest_path"]).parent for p in packages if p["name"] == "rune-theme-opencode"))')
cp "$theme/assets/fonts/Inter-LICENSE.txt" "$theme/assets/fonts/IBMPlexMono-LICENSE.txt" "$app/Contents/Resources/licenses/"
cp "$theme/../../THIRD_PARTY_NOTICES.md" "$app/Contents/Resources/licenses/rune-THIRD_PARTY_NOTICES.md"
chmod 755 "$app/Contents/MacOS/kulube-desktop" "$app/Contents/MacOS/kulube" "$app/Contents/Resources/kulube-agent"

# The newest Virtualization calls the engine makes (VZVirtualMachine.networkDevices, VZGenericPlatformConfiguration)
# are macOS 12's, as the SDK's headers say.
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>Kulube</string>
	<key>CFBundleExecutable</key>
	<string>kulube-desktop</string>
	<key>CFBundleIconFile</key>
	<string>Kulube</string>
	<key>CFBundleIdentifier</key>
	<string>$bundle_id</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>Kulube</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$version</string>
	<key>CFBundleVersion</key>
	<string>$version</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.developer-tools</string>
	<key>LSMinimumSystemVersion</key>
	<string>12.0</string>
	<key>NSHighResolutionCapable</key>
	<true/>
</dict>
</plist>
EOF
plutil -lint "$app/Contents/Info.plist" >/dev/null

# The engine is signed first, with its entitlement; the app is signed over it without --deep, which would sign the
# engine again without it.
xattr -cr "$app"
sign() {
    if [ "$identity" = "-" ]; then
        codesign -s - -f --options runtime "$@"
    else
        codesign -s "$identity" -f --options runtime --timestamp "$@"
    fi
}
sign --entitlements apps/kulube/sign/kulube.entitlements "$app/Contents/MacOS/kulube"
sign "$app"
codesign --verify --deep --strict "$app"
codesign -d --entitlements - "$app/Contents/MacOS/kulube" 2>/dev/null | grep -q com.apple.security.virtualization

ditto -c -k --keepParent "$app" "$zip"
if [ "$identity" != "-" ] && [ -n "${KULUBE_NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$zip" --keychain-profile "$KULUBE_NOTARY_PROFILE" --wait
    xcrun stapler staple "$app"
    # The ticket is in the app now; the zip that was sent has none.
    rm -f "$zip"
    ditto -c -k --keepParent "$app" "$zip"
elif [ "$identity" != "-" ]; then
    echo "not notarized: set KULUBE_NOTARY_PROFILE for an app that opens on other Macs" >&2
else
    echo "signed ad hoc: the app opens only on this Mac" >&2
fi
(cd "$root/dist" && shasum -a 256 "$(basename "$zip")" > "$(basename "$zip").sha256")
cat "$zip.sha256"

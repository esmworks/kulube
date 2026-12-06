#!/bin/sh
# Builds a release archive of kulube in dist/: the program, its agent and its kernel side by side, as kulube looks for
# them, with the licenses. Publishes nothing.
#
#   KULUBE_SIGN_IDENTITY  codesign identity (default "-", ad hoc; Gatekeeper stops a download that is not signed
#                         with a Developer ID and notarized)
#   KULUBE_KERNEL_IMAGE   the kernel to ship (default kernel/Image, which kernel/make.sh writes)
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
identity=${KULUBE_SIGN_IDENTITY:--}
kernel=${KULUBE_KERNEL_IMAGE:-$root/kernel/Image}
name=kulube-$version-macos-arm64
out=$root/dist/$name

[ -f "$kernel" ] || { echo "no kernel at $kernel; build it with kernel/make.sh" >&2; exit 1; }

cargo build --release --locked -p kulube
cargo build --release --locked -p kulube-agent --target aarch64-unknown-linux-musl

rm -rf "$out" "$out.tar.gz" "$out.tar.gz.sha256"
mkdir -p "$out"
cp target/release/kulube "$out/kulube"
cp target/aarch64-unknown-linux-musl/release/kulube-agent "$out/kulube-agent"
cp "$kernel" "$out/kulube-kernel"
cp kernel/config "$out/kulube-kernel.config"
cp LICENSE NOTICE "$out/"
python3 scripts/licenses.py "$out/THIRD_PARTY_LICENSES"

if [ "$identity" = "-" ]; then
    codesign -s - -f --entitlements apps/kulube/sign/kulube.entitlements "$out/kulube"
else
    codesign -s "$identity" -f --options runtime --timestamp --entitlements apps/kulube/sign/kulube.entitlements "$out/kulube"
fi
codesign -d --entitlements - "$out/kulube" 2>/dev/null | grep -q com.apple.security.virtualization

tar -C "$root/dist" -czf "$out.tar.gz" "$name"
(cd "$root/dist" && shasum -a 256 "$name.tar.gz" > "$name.tar.gz.sha256")
cat "$out.tar.gz.sha256"

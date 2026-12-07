#!/bin/sh
# Builds a release archive of kulube in dist/: the program, its agent and its kernel side by side, as kulube looks for
# them, with the licenses. Publishes nothing.
#
#   scripts/package.sh [PLATFORM]     macos-arm64 (the default), linux-amd64, linux-arm64 or windows-amd64
#
#   KULUBE_PROGRAM        the kulube program to ship. The macOS one is built here; the Linux and Windows ones need
#                         that system's own linker and C compiler, so they are built there
#                         (`cargo build --release -p kulube`) and named with this.
#   KULUBE_SIGN_IDENTITY  codesign identity for macOS (default "-", ad hoc; Gatekeeper stops a download that is not
#                         signed with a Developer ID and notarized)
#   KULUBE_KERNEL_IMAGE   the kernel to ship (default kernel/Image for arm64 and kernel/bzImage for amd64, which
#                         kernel/make.sh writes)
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
platform=${1:-macos-arm64}
case $platform in
    macos-arm64) arch=aarch64 host=aarch64-apple-darwin program=kulube ;;
    linux-arm64) arch=aarch64 host=aarch64-unknown-linux-gnu program=kulube ;;
    linux-amd64) arch=x86_64 host=x86_64-unknown-linux-gnu program=kulube ;;
    windows-amd64) arch=x86_64 host=x86_64-pc-windows-msvc program=kulube.exe ;;
    *)
        echo "no platform $platform: macos-arm64, linux-amd64, linux-arm64 or windows-amd64" >&2
        exit 2
        ;;
esac
case $arch in
    aarch64) kernel=${KULUBE_KERNEL_IMAGE:-$root/kernel/Image} config=kernel/config ;;
    x86_64) kernel=${KULUBE_KERNEL_IMAGE:-$root/kernel/bzImage} config=kernel/config-x86_64 ;;
esac
agent=$arch-unknown-linux-musl
name=kulube-$version-$platform
out=$root/dist/$name

[ -f "$kernel" ] || { echo "no kernel at $kernel; build it with kernel/make.sh" >&2; exit 1; }
if [ "$platform" = macos-arm64 ]; then
    cargo build --release --locked -p kulube
    built=${KULUBE_PROGRAM:-target/release/kulube}
else
    built=${KULUBE_PROGRAM:-}
    [ -n "$built" ] || { echo "name the $platform program with KULUBE_PROGRAM; build it on $platform" >&2; exit 1; }
fi
[ -f "$built" ] || { echo "no program at $built" >&2; exit 1; }
cargo build --release --locked -p kulube-agent --target "$agent"

rm -rf "$out" "$out.tar.gz" "$out.zip" "$out.tar.gz.sha256" "$out.zip.sha256"
mkdir -p "$out"
cp "$built" "$out/$program"
cp "target/$agent/release/kulube-agent" "$out/kulube-agent"
cp "$kernel" "$out/kulube-kernel"
chmod 755 "$out/$program" "$out/kulube-agent"
cp "$config" "$out/kulube-kernel.config"
cp LICENSE NOTICE "$out/"
python3 scripts/licenses.py "$out/THIRD_PARTY_LICENSES" "$host" "$agent"

if [ "$platform" = macos-arm64 ]; then
    identity=${KULUBE_SIGN_IDENTITY:--}
    if [ "$identity" = "-" ]; then
        codesign -s - -f --entitlements apps/kulube/sign/kulube.entitlements "$out/kulube"
    else
        codesign -s "$identity" -f --options runtime --timestamp --entitlements apps/kulube/sign/kulube.entitlements "$out/kulube"
    fi
    codesign -d --entitlements - "$out/kulube" 2>/dev/null | grep -q com.apple.security.virtualization
fi

# Windows opens a zip by itself; everywhere else a tar keeps the program's execute bit.
if [ "$platform" = windows-amd64 ]; then
    archive=$name.zip
    (cd "$root/dist" && zip -qr "$archive" "$name")
else
    archive=$name.tar.gz
    COPYFILE_DISABLE=1 tar --no-xattrs -C "$root/dist" -czf "$root/dist/$archive" "$name"
fi
(cd "$root/dist" && shasum -a 256 "$archive" > "$archive.sha256")
cat "$root/dist/$archive.sha256"

#!/bin/sh
# Makes the npm packages of a release in dist/npm from the unpacked archives scripts/package.sh leaves in dist/: one
# package per platform (@kulube/<os>-<cpu>) with the program, its agent and its kernel side by side, as kulube looks
# for them, and `kulube`, which runs the one npm installed for the computer. Publishes nothing: `npm publish` in
# each folder does, the platform packages before `kulube`.
#
#   scripts/npm.sh
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=$root/dist/npm
rm -rf "$out"
mkdir -p "$out"

names=""
for entry in macos-arm64:darwin:arm64 linux-arm64:linux:arm64 linux-amd64:linux:x64 windows-amd64:win32:x64; do
    platform=${entry%%:*}
    rest=${entry#*:}
    os=${rest%%:*}
    cpu=${rest#*:}
    from=$root/dist/kulube-$version-$platform
    [ -d "$from" ] || { echo "no $from: run scripts/package.sh $platform first" >&2; exit 1; }
    dir=$out/$os-$cpu
    mkdir -p "$dir/bin"
    for file in kulube kulube.exe kulube-agent kulube-kernel; do
        [ -f "$from/$file" ] && cp -p "$from/$file" "$dir/bin/$file"
    done
    cp "$from/kulube-kernel.config" "$from/LICENSE" "$from/NOTICE" "$from/THIRD_PARTY_LICENSES" "$dir/"
    python3 - "$dir" "$version" "$os" "$cpu" <<'EOF'
import json, sys
dir, version, os_, cpu = sys.argv[1:]
name = f"@kulube/{os_}-{cpu}"
package = {
    "name": name,
    "version": version,
    "description": f"The kulube program for {os_} on {cpu}, with the agent and the Linux kernel its machines start",
    "license": "MIT AND Apache-2.0 AND GPL-2.0-only",
    "repository": {"type": "git", "url": "git+https://github.com/esmworks/kulube.git"},
    "homepage": "https://github.com/esmworks/kulube#readme",
    "os": [os_],
    "cpu": [cpu],
    "files": ["bin", "kulube-kernel.config", "LICENSE", "NOTICE", "THIRD_PARTY_LICENSES", "README.md"],
    "preferUnplugged": True,
}
with open(f"{dir}/package.json", "w") as f:
    json.dump(package, f, indent=2)
    f.write("\n")
with open(f"{dir}/README.md", "w") as f:
    f.write(f"# {name}\n\nThe kulube program for {os_} on {cpu}. Install `kulube`, which installs this package on a "
            "computer it fits and runs it: <https://www.npmjs.com/package/kulube>.\n\nThe program and the agent are "
            "under the MIT License. The kernel (`bin/kulube-kernel`) is under the GNU GPL version 2, and its source "
            "is named in the release on <https://github.com/esmworks/kulube/releases>; its configuration "
            "(`kulube-kernel.config`) is under the Apache License 2.0.\n")
EOF
    names="$names @kulube/$os-$cpu"
done

cp -R npm/kulube "$out/kulube"
cp LICENSE NOTICE "$out/kulube/"
python3 - "$out/kulube/package.json" "$version" $names <<'EOF'
import json, sys
path, version, *names = sys.argv[1:]
with open(path) as f:
    package = json.load(f)
package["version"] = version
package["optionalDependencies"] = {name: version for name in names}
with open(path, "w") as f:
    json.dump(package, f, indent=2)
    f.write("\n")
EOF
chmod 755 "$out/kulube/bin/kulube.js"
ls "$out"

#!/bin/sh
# Builds kulube's kernel in a kulube machine and copies it to $1 (by default kernel/Image beside this script).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
kulube=${KULUBE:-kulube}
out=${1:-$here/Image}
name=kulube-kernel-build

state=$("$kulube" inspect --type container --format '{{.State.Running}}' "$name" 2>/dev/null || echo missing)
case $state in
    true) ;;
    false) "$kulube" start "$name" >/dev/null ;;
    *) "$kulube" run -d --name "$name" --memory 4g --cpus 6 -v "$name:/root" debian:bookworm-slim sleep infinity >/dev/null ;;
esac
"$kulube" exec -i "$name" sh -c 'cat > /root/config' < "$here/config"
"$kulube" exec -i "$name" sh -s < "$here/build.sh"
"$kulube" exec "$name" cat /root/out/Image > "$out"
"$kulube" exec "$name" cat /root/out/config > "$here/config"
"$kulube" stop --time 3 "$name" >/dev/null
echo "kernel: $out"

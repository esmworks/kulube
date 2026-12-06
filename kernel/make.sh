#!/bin/sh
# Builds kulube's kernel in a kulube machine and copies it to $1 (by default kernel/Image beside this script). KARCH
# names the architecture: arm64 (the default) or x86_64. Each architecture has its configuration here (`config` for
# arm64, `config-x86_64`) and may have a fragment of settings that must hold (`fragment-x86_64`); a configuration that
# is not here yet starts from the arm64 one.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
kulube=${KULUBE:-kulube}
arch=${KARCH:-arm64}
name=kulube-kernel-build
case $arch in
    arm64) config=$here/config image=Image ;;
    x86_64) config=$here/config-x86_64 image=bzImage ;;
    *)
        echo "no kernel for $arch" >&2
        exit 2
        ;;
esac
out=${1:-$here/$image}
seed=$config
[ -f "$seed" ] || seed=$here/config

state=$("$kulube" inspect --type container --format '{{.State.Running}}' "$name" 2>/dev/null || echo missing)
case $state in
    true) ;;
    false) "$kulube" start "$name" >/dev/null ;;
    *) "$kulube" run -d --name "$name" --memory 4g --cpus 6 -v "$name:/root" debian:bookworm-slim sleep infinity >/dev/null ;;
esac
"$kulube" exec -i "$name" sh -c 'cat > /root/config' < "$seed"
if [ -f "$here/fragment-$arch" ]; then
    "$kulube" exec -i "$name" sh -c 'cat > /root/fragment' < "$here/fragment-$arch"
else
    "$kulube" exec "$name" sh -c 'exec find /root -maxdepth 1 -name fragment -delete'
fi
"$kulube" exec -i "$name" sh -s "$arch" < "$here/build.sh"
"$kulube" exec "$name" cat "/root/out/$image" > "$out"
"$kulube" exec "$name" cat /root/out/config > "$config"
"$kulube" stop --time 3 "$name" >/dev/null
echo "kernel: $out"

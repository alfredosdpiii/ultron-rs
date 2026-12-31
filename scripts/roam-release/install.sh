#!/bin/sh
# Install, upgrade (with snapshot), or roll back a standalone Ultron Roam release.
#
#   ./install.sh --prefix DIR
#   ./install.sh --prefix DIR --rollback
set -eu

prefix="${PREFIX:-${HOME:?HOME is not set}/.local}"
rollback=0
while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) [ $# -ge 2 ] || { echo "--prefix needs a directory" >&2; exit 2; }; prefix="$2"; shift 2 ;;
        --prefix=*) prefix="${1#--prefix=}"; shift ;;
        --rollback) rollback=1; shift ;;
        -h|--help) sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

here="$(cd "$(dirname "$0")" && pwd)"
python="${ULTRON_PYTHON:-python3}"
bin="$prefix/bin"
share="$prefix/share/ultron-roam"
snapshots_dir="$share/snapshots"

atomic_install_bin() {
    src="$1"
    dst="$2"
    tmp="$dst.install.$$"
    cp "$src" "$tmp"
    chmod 0755 "$tmp"
    mv -f "$tmp" "$dst"
}

replace_tree() {
    src="$1"
    dst="$2"
    tmp="${dst}.next.$$"
    old="${dst}.prev.$$"
    rm -rf "$tmp" "$old"
    cp -R "$src" "$tmp"
    if [ -e "$dst" ]; then
        mv "$dst" "$old"
    fi
    mv "$tmp" "$dst"
    rm -rf "$old"
}

replace_file() {
    src="$1"
    dst="$2"
    tmp="${dst}.next.$$"
    cp "$src" "$tmp"
    mv -f "$tmp" "$dst"
}

if [ "$rollback" -eq 1 ]; then
    [ -f "$snapshots_dir/latest" ] || { echo "no pre-upgrade snapshot found under $snapshots_dir" >&2; exit 1; }
    snap_name="$(cat "$snapshots_dir/latest")"
    snap="$snapshots_dir/$snap_name"
    [ -d "$snap" ] || { echo "snapshot directory missing: $snap" >&2; exit 1; }
    mkdir -p "$bin" "$share"
    atomic_install_bin "$snap/bin/ultron" "$bin/ultron"
    atomic_install_bin "$snap/bin/ultron-roam" "$bin/ultron-roam"
    ln -sfn ultron "$bin/ultron-s"
    for sub in web-dist roam-sdk schemas docs licenses; do
        if [ -d "$snap/share/ultron-roam/$sub" ]; then
            replace_tree "$snap/share/ultron-roam/$sub" "$share/$sub"
        fi
    done
    for f in parity-ledger.json release-manifest.json; do
        if [ -f "$snap/share/ultron-roam/$f" ]; then
            replace_file "$snap/share/ultron-roam/$f" "$share/$f"
        fi
    done
    verifier="$share/verify-bundle.py"
    [ -f "$verifier" ] || verifier="$here/verify-bundle.py"
    "$python" "$verifier" --prefix "$prefix"
    echo "Rolled back $prefix to snapshot $snap_name"
    exit 0
fi

[ -f "$here/ultron" ] || { echo "no ultron binary beside $0" >&2; exit 1; }
[ -f "$here/ultron-roam" ] || { echo "no ultron-roam binary beside $0" >&2; exit 1; }
[ -f "$here/share/ultron-roam/release-manifest.json" ] || { echo "missing release-manifest.json beside $0" >&2; exit 1; }

mkdir -p "$bin" "$share"

# Preserve a versioned snapshot before overwriting an existing installation.
if [ -f "$share/release-manifest.json" ] && [ -f "$bin/ultron" ] && [ -f "$bin/ultron-roam" ]; then
    prev_ver="$("$python" -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$share/release-manifest.json" 2>/dev/null || echo unknown)"
    ts="$(date -u +%Y%m%dT%H%M%SZ)"
    snap_name="${prev_ver}-${ts}-$$"
    snap="$snapshots_dir/$snap_name"
    mkdir -p "$snap/bin" "$snap/share/ultron-roam"
    cp "$bin/ultron" "$snap/bin/ultron"
    cp "$bin/ultron-roam" "$snap/bin/ultron-roam"
    for sub in web-dist roam-sdk schemas docs licenses; do
        if [ -d "$share/$sub" ]; then
            cp -R "$share/$sub" "$snap/share/ultron-roam/$sub"
        fi
    done
    for f in parity-ledger.json release-manifest.json; do
        if [ -f "$share/$f" ]; then
            cp "$share/$f" "$snap/share/ultron-roam/$f"
        fi
    done
    printf '%s\n' "$snap_name" > "$snapshots_dir/latest"
fi

atomic_install_bin "$here/ultron" "$bin/ultron"
atomic_install_bin "$here/ultron-roam" "$bin/ultron-roam"
ln -sfn ultron "$bin/ultron-s"

for sub in web-dist roam-sdk schemas docs licenses; do
    if [ -d "$here/share/ultron-roam/$sub" ]; then
        replace_tree "$here/share/ultron-roam/$sub" "$share/$sub"
    fi
done
for f in parity-ledger.json release-manifest.json; do
    replace_file "$here/share/ultron-roam/$f" "$share/$f"
done
for helper in install.sh rollback.sh verify-bundle.sh verify-bundle.py; do
    if [ -f "$here/$helper" ]; then
        replace_file "$here/$helper" "$share/$helper"
        chmod 0755 "$share/$helper"
    fi
done

"$python" "$share/verify-bundle.py" --prefix "$prefix"
echo "Installed Ultron Roam to $prefix (binaries: $bin/ultron, $bin/ultron-roam)"

#!/usr/bin/env bash
# Assemble a deterministic, self-contained Ultron Roam release bundle + .tar.gz + .sha256 + release-manifest.json.
#
#   scripts/roam-release/package.sh [--fast-debug | --release] [--out DIR] [--version VER]
set -euo pipefail

repo="$(cd "$(dirname "$0")/../.." && pwd)"
profile="release"
out="$repo/dist-release"
version_override=""

while [ $# -gt 0 ]; do
    case "$1" in
        --fast-debug) profile="debug"; shift ;;
        --release) profile="release"; shift ;;
        --out) [ $# -ge 2 ] || { echo "--out needs a directory" >&2; exit 2; }; out="$2"; shift 2 ;;
        --out=*) out="${1#--out=}"; shift ;;
        --version) [ $# -ge 2 ] || { echo "--version needs a value" >&2; exit 2; }; version_override="$2"; shift 2 ;;
        --version=*) version_override="${1#--version=}"; shift ;;
        -h|--help) sed -n '2,5p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done

python="${ULTRON_PYTHON:-python3}"
version="${version_override:-$(sed -n 's/^version = "\(.*\)"/\1/p' "$repo/Cargo.toml" | head -1)}"
[ -n "$version" ] || { echo "could not determine workspace version" >&2; exit 1; }

host_triple="$(rustc -vV | sed -n 's/^host: //p')"
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$repo" log -1 --format=%ct 2>/dev/null || echo 1700000000)}"
export SOURCE_DATE_EPOCH

# Build or locate binaries
if [ "$profile" = "debug" ]; then
    ultron_bin="$repo/target/debug/ultron"
    roam_bin="$repo/target/debug/ultron-roam"
    if [ ! -x "$ultron_bin" ] || [ ! -x "$roam_bin" ]; then
        CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo build --manifest-path "$repo/Cargo.toml" \
            -p ultron-agent --bin ultron -p ultron-roam-cli --bin ultron-roam
    fi
else
    # Reproducible and free of build-machine paths: remap the checkout, cargo's registry and the home directory
    # (later prefixes win in rustc, so the most specific come last). Encoded flags keep paths with spaces intact.
    cargo_home="${CARGO_HOME:-$HOME/.cargo}"
    flags=(
        "--remap-path-prefix=$HOME=/home"
        "--remap-path-prefix=$cargo_home=/cargo"
        "--remap-path-prefix=$repo=/ultron"
    )
    CARGO_ENCODED_RUSTFLAGS="$(IFS=$'\x1f'; echo "${flags[*]}")"
    export CARGO_ENCODED_RUSTFLAGS
    # The same for C built by the `cc` crate (tree-sitter and SQLite asserts embed __FILE__); a fresh target dir
    # otherwise ships cargo's registry path. Later maps win in GCC and Clang too.
    c_maps="-ffile-prefix-map=$HOME=/home -ffile-prefix-map=$cargo_home=/cargo -ffile-prefix-map=$repo=/ultron"
    export CFLAGS="${CFLAGS:+$CFLAGS }$c_maps"
    export CXXFLAGS="${CXXFLAGS:+$CXXFLAGS }$c_maps"
    export CARGO_PROFILE_RELEASE_STRIP=symbols
    export CARGO_PROFILE_RELEASE_DEBUG=0
    CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}" cargo build --manifest-path "$repo/Cargo.toml" --release \
        -p ultron-agent --bin ultron -p ultron-roam-cli --bin ultron-roam
    ultron_bin="$repo/target/release/ultron"
    roam_bin="$repo/target/release/ultron-roam"
fi

# Ensure built web/PWA assets exist
web_dist="$repo/apps/roam-web/dist"
if [ ! -f "$web_dist/index.html" ]; then
    (cd "$repo/apps/roam-web" && npm run build >/dev/null)
fi

mkdir -p "$out"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

name="ultron-roam-${version}-${host_triple}"
stage="$scratch/stage/$name"
share="$stage/share/ultron-roam"
mkdir -p "$stage" "$share/web-dist" "$share/roam-sdk" "$share/schemas" "$share/docs" "$share/licenses"

cp "$ultron_bin" "$stage/ultron"
cp "$roam_bin" "$stage/ultron-roam"
chmod 0755 "$stage/ultron" "$stage/ultron-roam"

for helper in install.sh rollback.sh verify-bundle.sh verify-bundle.py; do
    cp "$repo/scripts/roam-release/$helper" "$stage/$helper"
    chmod 0755 "$stage/$helper"
done

cp -R "$web_dist/." "$share/web-dist/"

# Copy pinned Node SDK (excluding node_modules and tests)
"$python" - "$repo/packages/roam-sdk" "$share/roam-sdk" <<'PY'
import shutil, sys
from pathlib import Path
src, dst = Path(sys.argv[1]), Path(sys.argv[2])
for item in sorted(src.rglob("*")):
    rel = item.relative_to(src)
    if any(part in ("node_modules", "test", ".git") for part in rel.parts):
        continue
    target = dst / rel
    if item.is_dir():
        target.mkdir(parents=True, exist_ok=True)
    elif item.is_file():
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(item, target)
PY

cp "$repo/packages/roam-sdk/schema/"*.json "$share/schemas/"
cp "$repo/docs/roam/"*.md "$share/docs/"
cp "$repo/scripts/roam-release/parity-ledger.json" "$share/parity-ledger.json"

cp "$repo/LICENSE" "$share/licenses/LICENSE"
cp "$repo/scripts/rust-release/NOTICE" "$share/licenses/NOTICE"
cargo metadata --manifest-path "$repo/Cargo.toml" --format-version 1 --filter-platform "$host_triple" \
    | "$python" -I "$repo/scripts/rust-release/third_party_licenses.py" \
    > "$share/licenses/THIRD_PARTY_LICENSES.txt"

cp "$share/licenses/LICENSE" "$stage/LICENSE"
cp "$share/licenses/NOTICE" "$stage/NOTICE"
cp "$share/licenses/THIRD_PARTY_LICENSES.txt" "$stage/THIRD_PARTY_LICENSES.txt"

# Generate deterministic release-manifest.json
"$python" - "$stage" "$repo" "$version" "$profile" "$SOURCE_DATE_EPOCH" <<'PY'
import hashlib, json, sys
from pathlib import Path

stage = Path(sys.argv[1])
repo = Path(sys.argv[2])
version = sys.argv[3]
profile = sys.argv[4]
source_date_epoch = int(sys.argv[5])

parity = json.loads((repo / "scripts/roam-release/parity-ledger.json").read_text(encoding="utf-8"))
schemas = sorted(p.name for p in (stage / "share/ultron-roam/schemas").glob("*.json"))

def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()

def map_install_path(rel: str) -> str | None:
    if rel == "ultron":
        return "bin/ultron"
    if rel == "ultron-roam":
        return "bin/ultron-roam"
    if rel.startswith("share/ultron-roam/"):
        return rel
    if rel in ("install.sh", "rollback.sh", "verify-bundle.sh", "verify-bundle.py"):
        return f"share/ultron-roam/{rel}"
    return None

files = []
for p in sorted(stage.rglob("*")):
    if not p.is_file():
        continue
    rel = p.relative_to(stage).as_posix()
    if rel in ("release-manifest.json", "share/ultron-roam/release-manifest.json"):
        continue
    files.append({
        "path": rel,
        "install_path": map_install_path(rel),
        "sha256": sha256_file(p),
        "size": p.stat().st_size,
    })

manifest = {
    "schema_version": 1,
    "version": version,
    "source_date_epoch": source_date_epoch,
    "upstream_pin": parity["pin"]["upstream_sha"],
    "build_profile": profile,
    "quickjs_wasm": {
        "version": "3.6.2",
        "sha256": "d4c9375f2b1ca4dc95f72c8aa2982a7a9951ac8011490d79c6582df732b4bbd9",
    },
    "builtin_plugins": sorted(p["name"] for p in parity["plugins"]),
    "cli_commands_count": len(parity["cli_commands"]),
    "cli_flags_count": len(parity["cli_flags"]),
    "specs_count": len(parity["specs"]),
    "schemas": schemas,
    "files": files,
}

text = json.dumps(manifest, indent=2) + "\n"
(stage / "share/ultron-roam/release-manifest.json").write_text(text, encoding="utf-8")
(stage / "release-manifest.json").write_text(text, encoding="utf-8")
PY

"$python" "$stage/verify-bundle.py" --bundle "$stage"

# Copy manifest alongside archive and pack deterministically
cp "$stage/release-manifest.json" "$out/$name.release-manifest.json"
archive="$name.tar.gz"
tar --sort=name --format=gnu --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner \
    -C "$scratch/stage" -cf - "$name" | gzip -n -9 > "$out/$archive"
(cd "$out" && sha256sum "$archive" > "$archive.sha256")

echo "$out/$archive"
cat "$out/$archive.sha256"

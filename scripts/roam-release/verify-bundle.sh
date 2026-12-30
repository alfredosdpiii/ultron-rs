#!/bin/sh
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
python="${ULTRON_PYTHON:-python3}"
exec "$python" "$here/verify-bundle.py" "$@"

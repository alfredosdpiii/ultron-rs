#!/bin/sh
# Roll back an installed Ultron Roam prefix to its latest pre-upgrade snapshot.
#   ./rollback.sh --prefix DIR
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
exec "$here/install.sh" "$@" --rollback

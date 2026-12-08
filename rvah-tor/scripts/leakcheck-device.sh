#!/usr/bin/env bash
# ANDROID_SERIAL must name the intended device. The Python auditor resolves
# current Tor relay addresses on the host, never in the companion process.
set -euo pipefail
: "${ANDROID_SERIAL:?set ANDROID_SERIAL to the intended Shield}"
exec python3 "$(dirname "$0")/leakcheck.py" --device "$@"

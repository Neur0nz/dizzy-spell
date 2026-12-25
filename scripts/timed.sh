#!/usr/bin/env bash
# Run a command and log its wall time to .timings/waits.tsv (see scripts/waits.py).
#   scripts/timed.sh <label> <command...>      e.g. scripts/timed.sh clippy cargo clippy -q
set -u
label=$1; shift
root=$(cd "$(dirname "$0")/.." && pwd)
cold=0; [ -d "$root/target" ] || cold=1
start=$(date +%s.%N)
"$@"; code=$?
end=$(date +%s.%N)
python3 - "$root" "$label" "$start" "$end" "$code" "$cold" <<'PY'
import sys; sys.path.insert(0, sys.argv[1] + "/scripts")
from waits import log
_, root, label, s, e, code, cold = sys.argv
log("adhoc", label, float(e) - float(s), int(code), cold == "1")
PY
exit $code

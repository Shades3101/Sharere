#!/usr/bin/env bash
# Runs the window's scripted checks (checks.js) in headless Chrome, against
# a fake backend (mock.js) instead of the Rust app. Exit code 0 = all passed.
# Set CHROME=/path/to/chrome if it isn't found automatically.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
ui="$here/../ui"
out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT
cp "$ui/app.js" "$ui/style.css" "$ui/icon.png" "$here/mock.js" "$here/checks.js" "$out/"
sed 's|<script src="app.js"></script>|<script src="mock.js"></script><script src="app.js"></script><script src="checks.js"></script>|' \
  "$ui/index.html" > "$out/index.html"
grep -q 'checks.js' "$out/index.html" || { echo "couldn't add the test scripts to index.html"; exit 2; }

chrome="${CHROME:-}"
if [ -z "$chrome" ]; then
  for c in "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" google-chrome google-chrome-stable chromium chromium-browser; do
    if [ -x "$c" ] || command -v "$c" >/dev/null 2>&1; then chrome="$c"; break; fi
  done
fi
[ -n "$chrome" ] || { echo "Chrome not found (set CHROME=...)"; exit 2; }

fail=0
for scenario in "" "#fatal" "#welcome" "#reopen"; do
  # Headless Chrome occasionally stalls; give up on a run after 60 s.
  "$chrome" --headless=new --disable-gpu --no-first-run --no-sandbox --user-data-dir="$out/profile" \
      --virtual-time-budget=8000 --dump-dom "file://$out/index.html$scenario" > "$out/dom.html" 2>/dev/null &
  pid=$!
  for _ in $(seq 600); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  result=$(python3 -c 'import sys, re, html
m = re.search(r"<pre id=\"results\">(.*?)</pre>", sys.stdin.read(), re.S)
print(html.unescape(m.group(1)) if m else "NO RESULTS")' < "$out/dom.html")
  echo "$result"
  if echo "$result" | grep -qE '^(FAIL|ERROR)|NO RESULTS'; then fail=1; fi
done
exit $fail

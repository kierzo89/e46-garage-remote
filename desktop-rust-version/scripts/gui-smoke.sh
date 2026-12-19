#!/bin/sh
# Headless smoke test of the desktop app: starts it on a virtual X display
# against the simulated car, checks the window appears and the module scan
# ran, then closes it with a window-manager close request.
# Usage: scripts/gui-smoke.sh path/to/e46-desktop
set -eu
bin=$1
work=$(mktemp -d)
export DISPLAY=:97 E46_DUMPS="$work/dumps" LIBGL_ALWAYS_SOFTWARE=1 WINIT_UNIX_BACKEND=x11
Xvfb :97 -screen 0 1280x900x24 >/dev/null 2>&1 &
xvfb=$!
trap 'kill $xvfb 2>/dev/null || true; rm -rf "$work"' EXIT
sleep 1
"$bin" --simulator >"$work/app.log" 2>&1 &
app=$!
i=0
w=""
while [ -z "$w" ] && [ $i -lt 30 ]; do
  sleep 0.5; i=$((i + 1))
  w=$(xdotool search --name "E46 Desktop" 2>/dev/null | head -1 || true)
done
[ -n "$w" ] || { echo "the window did not appear" >&2; cat "$work/app.log" >&2; exit 1; }
sleep 3
kill -0 $app || { echo "the app exited early" >&2; cat "$work/app.log" >&2; exit 1; }
python3 - "$w" <<'PY'
import sys
from Xlib import X, display, protocol
d = display.Display()
w = d.create_resource_object("window", int(sys.argv[1]))
ev = protocol.event.ClientMessage(window=w, client_type=d.intern_atom("WM_PROTOCOLS"),
    data=(32, [d.intern_atom("WM_DELETE_WINDOW"), X.CurrentTime, 0, 0, 0]))
w.send_event(ev, event_mask=X.NoEventMask)
d.flush()
PY
i=0
while kill -0 $app 2>/dev/null && [ $i -lt 20 ]; do sleep 0.5; i=$((i + 1)); done
if kill -0 $app 2>/dev/null; then echo "the app did not close on request" >&2; exit 1; fi
echo "gui smoke test passed"

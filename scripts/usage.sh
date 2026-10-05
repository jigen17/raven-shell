#!/bin/bash
# raven usage sampler: RSS + CPU of the shell process (wallpaper + picker share it).
# Usage: scripts/usage.sh
export XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-/mnt/wslg/runtime-dir}
RAVEN=${RAVEN:-$(dirname "$0")/../target/release/raven}

PID=$(pgrep -x raven | head -1)
if [ -z "$PID" ]; then
    echo "raven is not running"
    exit 1
fi

sample() {
    local label="$1" dur="${2:-6}"
    local rss1 cpu1 rss2 cpu2
    rss1=$(awk '/VmRSS/{print $2}' /proc/$PID/status)
    cpu1=$(awk '{print $14+$15}' /proc/$PID/stat)
    sleep "$dur"
    rss2=$(awk '/VmRSS/{print $2}' /proc/$PID/status)
    cpu2=$(awk '{print $14+$15}' /proc/$PID/stat)
    awk -v l="$label" -v r1="$rss1" -v r2="$rss2" -v c1="$cpu1" -v c2="$cpu2" -v d="$dur" \
        'BEGIN { printf "  %-32s rss=%7.1f MB   cpu=%5.1f%%\n", l, r2/1024, (c2-c1)/100/d*100 }'
}

threads=$(awk '/Threads/{print $2}' /proc/$PID/status)
vsz=$(awk '/VmSize/{print $2}' /proc/$PID/status)
echo "raven pid=$PID  threads=$threads  vsz=$(awk -v v="$vsz" 'BEGIN{printf "%.0f", v/1024}') MB"
echo "sample window: 6s each"

sample "wallpaper only (picker closed)" 6

"$RAVEN" picker open >/dev/null 2>&1
sleep 2
sample "picker OPEN" 6

"$RAVEN" picker close >/dev/null 2>&1
sleep 2
sample "picker closed again" 6

echo "during a wallpaper transition (3s):"
"$RAVEN" wall set "$HOME/Pictures/ravenshell/gwd5ee.png" >/dev/null 2>&1 &
sample "wall set + effect running" 3
sample "idle after transition" 3

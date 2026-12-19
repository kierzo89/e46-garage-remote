#!/bin/sh
# End-to-end smoke test of the built binary against its own MS43 simulator
# on a pseudo-terminal. Usage: scripts/smoke.sh path/to/ds2
set -eu
bin=$1
work=$(mktemp -d)
"$bin" simulate --link "$work/kline" >"$work/sim.log" 2>&1 &
sim=$!
trap 'kill $sim 2>/dev/null || true; rm -rf "$work"' EXIT
i=0
while [ ! -e "$work/kline" ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
[ -e "$work/kline" ] || { echo "simulator did not start:" >&2; cat "$work/sim.log" >&2; exit 1; }

k="-p $work/kline --gap-ms 0"
"$bin" $k ident
"$bin" $k dtc
"$bin" $k read --region cal -o "$work/cal.bin" --verify
"$bin" check "$work/cal.bin" --ecu ms43
"$bin" $k read --region full -o "$work/full.bin"
"$bin" check "$work/full.bin"
"$bin" $k raw 06 00 07 00 00 10
if "$bin" $k raw 07 06 09 00 00 00 2>/dev/null; then
  echo "a write-class raw command was not refused" >&2
  exit 1
fi
if "$bin" $k read --region cal -o "$work/cal.bin" 2>/dev/null; then
  echo "an existing output file was overwritten without --force" >&2
  exit 1
fi

# MS43 calibration write: edit 4 bytes, the tool corrects the checksums.
cp "$work/cal.bin" "$work/cal-mod.bin"
printf '\125\125\125\125' | dd of="$work/cal-mod.bin" bs=1 seek=256 conv=notrunc 2>/dev/null
if "$bin" $k write --ecu ms43 "$work/cal-mod.bin" --backup-dir "$work" </dev/null 2>/dev/null; then
  echo "a write ran without confirmation" >&2
  exit 1
fi
"$bin" $k write --ecu ms43 "$work/cal-mod.bin" --backup-dir "$work" --yes
# Every run that reached the backup step left its own backup; none replaced.
[ "$(ls "$work"/ms43_7551615_cal_backup_*.bin | wc -l)" -eq 2 ] || { echo "expected 2 MS43 backups" >&2; ls "$work" >&2; exit 1; }
first_backup=$(ls "$work"/ms43_7551615_cal_backup_*.bin | sort | head -1)
cmp "$first_backup" "$work/cal.bin"
"$bin" $k read --region full -o "$work/full2.bin"
"$bin" check "$work/full2.bin"
"$bin" $k write --ecu ms43 "$work/cal-mod.bin" --backup-dir "$work" --yes | grep -q "nothing to write"
if "$bin" $k write --ecu dsc "$work/cal-mod.bin" 2>/dev/null; then
  echo "a DSC write was not refused" >&2
  exit 1
fi
kill $sim 2>/dev/null || true

# GS20 transmission: the calibration only, addressed at 0x32.
"$bin" simulate --ecu gs20 --link "$work/tcu" >"$work/sim-tcu.log" 2>&1 &
sim=$!
i=0
while [ ! -e "$work/tcu" ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
[ -e "$work/tcu" ] || { echo "GS20 simulator did not start:" >&2; cat "$work/sim-tcu.log" >&2; exit 1; }
t="-p $work/tcu --gap-ms 0"
"$bin" $t ident --ecu gs20
"$bin" $t read --ecu gs20 --region cal -o "$work/gs20.bin" --verify
"$bin" check "$work/gs20.bin" --ecu gs20
"$bin" $t read --ecu gs20 --fast -o "$work/gs20-fast.bin"
cmp "$work/gs20.bin" "$work/gs20-fast.bin"
cp "$work/gs20.bin" "$work/gs20-mod.bin"
printf '\125\125' | dd of="$work/gs20-mod.bin" bs=1 seek=8192 conv=notrunc 2>/dev/null
"$bin" $t write --ecu gs20 --fast "$work/gs20-mod.bin" --backup-dir "$work" --yes
"$bin" $t read --ecu gs20 -o "$work/gs20-after.bin"
"$bin" check "$work/gs20-after.bin" --ecu gs20

# Ctrl-C and SIGTERM in the middle of a write are held: the write finishes,
# the read-back is skipped, and the exit status is 130.
cp "$work/gs20.bin" "$work/gs20-mod2.bin"
printf '\066' | dd of="$work/gs20-mod2.bin" bs=1 seek=12288 conv=notrunc 2>/dev/null
"$bin" -p "$work/tcu" --gap-ms 5 write --ecu gs20 "$work/gs20-mod2.bin" --backup-dir "$work" --yes >"$work/w.log" 2>&1 &
w=$!
i=0
while ! grep -q "write calibration" "$work/w.log" && [ $i -lt 100 ]; do sleep 0.05; i=$((i + 1)); done
sleep 0.3
kill -INT $w
kill -TERM $w
rc=0
wait $w || rc=$?
if [ $rc -ne 130 ]; then echo "interrupted write exited $rc, expected 130" >&2; cat "$work/w.log" >&2; exit 1; fi
grep -q "Interrupt held" "$work/w.log"
grep -q "read-back was skipped" "$work/w.log"
"$bin" $t read --ecu gs20 -o "$work/gs20-after2.bin"
"$bin" check "$work/gs20-after2.bin" --ecu gs20
[ "$(dd if="$work/gs20-after2.bin" bs=1 skip=12288 count=1 2>/dev/null | od -An -tx1 | tr -d ' ')" = "36" ] || { echo "the held write did not land" >&2; exit 1; }
if "$bin" $t read --ecu gs20 --start 0x080000 --len 0x100 -o "$work/boot.bin" 2>/dev/null; then
  echo "a GS20 boot-block read was not refused" >&2
  exit 1
fi
if "$bin" $t --timeout-ms 300 --retries 0 read --region cal -o "$work/dme.bin" 2>/dev/null; then
  echo "a DME read succeeded against a lone GS20" >&2
  exit 1
fi
echo "smoke test passed"

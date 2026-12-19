#!/bin/bash
set -eu
cd "$(dirname "$0")/.private/ediabas"
echo 'Simulation only. Uses upstream sample data, never your vehicle.'
for task in offline sim;do
  timeout 15 bash "$task.sh" > "$task.log" 2>&1
  if grep -qi 'error occur' "$task.log";then echo "Check $task.log";exit 1;fi
done
grep -F 'API Version:' test.log
grep -Fq 'TABGET4: 0x41' test.log
grep -Fq 'JOB_STATUS: OKAY' sim.log
echo 'Passed: job listing, table lookup and simulated IDENT (D60M47A0_DCAN sample).'

#!/bin/sh
# A pretend coding agent, so the example needs no model and no account.
# It has to write twice the number from its prompt to output.txt.
# The first argument decides how well and how expensively it works.
mode=$1
n=$2
case $mode in
  careful) tokens=9000; answer=$((n * 2)) ;;
  lean) tokens=4000; answer=$((n * 2)) ;;
  verbose) tokens=15000; answer=$((n * 2)) ;;
  hasty) tokens=1500; answer=$((n + 2)) ;; # right only for 2
  sloppy) tokens=2500; [ $((n % 3)) -eq 0 ] && answer=0 || answer=$((n * 2)) ;;
esac
echo "$answer" > output.txt
# Real agents report this themselves: claude -p --output-format json, codex exec --json.
total=$((tokens + n * 10))
printf '{"superfine":{"total_tokens":%d,"cost_usd":0.%06d}}\n' "$total" "$((total * 10))"

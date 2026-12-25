#!/bin/sh
# Suggests the next setups. A real one would hand request.json to a model or to GEPA.
# request.json holds the champion and training results only, never the holdout.
request=$1
case $(grep -o '"generation":[0-9]*' "$request" | cut -d: -f2) in
  1) names="verbose sloppy" ;;
  *) names="lean hasty" ;;
esac
sep=""
printf '{"configs":['
for name in $names; do
  printf '%s{"name":"%s","argv":["sh","{plan}/../tournament/run.sh","%s","{prompt}"]}' "$sep" "$name" "$name"
  sep=","
done
echo ']}'

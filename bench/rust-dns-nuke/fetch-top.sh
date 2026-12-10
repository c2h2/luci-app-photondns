#!/bin/sh
# fetch-top.sh - print the Tranco top-N domains, one per line.
#   ./fetch-top.sh 1000 > top1000.txt
set -e
N="${1:-1000}"
CACHE="${TMPDIR:-/tmp}/tranco-top1m.csv"
if [ ! -s "$CACHE" ]; then
	curl -fsSL -o "$CACHE.zip" https://tranco-list.eu/top-1m.csv.zip
	unzip -p "$CACHE.zip" top-1m.csv > "$CACHE"
	rm -f "$CACHE.zip"
fi
echo "# Tranco top $N (https://tranco-list.eu), fetched $(date -u +%F)."
echo "# Refresh: ./fetch-top.sh $N > top$N.txt"
head -n "$N" "$CACHE" | cut -d, -f2 | tr -d '\r'

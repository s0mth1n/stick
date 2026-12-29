#!/usr/bin/env bash
# Sends the same nine everyday asks to one agent, a fresh work folder and
# session for each ask, and prints each reply and the files left behind.
# Usage: run.sh <agent> ; the agent's one-message command is in send().
set -u
agent="$1"
n=0
while IFS='|' read -r name first rest; do
  n=$((n+1))
  work="$HOME/ask$n"; rm -rf "$work"; mkdir -p "$work"; cd "$work"
  echo "=== SIDE $n: $name"
  i=0
  IFS='|' read -r -a msgs <<< "$first|$rest"
  for m in "${msgs[@]}"; do
    [ -z "$m" ] && continue
    i=$((i+1))
    echo "ASKED: $m"
    case "$agent" in
      hermes)
        if [ $i = 1 ]; then out=$(timeout 900 hermes chat -q "$m" -Q --yolo < /dev/null 2>&1)
        else out=$(timeout 900 hermes chat -q "$m" -Q --yolo --continue < /dev/null 2>&1); fi ;;
      nanobot)
        out=$(timeout 900 nanobot agent -m "$m" --session "side$n" -w "$work" --no-markdown --no-logs --classic < /dev/null 2>&1) ;;
    esac
    echo "REPLY: $(printf '%s' "$out" | tail -c 3000 | tr '\n' '/' )"
  done
  echo "LEFT: $(find "$work" -type f -printf '%P (%s bytes) ' 2>/dev/null)"
  cd "$HOME"
done < "$GITHUB_WORKSPACE/asks.txt"

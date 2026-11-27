#!/usr/bin/env bash
# Find which user setting inflates Claude Code's per-tool permissionDecisionMs.
# Loads only project settings plus ONE key from ~/.claude/settings.json at a time.
# Usage: bench_perm_bisect.sh <repo-dir> [key ...]   (default: every top-level key)
REPO="${1:?repo dir}"; shift
cd "$REPO" || exit 1
UNSET=$(env | grep -oE '^(ANTHROPIC|CLAUDE)[A-Z0-9_]*' | sed 's/^/-u /' | tr '\n' ' ')
SET="$HOME/.claude/settings.json"
KEYS=("$@"); [ ${#KEYS[@]} -eq 0 ] && KEYS=(none $(python -c "import json;print(' '.join(json.load(open(r'$(cygpath -w "$SET")',encoding='utf-8')).keys()))"))
for k in "${KEYS[@]}"; do
  TMPJ="${TEMP:-/tmp}/perm_$k.json"; LOG="${TEMP:-/tmp}/perm_$k.log"
  python -X utf8 -c "
import json,sys
s=json.load(open(sys.argv[1],encoding='utf-8')); k=sys.argv[2]
json.dump({} if k=='none' else {k:s[k]}, open(sys.argv[3],'w',encoding='utf-8'))" "$(cygpath -w "$SET")" "$k" "$(cygpath -w "$TMPJ")"
  MSYS_NO_PATHCONV=1 env $UNSET timeout 200 claude -p --model claude-haiku-5-5 --setting-sources project --settings "$(cygpath -w "$TMPJ")" --debug-file "$LOG" \
    'Make 3 Grep tool calls ONE PER MESSAGE, each with pattern "function" output_mode files_with_matches. Then reply: done' --allowedTools Grep >/dev/null 2>&1
  echo "$k: $(grep -oE 'permissionDecisionMs=[0-9]+' "$LOG" | cut -d= -f2 | tr '\n' ' ')"
done

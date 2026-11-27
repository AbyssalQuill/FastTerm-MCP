#!/usr/bin/env bash
# Before/after benchmark inside Claude Code.
#   baseline  = no user settings (no RTK hook, bundled ripgrep, default MCP batching), built-in tools
#   optimized = user settings + term tools
# Usage: bench_baseline.sh <repo-dir> <baseline|optimized>
REPO="${1:?repo dir}"; MODE="${2:?baseline|optimized}"
cd "$REPO" || exit 1
UNSET=$(env | grep -oE '^(ANTHROPIC|CLAUDE)[A-Z0-9_]*' | sed 's/^/-u /' | tr '\n' ' ')
PROJ="$HOME/.claude/projects/$(cygpath -w "$PWD" | sed 's/[^A-Za-z0-9]/-/g')"
LOG="${TEMP:-/tmp}/bench_${MODE}.log"
if [ "$MODE" = baseline ]; then
  EXTRA=(--setting-sources project)
  ASK='Make these tool calls strictly ONE PER MESSAGE, in order: Bash "true" five times; PowerShell "1" three times; Grep pattern "function" output_mode files_with_matches three times; Glob pattern "**/*.md" three times. Then reply: done'
  TOOLS="Bash,PowerShell,Grep,Glob"
else
  EXTRA=()
  ASK='Make these tool calls strictly ONE PER MESSAGE, in order: mcp__fastterm__run command "true" five times; mcp__fastterm__run shell "pwsh" command "1" three times; mcp__fastterm__grep pattern "function" three times; mcp__fastterm__glob pattern "**/*.md" three times. Then reply: done'
  TOOLS="mcp__fastterm__run,mcp__fastterm__grep,mcp__fastterm__glob"
fi
MSYS_NO_PATHCONV=1 env $UNSET timeout 400 claude -p --model claude-haiku-5-5 "${EXTRA[@]}" --debug-file "$LOG" "$ASK" --allowedTools "$TOOLS" >/dev/null 2>&1
python -X utf8 - "$(ls -t "$PROJ"/*.jsonl | head -1)" "$LOG" "$MODE" <<'EOF'
import json, re, sys, statistics
from datetime import datetime
tr, log, mode = sys.argv[1:4]
use, rows = {}, []
for l in open(tr, encoding='utf-8'):
    o = json.loads(l); ts = o.get('timestamp'); m = o.get('message') or {}
    if not ts or not isinstance(m, dict): continue
    for c in m.get('content') or []:
        if not isinstance(c, dict): continue
        if c.get('type') == 'tool_use': use[c['id']] = (ts, c['name'], c.get('input', {}))
        if c.get('type') == 'tool_result' and c.get('tool_use_id') in use:
            t0, n, inp = use.pop(c['tool_use_id'])
            text = json.dumps(c.get('content'), ensure_ascii=False)
            ms = re.search(r'· (\d+)ms', text)
            kind = {'Bash': 'bash', 'PowerShell': 'pwsh', 'Grep': 'grep', 'Glob': 'glob',
                    'mcp__fastterm__grep': 'grep', 'mcp__fastterm__glob': 'glob'}.get(n) or ('pwsh' if inp.get('shell') == 'pwsh' else 'bash')
            dt = (datetime.fromisoformat(ts.replace('Z', '+00:00')) - datetime.fromisoformat(t0.replace('Z', '+00:00'))).total_seconds()
            rows.append((kind, dt, int(ms.group(1)) if ms else None))
disp = {}
for l in open(log, encoding='utf-8', errors='ignore'):
    m = re.search(r'tool_dispatch_end tool=(\w+) .*durationMs=(\d+)', l)
    if m: disp.setdefault(m.group(1), []).append(int(m.group(2)))
for k in ('bash', 'pwsh', 'grep', 'glob'):
    v = [r for r in rows if r[0] == k]
    if not v: print(f"{mode:9} {k:5} (no calls)"); continue
    call = statistics.median(r[1] for r in v)
    inner = [r[2] for r in v if r[2] is not None]
    print(f"{mode:9} {k:5} n={len(v)} per-call median {call:.2f}s  first {v[0][1]:.2f}s" + (f"  shell-side median {statistics.median(inner)}ms" if inner else ""))
for t, v in disp.items():
    print(f"{mode:9} dispatch {t}: run durationMs median {statistics.median(v)} (n={len(v)})")
EOF

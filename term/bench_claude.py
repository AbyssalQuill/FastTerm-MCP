"""Time tool calls inside a real Claude Code session: built-in tools vs FastTerm.

  baseline   built-in Bash / PowerShell / Grep / Glob, project settings only
             (no user hooks, bundled ripgrep, default MCP batching)
  fastterm   mcp__fastterm__run / grep / glob with the user's settings

  python term\\bench_claude.py <repo-dir> baseline
  python term\\bench_claude.py <repo-dir> fastterm
"""

import argparse
from collections import Counter, defaultdict
from datetime import datetime
import json
import os
from pathlib import Path
import re
from shutil import which
from statistics import median
import subprocess
import tempfile
from time import perf_counter
import uuid

ASK = {
    "baseline": ("Make these tool calls strictly ONE PER MESSAGE, in order: Bash \"true\" {bash} times; "
                 "PowerShell \"1\" {pwsh} times; Grep pattern \"function\" output_mode files_with_matches {search} times; "
                 "Glob pattern \"**/*.md\" {search} times. Then reply: done",
                 "Bash,PowerShell,Grep,Glob"),
    "fastterm": ("Make these tool calls strictly ONE PER MESSAGE, in order: mcp__fastterm__run command \"true\" {bash} times; "
                 "mcp__fastterm__run shell \"pwsh\" command \"1\" {pwsh} times; mcp__fastterm__grep pattern \"function\" {search} times; "
                 "mcp__fastterm__glob pattern \"**/*.md\" {search} times; then mcp__fastterm__glob ONCE with queries "
                 "[{{\"pattern\":\"**/*.md\"}},{{\"pattern\":\"**/*.ts\"}},{{\"pattern\":\"**/*.py\"}}]; then mcp__fastterm__run ONCE with "
                 "commands [\"true\",\"true\",\"true\",\"true\",\"true\"]; then mcp__fastterm__grep ONCE with queries "
                 "[{{\"pattern\":\"function\"}},{{\"pattern\":\"import\"}},{{\"pattern\":\"return\"}}]. Then reply: done",
                 "mcp__fastterm__run,mcp__fastterm__grep,mcp__fastterm__glob"),
}
KIND = {"Bash": "bash", "PowerShell": "pwsh", "Grep": "grep", "Glob": "glob",
        "mcp__fastterm__grep": "grep", "mcp__fastterm__glob": "glob"}


def stamp(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


def calls(transcript):
    pending, rows = {}, []
    for line in transcript.read_text(encoding="utf-8").splitlines():
        entry = json.loads(line)
        message = entry.get("message")
        if not entry.get("timestamp") or not isinstance(message, dict):
            continue
        for part in message.get("content") or []:
            if not isinstance(part, dict):
                continue
            if part.get("type") == "tool_use":
                pending[part["id"]] = (entry["timestamp"], part["name"], part.get("input", {}))
            elif part.get("type") == "tool_result" and part.get("tool_use_id") in pending:
                start, name, args = pending.pop(part["tool_use_id"])
                text = json.dumps(part.get("content"), ensure_ascii=False)
                inner = re.search(r"· (\d+(?:\.\d+)?)ms", text)
                kind = KIND.get(name) or ("pwsh" if args.get("shell") == "pwsh" else "bash")
                if kind in ("grep", "glob") and args.get("queries"):
                    kind += " batch"
                elif kind == "bash" and args.get("commands"):
                    kind = "bash batch"
                seconds = (stamp(entry["timestamp"]) - stamp(start)).total_seconds()
                rows.append((kind, seconds, float(inner[1]) if inner else None, part["tool_use_id"]))
    return rows


def merged_seconds(spans):
    total, end = 0.0, None
    for start, stop in sorted(spans):
        if end is None or stop > end:
            total += (stop - (start if end is None else max(start, end))).total_seconds()
            end = stop
    return total


def analyze(transcript):
    pending, spans, counts = {}, defaultdict(list), Counter()
    first = last = None
    with transcript.open(encoding="utf-8") as events:
        for line in events:
            entry = json.loads(line)
            message = entry.get("message")
            if not entry.get("timestamp") or not isinstance(message, dict):
                continue
            if message.get("role") not in ("user", "assistant"):
                continue
            at = stamp(entry["timestamp"])
            first = at if first is None else min(first, at)
            last = at if last is None else max(last, at)
            content = message.get("content")
            if not isinstance(content, list):
                continue
            for part in content:
                if not isinstance(part, dict):
                    continue
                if part.get("type") == "tool_use" and part.get("id"):
                    name = part.get("name", "")
                    kind = ("fastterm" if name.startswith("mcp__fastterm__")
                            else "builtin_terminal" if name in KIND else "other")
                    pending[part["id"]] = (at, kind)
                    counts[kind] += 1
                elif part.get("type") == "tool_result":
                    previous = pending.pop(part.get("tool_use_id"), None)
                    if previous and previous[0] <= at:
                        spans[previous[1]].append((previous[0], at))
    return {
        "recorded_span_s": round((last - first).total_seconds(), 3) if first else 0,
        "any_tool_interval_s": round(merged_seconds(span for group in spans.values() for span in group), 3),
        "tools": {kind: {"calls": count, "completed_intervals": len(spans[kind]),
                         "interval_s": round(merged_seconds(spans[kind]), 3)}
                  for kind, count in sorted(counts.items())},
    }


def claude_exe():
    found = which("claude")
    if not found:
        raise SystemExit("Claude Code (claude) is not on PATH.")
    if Path(found).suffix.lower() in {".cmd", ".bat"}:
        # Run npm's native binary directly: cmd.exe would mangle the quoted prompt.
        native = Path(found).parent / "node_modules/@anthropic-ai/claude-code/bin/claude.exe"
        if native.is_file():
            return str(native)
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("repo", type=Path, nargs="?")
    parser.add_argument("mode", choices=sorted(ASK), nargs="?")
    parser.add_argument("--analyze", type=Path, help="Summarize an existing Claude JSONL transcript locally")
    parser.add_argument("--model", default="claude-haiku-5-5")
    parser.add_argument("--bash", type=int, default=7)
    parser.add_argument("--pwsh", type=int, default=5)
    parser.add_argument("--search", type=int, default=5)
    parser.add_argument("--json", type=Path, help="Append a machine-readable summary to this file")
    args = parser.parse_args()
    if args.analyze:
        if args.repo or args.mode:
            parser.error("--analyze does not launch Claude; omit repo and mode")
        print(json.dumps(analyze(args.analyze), indent=2))
        return
    if not args.repo or not args.mode:
        parser.error("provide repo and mode, or use --analyze")

    ask, tools = ASK[args.mode]
    session = str(uuid.uuid4())
    log = Path(tempfile.gettempdir()) / f"fastterm-bench-{args.mode}-{session[:8]}.log"
    env = {k: v for k, v in os.environ.items() if not k.startswith(("ANTHROPIC", "CLAUDE"))}
    # The prompt goes first: --allowedTools takes a variable number of values.
    command = [claude_exe(), "-p", ask.format(bash=args.bash, pwsh=args.pwsh, search=args.search),
               "--model", args.model, "--session-id", session, "--debug-file", str(log), "--allowedTools", tools]
    if args.mode == "baseline":
        command += ["--setting-sources", "project"]
    start = perf_counter()
    subprocess.run(command, cwd=args.repo, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                   stderr=subprocess.DEVNULL, timeout=600)
    wall_seconds = perf_counter() - start

    transcript = next((Path.home() / ".claude" / "projects").glob(f"*/{session}.jsonl"))
    rows = calls(transcript)
    # Per tool call: permission check and execution time from the debug log; MCP connect times.
    permission, duration, connect = {}, {}, {}
    for line in log.read_text(encoding="utf-8", errors="ignore").splitlines():
        if match := re.search(r"tool_dispatch_start .*toolUseId=(\S+) permissionDecisionMs=(\d+)", line):
            permission[match[1]] = int(match[2])
        elif match := re.search(r"tool_dispatch_end .*toolUseId=(\S+) .*durationMs=(\d+)", line):
            duration[match[1]] = int(match[2])
        elif match := re.search(r'MCP server "([^"]+)": Successfully connected .* in (\d+)ms', line):
            connect[match[1]] = int(match[2])

    summary = {"mode": args.mode, "model": args.model, "session": session, "calls": {},
               "wall_s": round(wall_seconds, 3),
               "mcp_connect_ms": connect, "mcp_all_connected_ms": max(connect.values(), default=None)}
    print(f"{args.mode:9} total Claude CLI wall time: {wall_seconds:.3f}s", flush=True)
    for kind in ("bash", "pwsh", "grep", "glob", "bash batch", "grep batch", "glob batch"):
        values = [r for r in rows if r[0] == kind]
        if not values:
            continue
        inner = [r[2] for r in values if r[2] is not None] or [duration[r[3]] for r in values if r[3] in duration]
        checks = [permission[r[3]] for r in values if r[3] in permission]
        summary["calls"][kind] = {"n": len(values), "call_median_s": round(median(r[1] for r in values), 3),
                                  "call_samples_s": [round(r[1], 3) for r in values],
                                  "shell_side_median_ms": median(inner) if inner else None,
                                  "permission_median_ms": median(checks) if checks else None}
        line = f"{args.mode:9} {kind:10} n={len(values)} per-call median {summary['calls'][kind]['call_median_s']:.3f}s"
        if inner:
            line += f"  shell side median {median(inner)} ms"
        if checks:
            line += f"  permission median {median(checks)} ms"
        print(line, flush=True)
    if connect:
        print(f"{args.mode:9} MCP: {len(connect)} servers, all connected after {max(connect.values())} ms", flush=True)
    if args.json:
        with args.json.open("a", encoding="utf-8") as file:
            file.write(json.dumps(summary) + "\n")


if __name__ == "__main__":
    main()

"""Repeatable Windows workload and A/B benchmark for the FastTerm MCP server."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
from statistics import median
from tempfile import gettempdir
from time import perf_counter

from verify import Client


SHARDS = 256
FILES_PER_SHARD = 128
SMALL_FILES = SHARDS * FILES_PER_SHARD
BULK_FILES = 64
BULK_BODY = b"alpha 0123456789 gamma beta delta epsilon zeta eta\n" * 40_000
FORMAT = 1
SOURCE_LINE = b"    normal_value = index + 1337  # alpha beta gamma\n"
STATUS = re.compile(r"\[exit 0 · \d+(?:\.\d+)?ms\]")
FOOTER = re.compile(r"\[(\d+) (?:files|lines) · \d+ms\]$")
NOTICE = re.compile(r"\[\d+ more;")


def prepare(root):
    root.mkdir(parents=True, exist_ok=True)
    stamp = root / ".fastterm-fixture.json"
    expected = {"format": FORMAT, "small": SMALL_FILES, "bulk": BULK_FILES}
    if stamp.exists():
        metadata = json.loads(stamp.read_text(encoding="utf-8"))
        if any(metadata[key] != value for key, value in expected.items()):
            raise ValueError(f"Wrong fixture version: {root}")
        if not (root / "src/part_255/module_32767.py").is_file() or not (root / "payload.bin").is_file():
            raise ValueError(f"Incomplete fixture: {root}")
        return metadata
    if any(root.iterdir()):
        raise ValueError(f"Fixture directory must be empty: {root}")
    (root / ".git").mkdir()
    (root / ".git" / "HEAD").write_text("ref: refs/heads/fixture\n", encoding="ascii")
    (root / ".gitignore").write_text("ignored/\n", encoding="ascii")
    (root / "ignored").mkdir()
    (root / "ignored" / "hidden.py").write_text("fastterm_dense_marker\nfastterm_rare_marker\n", encoding="ascii")
    (root / "node_modules").mkdir()
    (root / "node_modules" / "vendor.js").write_text("const vendor = true;\n", encoding="ascii")
    files = []
    project_bytes = 0
    start = perf_counter()
    for shard in range(SHARDS):
        folder = root / "src" / f"part_{shard:03}"
        folder.mkdir(parents=True)
        for local in range(FILES_PER_SHARD):
            index = shard * FILES_PER_SHARD + local
            name = f"module_{index:05}.py"
            prefix = (f"# fastterm_dense_marker {index}\n"
                      f"def load_module_{index:05}(index):\n").encode("ascii")
            if index % 512 == 0:
                prefix += b"    # fastterm_rare_marker\n"
                files.append(f"src/part_{shard:03}/{name}")
            if index % 128 == 0:
                prefix += b"    # fastterm_group_marker\n"
            data = prefix + SOURCE_LINE * 76 + b"    return normal_value\n"
            (folder / name).write_bytes(data)
            project_bytes += len(data)
    folder = root / "bulk"
    folder.mkdir()
    for index in range(BULK_FILES):
        marker = b"fastterm_bulk_marker\n" if index % 8 == 0 else b"ordinary_tail_marker\n"
        data = BULK_BODY + marker
        (folder / f"bulk_{index:03}.txt").write_bytes(data)
        project_bytes += len(data)
    payload = bytes(range(256)) * 32_768
    payload_digest = hashlib.sha256(payload).hexdigest()
    (root / "payload.bin").write_bytes(payload)
    metadata = dict(expected, project_bytes=project_bytes, payload_sha256=payload_digest,
                    rare_paths=files, generated_seconds=round(perf_counter() - start, 2))
    stamp.write_text(json.dumps(metadata), encoding="utf-8")
    return metadata


def count(body):
    match = FOOTER.search(body)
    if match:
        return int(match[1])
    if body.startswith(("No matches", "No files found")):
        return 0
    raise AssertionError(body[-300:])


def paths(body, root):
    prefix = root.as_posix() + "/"
    result = []
    for line in body.splitlines()[:-1]:
        if NOTICE.match(line):
            continue
        if not line.startswith(prefix):
            raise AssertionError(line)
        result.append(line[len(prefix):])
    return result


def cases(root, metadata, real, large_project):
    def search(pattern, **kwargs):
        return {"path": root.as_posix(), "pattern": pattern, **kwargs}

    def matches(expected, expected_paths=None):
        def check(body):
            assert count(body) == expected, (expected, body[-200:])
            if expected_paths is not None:
                assert sorted(paths(body, root)) == sorted(expected_paths), body[-300:]
        return check

    def shell_body(lines, token=None):
        def check(body):
            assert len(STATUS.findall(body)) == lines, body[-400:]
            if token is not None:
                assert body.count(token) == lines, body[-400:]
        return check

    def check_batch_search(body):
        blocks = re.split(r"(?m)^### \[\d+\] [^\n]*\n", body)[1:]
        assert [count(part.strip()) for part in blocks] == [64, 256, 0, SMALL_FILES], body[-550:]
        assert sorted(paths(blocks[0].strip(), root)) == sorted(metadata["rare_paths"]), body[-300:]

    def check_dense_page(body):
        matches(SMALL_FILES)(body)
        returned = paths(body, root)
        assert len(returned) == 12 and len(set(returned)) == 12

    def check_glob(body):
        assert count(body) == SMALL_FILES
        returned = paths(body, root)
        assert len(returned) == 30 and all(p.startswith("src/") and p.endswith(".py") for p in returned)

    def check_glob_batch(body):
        blocks = re.split(r"(?m)^### \[\d+\] [^\n]*\n", body)[1:]
        assert [count(part.strip()) for part in blocks] == [128, SMALL_FILES, BULK_FILES, 0], body[-550:]
        assert all(p.startswith("src/part_000/") for p in paths(blocks[0].strip(), root))

    def check_continuous_output(body):
        assert body.startswith("begin_fastterm\n") and "end_fastterm\n[exit 0" in body, body[-250:]
        assert "bytes omitted" in body and len(body.encode("utf-8")) < 31_000, len(body)

    def check_tree(body):
        assert f"({SMALL_FILES + BULK_FILES + 3} files," in body.splitlines()[0], body.splitlines()[0]
        assert "src/ (32768)" in body and "bulk/ (64)" in body and "\n  ignored/" not in body, body[-300:]

    # Real, read-only workloads: Git Bash runs its native Windows sha256sum;
    # PowerShell hashes the same 8 MiB through its object pipeline.
    bash_hash = "sha256sum payload.bin"
    ps_hash = "(Get-FileHash -Algorithm SHA256 -LiteralPath payload.bin).Hash.ToLowerInvariant()"
    test_cases = {
        "bash_short": ("run", {"command": "printf 'ft_short\\n'", "raw": True}, 25, shell_body(1, "ft_short")),
        "bash_output_64mib": ("run", {"command": "printf 'begin_fastterm\\n'; head -c 67108864 /dev/zero | tr '\\000' x; printf '\\nend_fastterm\\n'", "raw": True}, 5, check_continuous_output),
        "bash_batch_64": ("run", {"commands": ["printf 'task_%03d\\n' " + str(i) for i in range(64)], "raw": True}, 5, shell_body(64)),
        "bash_batch_128": ("run", {"commands": ["printf 'task_%03d\\n' " + str(i) for i in range(128)], "raw": True}, 4, shell_body(128)),
        "bash_hash_batch_24": ("run", {"commands": [bash_hash] * 24, "cwd": root.as_posix(), "raw": True}, 5, shell_body(24, metadata["payload_sha256"])),
        "mixed_hash_batch_16": ("run", {"commands": [{"command": ps_hash if i % 2 else bash_hash, "shell": "pwsh" if i % 2 else "bash"} for i in range(16)], "cwd": root.as_posix(), "raw": True}, 5, shell_body(16, metadata["payload_sha256"])),
        "grep_small_rare": ("grep", search("fastterm_rare_marker", type="py", head_limit=120), 7, matches(64, metadata["rare_paths"])),
        "grep_dense_page": ("grep", search("fastterm_dense_marker", type="py", offset=2000, head_limit=12), 7, check_dense_page),
        "grep_dense_count": ("grep", search("fastterm_dense_marker", type="py", output_mode="count", head_limit=12), 7, matches(SMALL_FILES)),
        "grep_bulk_122mib": ("grep", search("fastterm_bulk_marker", glob="bulk/*.txt", head_limit=30), 7, matches(8, [f"bulk/bulk_{n:03}.txt" for n in range(0, BULK_FILES, 8)])),
        "grep_narrow": ("grep", search("fastterm_dense_marker", glob="src/part_000/*.py", head_limit=8), 7, matches(128)),
        "grep_four_queries": ("grep", {"path": root.as_posix(), "type": "py", "head_limit": 120,
                               "queries": [{"pattern": "fastterm_rare_marker"}, {"pattern": "fastterm_group_marker", "head_limit": 4},
                                           {"pattern": "no_such_fastterm_token"}, {"pattern": "fastterm_dense_marker", "head_limit": 4}]}, 5, check_batch_search),
        "glob_32768": ("glob", search("**/*.py", limit=30), 7, check_glob),
        "glob_narrow": ("glob", search("src/part_000/*.py", limit=8), 7, matches(128)),
        "glob_four_queries": ("glob", {"path": root.as_posix(), "limit": 4, "queries": [
            {"pattern": "src/part_000/*.py"}, {"pattern": "**/*.py"},
            {"pattern": "bulk/*.txt"}, {"pattern": "*.py"},
        ]}, 7, check_glob_batch),
        "tree_32832": ("tree", {"path": root.as_posix(), "depth": 1, "max_lines": 15}, 7, check_tree),
    }
    def real_corpus(path, pattern, extension):
        root = path.resolve()

        def check(body):
            n = count(body)
            relative = paths(body, root)
            assert n == len(relative) and n > 0 and all(p.endswith(extension) for p in relative)
            return hashlib.sha256("\n".join(sorted(relative)).encode()).hexdigest()

        return ("grep", {"path": root.as_posix(), "glob": f"*{extension}", "pattern": pattern,
                         "head_limit": 120}, 7, check)

    if real:
        test_cases["grep_real_comfyui"] = real_corpus(real, "def load", ".py")
    if large_project:
        test_cases["grep_real_typescript"] = real_corpus(large_project, "TerminalSession", ".ts")
    return test_cases


def quantile(values, fraction):
    values = sorted(values)
    at = (len(values) - 1) * fraction
    left = int(at)
    return values[left] + (values[min(left + 1, len(values) - 1)] - values[left]) * (at - left)


def run_cases(clients, selected, rounds, save, native_hash, worker_baseline):
    results = {}
    for name, (tool, options, default_rounds, check) in selected.items():
        n = rounds or default_rounds
        data = {label: [] for label, _ in clients}
        first = {}
        expected_fingerprint = None
        for trial in range(n + 1):
            order = clients if trial % 2 == 0 else clients[::-1]
            for label, client in order:
                job = options
                if native_hash and (label == "candidate" or worker_baseline) and name == "bash_hash_batch_24":
                    job = {**options, "commands": [{"argv": [str(native_hash), "payload.bin"]} for _ in range(24)]}
                elapsed, body, error = client.tool(tool, **job)
                assert not error, (name, label, body[-500:])
                fingerprint = check(body)
                if fingerprint is not None:
                    if expected_fingerprint is None:
                        expected_fingerprint = fingerprint
                    assert fingerprint == expected_fingerprint, (name, label, fingerprint)
                if trial:
                    data[label].append(elapsed)
                else:
                    first[label] = elapsed  # the warm-up call, kept apart: it pays for cold caches
        result = {
            label: {"first_ms": round(first[label], 2),
                    "p50_ms": round(median(samples), 2), "p95_ms": round(quantile(samples, .95), 2),
                    "rounds": n, "samples_ms": [round(v, 2) for v in samples]}
            for label, samples in data.items()
        }
        results[name] = result
        save(results)
        print(json.dumps({"case": name, **{label: {k: v for k, v in metrics.items() if k != "samples_ms"}
                                            for label, metrics in result.items()}}), flush=True)
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", type=Path, default=Path(gettempdir()) / "fastterm-stress-v1")
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path)
    parser.add_argument("--comfyui", type=Path)
    parser.add_argument("--large-project", type=Path, help="A TypeScript checkout with TerminalSession references")
    parser.add_argument("--case", action="append", help="Select a case by name; repeat for multiple")
    parser.add_argument("--rounds", type=int, help="Override the default measured rounds per case")
    parser.add_argument("--json", type=Path, help="Save machine-readable timings and fixture details")
    parser.add_argument("--threads", type=int, help="Set TERM_SEARCH_THREADS for both processes")
    parser.add_argument("--rayon-threads", type=int, help="Set RAYON_NUM_THREADS for both processes")
    parser.add_argument("--candidate-threads", type=int, help="Override TERM_SEARCH_THREADS for the candidate")
    parser.add_argument("--candidate-rayon-threads", type=int, help="Override RAYON_NUM_THREADS for the candidate")
    parser.add_argument("--candidate-native-hash", type=Path, help="Compare Bash hashing against explicit native argv")
    parser.add_argument("--native-worker-baseline", action="store_true", help="Compare the fallback launcher with direct native argv")
    parser.add_argument("--timeout", type=int, default=180, help="Seconds to wait per MCP response")
    args = parser.parse_args()
    if args.rounds is not None and args.rounds < 1:
        parser.error("--rounds must be positive")
    if args.threads is not None:
        os.environ["TERM_SEARCH_THREADS"] = str(args.threads)
    if args.rayon_threads is not None:
        os.environ["RAYON_NUM_THREADS"] = str(args.rayon_threads)
    root = args.fixture.resolve()
    metadata = prepare(root)
    available = cases(root, metadata, args.comfyui, args.large_project)
    selected = {name: available[name] for name in args.case} if args.case else available
    print(json.dumps({"fixture_files": SMALL_FILES + BULK_FILES, "fixture_bytes": metadata["project_bytes"],
                      "threads": args.threads or "default", "rayon_threads": args.rayon_threads or "default",
                      "logical_cores": os.cpu_count(),
                      "fixture_generated_seconds": metadata["generated_seconds"]}), flush=True)
    versions = {"baseline": hashlib.sha256(args.baseline.read_bytes()).hexdigest()}
    if args.candidate:
        versions["candidate"] = hashlib.sha256(args.candidate.read_bytes()).hexdigest()

    def save(results):
        if args.json:
            args.json.write_text(json.dumps({
                "fixture": metadata, "executable_sha256": versions,
                "threads": args.threads, "candidate_threads": args.candidate_threads,
                "rayon_threads": args.rayon_threads, "candidate_rayon_threads": args.candidate_rayon_threads,
                "candidate_native_hash": str(args.candidate_native_hash) if args.candidate_native_hash else None,
                "native_worker_baseline": args.native_worker_baseline, "results": results,
            }, indent=2) + "\n", encoding="utf-8")

    from contextlib import ExitStack
    with ExitStack() as stack:
        base_env = os.environ.copy()
        if args.native_worker_baseline:
            base_env["TERM_NATIVE_WORKER"] = "1"
        clients = [("baseline", stack.enter_context(Client([args.baseline.resolve()], args.timeout, base_env)))]
        if args.candidate:
            env = os.environ.copy()
            if args.candidate_threads:
                env["TERM_SEARCH_THREADS"] = str(args.candidate_threads)
            if args.candidate_rayon_threads:
                env["RAYON_NUM_THREADS"] = str(args.candidate_rayon_threads)
            clients.append(("candidate", stack.enter_context(Client([args.candidate.resolve()], args.timeout, env))))
        for _, client in clients:
            client.initialize()
        run_cases(clients, selected, args.rounds, save, args.candidate_native_hash, args.native_worker_baseline)


if __name__ == "__main__":
    main()

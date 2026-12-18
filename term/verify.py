"""Check the five MCP tools and benchmark the release server over local stdio."""

import argparse
import hashlib
import json
import os
from pathlib import Path
from queue import Queue
import re
import shlex
from shutil import which
from statistics import median
from subprocess import PIPE, Popen, TimeoutExpired, check_output
import sys
from tempfile import TemporaryDirectory
from threading import Thread
from time import monotonic, perf_counter, sleep


class Client:
    def __init__(self, command, timeout=25, env=None):
        self.started = perf_counter()
        self.timeout = timeout
        self.process = Popen(command, stdin=PIPE, stdout=PIPE, env=env)
        self.id = 0
        self.lines = Queue()
        Thread(target=self.drain, daemon=True).start()

    def drain(self):
        for line in self.process.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def request(self, method, params=None):
        self.id += 1
        data = {"jsonrpc": "2.0", "id": self.id, "method": method}
        if params is not None:
            data["params"] = params
        start = perf_counter()
        self.process.stdin.write(json.dumps(data).encode() + b"\n")
        self.process.stdin.flush()
        line = self.lines.get(timeout=self.timeout)
        elapsed = (perf_counter() - start) * 1000
        if line is None:
            raise RuntimeError(f"Server exited: {self.process.args!r}")
        response = json.loads(line)
        assert response["id"] == self.id and "error" not in response, response
        return elapsed, response["result"]

    def initialize(self):
        _, info = self.request("initialize", {"protocolVersion": "2025-11-25", "capabilities": {},
                              "clientInfo": {"name": "fastterm-verification", "version": "1"}})
        elapsed = (perf_counter() - self.started) * 1000
        assert info["protocolVersion"] == "2025-11-25", info
        self.process.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
        self.process.stdin.flush()
        return elapsed

    def tool(self, name, **args):
        elapsed, result = self.request("tools/call", {"name": name, "arguments": args})
        return elapsed, result["content"][0]["text"], result.get("isError", False)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=4)
        except TimeoutExpired:
            self.process.kill()
            self.process.wait()


def verify(command):
    with TemporaryDirectory(prefix="fastterm verification '") as temp, Client(command) as client:
        root = Path(temp)
        client.initialize()
        _, data = client.request("tools/list")
        assert {tool["name"] for tool in data["tools"]} == {"run", "grep", "glob", "tree", "outline"}

        def call(name, expected_error=False, **options):
            _, body, error = client.tool(name, **options)
            assert expected_error == error, body
            return body

        def run(command, shell="bash", error=False, **options):
            return call("run", error, command=command, shell=shell, raw=True, **options)

        run("export FT_CHECK_TOKEN='a b'; ft_func() { printf '%s' \"$FT_CHECK_TOKEN\"; }", cwd=temp)
        assert run("ft_func").splitlines()[0] == "a b"
        assert run("printf '%s\\n' '雨季'\nprintf '%s' \"it's fine\"").splitlines()[:2] == ["雨季", "it's fine"]
        assert "[exit 7" in run("(exit 7)", error=True)
        assert "[exit 0" in run("true")
        assert "unset" in run('test -z "$FT_CHECK_TOKEN" && printf "unset"', restart=True)

        run("$env:FT_CHECK_PS = 'ps state'; function ft_ps { $env:FT_CHECK_PS }", shell="pwsh", cwd=temp)
        assert run("ft_ps", shell="pwsh").splitlines()[0] == "ps state"
        assert temp.lower() in run("(Get-Location).Path", shell="pwsh").lower()
        assert "雨季" in run("Write-Output '雨季'", shell="pwsh")
        assert "missing-check" in run("throw 'missing-check'", shell="pwsh", error=True)
        assert "[exit 0" in run("Write-Output 'after error'", shell="pwsh")
        external_exit = "& cmd.exe /d /c 'exit 7'" if os.name == "nt" else "& /bin/sh -c 'exit 7'"
        assert "[exit 7" in run(external_exit, shell="pwsh", error=True)
        body = run("Write-Host 'first'; [pscustomobject]@{Name='sample'; Count=3} | Format-Table", shell="pwsh")
        assert body.index("first") < body.index("sample") and "\x1b" not in body, body
        body = run("Write-Error 'non-terminating'; Write-Output 'still here'", shell="pwsh", error=True)
        assert "non-terminating" in body and "still here" in body and "CLIXML" not in body, body

        body = call("run", raw=True, cwd=temp, commands=[
            "export FT_BATCH='isolated'; printf '%s' \"$FT_BATCH\"",
            {"command": 'test -z "$FT_BATCH" && printf clean', "shell": "bash"},
            {"command": "Write-Output 'pwsh batch'", "shell": "pwsh"},
        ])
        assert all(f"{s}\n[exit 0" in body for s in ("isolated", "clean", "pwsh batch")), body

        marker = root / "unexpected"
        assert "timed out" in run("(sleep 0.8; printf 'leaked' > unexpected) & wait", cwd=temp, timeout_ms=150, error=True)
        assert "alive" in run("printf 'alive'")
        sleep(0.9)
        assert not marker.exists(), marker
        assert "timed out" in run("Start-Sleep -Seconds 2", shell="pwsh", timeout_ms=150, error=True)
        assert "ps alive" in run("Write-Output 'ps alive'", shell="pwsh")
        python = sys.executable
        tricky = ["literal & | argument", "", "trailing\\", 'double\\"quote', "雨季"]
        body = call("run", cwd=temp, commands=[
            {"argv": [python, "-c", "import json,pathlib,sys; print(pathlib.Path.cwd().name); print(json.dumps(sys.argv[1:]))", *tricky]},
            {"argv": [python, "-c", "print('native batch')"]},
        ])
        assert root.name in body and json.dumps(tricky) + "\n[exit 0" in body and "native batch\n[exit 0" in body, body
        body = call("run", True, cwd=temp, commands=[{"argv": [python, "-c", "raise SystemExit(7)"]}])
        assert "[exit 7" in body, body
        body = call("run", True, cwd=temp, timeout_ms=250, commands=[
            {"argv": [python, "-c", "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c',"
                      "'import time; from pathlib import Path; time.sleep(0.6); Path(\"native-leak\").touch()']); time.sleep(2)"]},
        ])
        assert "timed out" in body, body
        sleep(0.7)
        assert not (root / "native-leak").exists()

        fixture = {
            ".git/HEAD": "ref: refs/heads/test\n",
            ".gitignore": "ignored.py\n",
            "ignored.py": "def load_ignored():\n",
            "node_modules/dep.js": "const dependency = 1;\n",
            "src/one.py": "before\ndef load_one():\n    return 1\n",
            ".two.py": "before\nDEF LOAD_TWO():\n    return 2\n",
            "guide.md": "# Heading\n\n~~~\n# Not a heading\n~~~\n## Detail\n",
        }
        for name, content in fixture.items():
            p = root / name
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content, encoding="utf-8")
        os.utime(root / ".two.py", (1_750_000_000, 1_750_000_000))
        run("true", cwd=temp)
        body = call("grep", pattern="def load", type="py")
        assert "/src/one.py" in body and "/.two.py" not in body and "ignored.py" not in body, body
        body = call("grep", pattern="def load", type="py", **{"-i": True})
        assert "/src/one.py" in body and "/.two.py" in body and "[2 files" in body, body
        content = call("grep", pattern="def load", type="py", output_mode="content", **{"-C": 1})
        assert "/src/one.py-1-before" in content and "/src/one.py:2:def load_one" in content and "-3-    return 1" in content, content
        content = call("grep", path=str(root / "src" / "one.py"), pattern="before.*return", multiline=True, output_mode="content", **{"-n": False})
        assert ":before" in content and ":    return 1" in content and ":1:before" not in content, content
        body = call("grep", pattern="return", output_mode="count", queries=[{"glob": "**/*.py"}, {"glob": "*.md"}])
        assert "### [1]" in body and "one.py:1" in body and "### [2]" in body and "No matches" in body, body
        body = call("grep", pattern="return", glob="*.py", offset=1, head_limit=1)
        assert "[2 files" in body and len(body.splitlines()) == 2, body
        first_page = call("grep", pattern="return", glob="*.py", head_limit=1)
        assert first_page.splitlines()[0] != body.splitlines()[0]
        assert call("grep", pattern="return", glob="*.py", offset=1, head_limit=1).splitlines()[0] == body.splitlines()[0]
        shared = call("grep", type="py", queries=[{"pattern": "def load", "-i": True}, {"pattern": "return"}])
        assert shared.count("[2 files") == 2 and "ignored.py" not in shared, shared
        (root / "utf8.txt").write_text("first\nfastterm_encoding Ö\nlast\n", encoding="utf-8-sig", newline="\n")
        (root / "utf16.txt").write_text("first\nfastterm_encoding Ö\nlast\n", encoding="utf-16", newline="\n")
        (root / "binary.txt").write_bytes(b"\x00fastterm_encoding\n")
        shared = call("grep", glob="*.txt", queries=[
            {"pattern": "^fastterm_encoding Ö$"},
            {"pattern": "first.*last", "multiline": True},
        ])
        assert shared.count("[2 files") == 2 and "binary.txt" not in shared, shared
        (root / "utf8.txt").write_text("first\nfastterm_different\nlast\n", encoding="utf-8")
        changed = call("grep", glob="*.txt", queries=[{"pattern": "fastterm_encoding"}, {"pattern": "fastterm_different"}])
        assert changed.count("[1 files") == 2, changed
        body = call("glob", pattern="*.py")
        assert ".two.py" in body and "ignored.py" not in body and "one.py" not in body, body
        body = call("glob", pattern="**/*.py", offset=1, limit=1)
        assert ".two.py" in body and "[2 files" in body, body
        body = call("glob", path=temp, no_ignore=True, queries=[{"pattern": "*.py"}, {"pattern": "src/*.py"}])
        assert "ignored.py" in body and "/src/one.py" in body, body
        assert "/src/one.py" in call("glob", pattern="src/*.py")
        assert "/src/one.py" in call("grep", pattern="return", glob="src/*.py")
        body = call("tree", path=temp, depth=2)
        assert "src/ (1)" in body and "\n  node_modules/" not in body and "\n  ignored.py" not in body, body
        body = call("outline", paths=[str(root / "guide.md"), str(root / "src" / "one.py")])
        assert "# Heading" in body and "## Detail" in body and "Not a heading" not in body and "def load_one" in body, body
        assert "git version" in call("run", raw=False, command="git --version")
        verify_run_extensions(client, root)
        print("Compatibility passed: all five tools, shell state, direct and background jobs, UTF-8, batch isolation, timeout cleanup, search filters, and pagination.", flush=True)
    for size in ("0", None, "64"):
        verify_cache(command, size)
    print("Content cache & directory snapshots passed (off, default 256 MB, and 64 MB): every change shows up immediately on the next search.", flush=True)


def queued(client, **options):
    elapsed, body, error = client.tool("run", background=True, **options)
    match = re.fullmatch(r"\[job (\d+) · queued\]", body)
    assert not error and match, body
    return elapsed, int(match[1])


def completed(client, job):
    end = monotonic() + 8
    while monotonic() < end:
        _, body, error = client.tool("run", job_id=job)
        if body != f"[job {job} · pending]":
            return body, error
        assert not error, body
        sleep(0.02)
    raise AssertionError(f"Job {job} still pending")


def verify_run_extensions(client, root):
    (root / "spaced file.txt").write_bytes("first\n雨季\nlast".encode())
    (root / "large file.txt").write_bytes(b"skip\nLARGE-HEAD\n" + b"x" * 120_000 + b"\nLARGE-TAIL\n")

    def direct(command, error=False, **options):
        _, body, actual = client.tool("run", command=command, shell="direct", cwd=str(root), **options)
        assert error == actual, body
        return body

    assert "spaced file.txt" in direct("ls") and ".two.py" not in direct("ls")
    assert ".two.py" in direct("la") and "\t.two.py" in direct("ls -la")
    assert direct("echo 'hello direct'").startswith("hello direct\n[exit 0")
    assert direct("echo -n compact").startswith("compact\n[exit 0")
    assert direct('wc -l "spaced file.txt"').startswith('2\tspaced file.txt\n[exit 0')
    h_spaced = hashlib.sha256((root / "spaced file.txt").read_bytes()).hexdigest()
    h_large = hashlib.sha256((root / "large file.txt").read_bytes()).hexdigest()
    assert direct('sha256sum "spaced file.txt"').startswith(f"{h_spaced}  spaced file.txt\n[exit 0")
    assert direct('sha256sum -b "spaced file.txt"').startswith(f"{h_spaced}  spaced file.txt\n[exit 0")
    assert direct('sha256sum "spaced file.txt" "large file.txt"').startswith(
        f"{h_spaced}  spaced file.txt\n{h_large}  large file.txt\n[exit 0"
    )
    assert "Unsupported sha256sum option" in direct('sha256sum -z "spaced file.txt"', error=True)
    assert "expected a regular file" in direct("sha256sum src", error=True)
    assert "/git" in direct("which git").lower()
    assert direct('cat "spaced file.txt"').startswith("first\n雨季\nlast\n")
    assert direct("head -n 2 'spaced file.txt'").startswith("first\n雨季\n[exit")
    assert direct("tail -n 2 'spaced file.txt'").startswith("雨季\nlast\n[exit")
    assert direct("tail -n 1 'large file.txt'").startswith("LARGE-TAIL\n[exit")
    for command in ("head -2 'spaced file.txt'", "head -n2 'spaced file.txt'"):
        assert direct(command).startswith("first\n雨季\n[exit"), command
    assert direct("tail -2 'spaced file.txt'").startswith("雨季\nlast\n[exit")
    assert direct("tail -n +2 'spaced file.txt'").startswith("雨季\nlast\n[exit")
    assert direct("tail -n +9 'spaced file.txt'").startswith("[exit 0")
    assert "line count" in direct("head -n x 'spaced file.txt'", error=True)
    if os.name == "nt":
        drive = str(root)[0].lower()
        msys = "/" + drive + str(root)[2:].replace("\\", "/")
        assert "spaced file.txt" in direct(f'ls "{msys}"')
        assert direct(f'cat "{msys}/spaced file.txt"').startswith("first\n")
        assert "Git Bash paths" in direct("ls /tmp", error=True)
    for command in ('cat "large file.txt"', 'tail -n 3 "large file.txt"'):
        body = direct(command)
        assert "LARGE-HEAD" in body and "bytes omitted" in body and "LARGE-TAIL" in body, body
        assert body.startswith("LARGE-HEAD\n" if command.startswith("tail") else "skip\n"), body
    assert "expected a regular file" in direct("cat src", error=True)
    assert "shell syntax" in direct("ls | cat", error=True)
    assert "timed out" in direct("ls", error=True, timeout_ms=0)
    if hasattr(os, "mkfifo"):
        os.mkfifo(root / "fifo")
        assert "expected a regular file" in direct("cat fifo", error=True)
    _, body, error = client.tool("run", cwd=str(root), argv=[sys.executable, "-c", "print('direct argv')"])
    assert not error and body.startswith("direct argv\n[exit"), body
    _, body, error = client.tool("run", cwd=str(root), raw=True, shell="direct", commands=[
        'cat "spaced file.txt"', {"shell": "bash", "command": "printf bash"}, {"argv": [sys.executable, "-c", "print('argv')"]},
    ])
    assert not error and all(word in body for word in ("雨季", "\nbash\n[exit", "\nargv\n[exit")), body

    # commands with chain: true run sequentially in order and short-circuit on the first failure.
    _, body, error = client.tool("run", cwd=str(root), raw=True, chain=True, commands=[
        {"argv": [sys.executable, "-c", "from pathlib import Path; Path('chain.txt').write_text('step1\\n', encoding='utf-8'); print('c1')"]},
        {"argv": [sys.executable, "-c", "from pathlib import Path; p = Path('chain.txt'); assert p.read_text(encoding='utf-8') == 'step1\\n'; p.write_text('step1\\nstep2\\n', encoding='utf-8'); print('c2')"]},
        {"shell": "direct", "command": "cat chain.txt"},
    ])
    assert not error and all(tok in body for tok in ("### [1]", "### [2]", "### [3]", "step1\nstep2\n[exit 0")), body
    _, body, error = client.tool("run", cwd=str(root), raw=True, chain=True, commands=[
        {"shell": "direct", "command": "echo chain_ok"},
        {"argv": [sys.executable, "-c", "raise SystemExit(5)"]},
        {"argv": [sys.executable, "-c", "from pathlib import Path; Path('chain-should-not-run').touch()"]},
        {"shell": "direct", "command": "echo chain_never"},
    ])
    assert error and "### [1]" in body and "### [2]" in body and "[exit 5" in body, body
    assert "### [3]" not in body and "### [4]" not in body and "chain_never" not in body, body
    assert "[chain stopped after step 2 failed; 2 skipped]" in body, body
    assert not (root / "chain-should-not-run").exists(), "chain did not short-circuit on failure"

    # A background shell job runs in its own shell: the persistent shell answers while it is
    # still running, and neither its cd and exports nor its timeout reach the persistent shell.
    _, body, error = client.tool("run", shell="bash", raw=True, command=f"cd {shlex.quote(str(root))}; export FT_KEEP=kept")
    assert not error, body
    _, first = queued(client, shell="bash", raw=True, timeout_ms=8000,
                      command="while [[ ! -f .ft-release ]]; do sleep .05; done; printf first; cd ..; export FT_KEEP=lost")
    start = monotonic()
    _, body, error = client.tool("run", shell="bash", raw=True, command='printf "%s" "$FT_KEEP"')
    assert not error and body.startswith("kept\n[exit") and monotonic() - start < 2, body
    assert client.tool("run", job_id=first)[1] == f"[job {first} · pending]"
    _, body, _ = client.tool("run", job_id=first, wait_ms=100)
    assert body == f"[job {first} · pending]", body
    (root / ".ft-release").touch()
    _, body, error = client.tool("run", job_id=first, wait_ms=6000)
    assert not error and body.startswith("first\n[exit"), body
    _, slow = queued(client, shell="bash", raw=True, timeout_ms=300, command="sleep 5")
    _, body, error = client.tool("run", job_id=slow, wait_ms=6000)
    assert error and "background shell stopped" in body, body
    _, body, error = client.tool("run", shell="bash", raw=True, command='printf "%s %s" "$FT_KEEP" "$PWD"')
    shell_cwd = body.split("\n")[0].split(" ", 1)[-1]
    assert not error and body.startswith("kept ") and Path(shell_cwd).name == root.name, body
    _, job = queued(client, shell="pwsh", command="Write-Output 'PowerShell job'")
    assert completed(client, job)[0].startswith("PowerShell job\n[exit")
    _, job = queued(client, argv=[sys.executable, "-c", "raise SystemExit(7)"])
    body, error = completed(client, job)
    assert error and "[exit 7" in body, body

    # cancel_job_id terminates pending background jobs and their entire process tree without leaked files.
    _, cancel_bash = queued(
        client,
        shell="bash",
        raw=True,
        cwd=str(root),
        command="(sleep 0.6; printf 'leaked' > cancel-leak-bash) & wait",
    )
    _, cancel_native = queued(
        client,
        cwd=str(root),
        argv=[
            sys.executable,
            "-c",
            "import subprocess,sys,time; subprocess.Popen([sys.executable,'-c',"
            "'import time; from pathlib import Path; time.sleep(0.6); Path(\"cancel-leak-native\").touch()']); time.sleep(2)",
        ],
    )
    sleep(0.12)
    _, body, error = client.tool("run", cancel_job_id=cancel_bash)
    assert not error and body == f"[job {cancel_bash} · cancelled]", body
    _, body, error = client.tool("run", job_id=cancel_bash)
    assert error and body == f"[job {cancel_bash} · cancelled]", body
    _, body, error = client.tool("run", cancel_job_id=cancel_bash)
    assert not error and body == f"[job {cancel_bash} · already finished]", body
    _, body, error = client.tool("run", cancel_job_id=cancel_native)
    assert not error and body == f"[job {cancel_native} · cancelled]", body
    _, body, error = client.tool("run", cancel_job_id=999_999)
    assert error and "Unknown or expired job" in body, body
    sleep(0.75)
    assert not (root / "cancel-leak-bash").exists(), "cancelled bash job leaked child file"
    assert not (root / "cancel-leak-native").exists(), "cancelled native job leaked child file"


def verify_cache(command, size):
    """Settled files are kept in memory when the cache is on; a change must show up on the very next search."""
    env = dict(os.environ)
    env.pop("TERM_SEARCH_CACHE_MB", None)
    if size:
        env["TERM_SEARCH_CACHE_MB"] = size
    with TemporaryDirectory(prefix="fastterm cache '") as temp, Client(command, env=env) as client:
        client.initialize()
        cache_dir = Path(temp)
        settled = 1_750_000_000
        cached_file = cache_dir / "a.txt"

        def call(name, **options):
            _, body, error = client.tool(name, **options)
            assert not error, body
            return body

        def rewrite(text, keep_time=False):
            cached_file.write_bytes(text.encode())
            if keep_time:
                os.utime(cached_file, (settled, settled))

        def cached(pattern, **options):
            return call("grep", pattern=pattern, path=temp, **options)

        rewrite("fastterm_cache_old\n", keep_time=True)
        assert "[1 files" in cached("fastterm_cache_old") and "[1 files" in cached("fastterm_cache_old")
        rewrite("fastterm_cache_mid\n")  # same size, new time: the size/time check catches it
        assert "[1 files" in cached("fastterm_cache_mid") and "No matches" in cached("fastterm_cache_old")
        os.utime(cached_file, (settled, settled))
        assert "[1 files" in cached("fastterm_cache_mid")  # stored again
        rewrite("fastterm_cache_new\n", keep_time=True)  # detected by the watcher or Unix change timestamp
        sleep(0.3)
        assert "[1 files" in cached("fastterm_cache_new") and "No matches" in cached("fastterm_cache_mid"), size
        body = cached("fastterm_cache_new", output_mode="content")
        assert "a.txt:1:fastterm_cache_new" in body, body
        body = call("grep", path=temp, queries=[{"pattern": "fastterm_cache_new"}, {"pattern": "fastterm_cache_old"}])
        assert "[1 files" in body and "No matches" in body, body
        (cache_dir / "b.bin").write_bytes(b"fastterm_cache_new\x00")
        os.utime(cache_dir / "b.bin", (settled, settled))
        assert "b.bin" not in cached("fastterm_cache_new") and "b.bin" not in cached("fastterm_cache_new")
        cached_file.unlink()
        assert "No matches" in cached("fastterm_cache_new")

        # Zero-sleep directory rename invalidation across grep, glob, and tree snapshots.
        dir_old = cache_dir / "dir_old"
        dir_old.mkdir()
        mod = dir_old / "mod.py"
        mod.write_text("fastterm_rename_token\n", encoding="utf-8")
        os.utime(mod, (settled, settled))
        for _ in range(2):
            assert "dir_old/mod.py" in cached("fastterm_rename_token")
            assert "dir_old/mod.py" in call("glob", pattern="**/*.py", path=temp)
            assert "dir_old/ (1)" in call("tree", path=temp, depth=2)
        dir_new = cache_dir / "dir_new"
        dir_old.rename(dir_new)
        grep_after = cached("fastterm_rename_token")
        glob_after = call("glob", pattern="**/*.py", path=temp)
        tree_after = call("tree", path=temp, depth=2)
        assert "dir_new/mod.py" in grep_after and "dir_old" not in grep_after, (size, grep_after)
        assert "dir_new/mod.py" in glob_after and "dir_old" not in glob_after, (size, glob_after)
        assert "dir_new/ (1)" in tree_after and "dir_old/" not in tree_after, (size, tree_after)

        # Zero-sleep .gitignore modification invalidation across grep, glob, and tree snapshots.
        (cache_dir / ".git").mkdir()
        (cache_dir / ".git" / "HEAD").write_text("ref: refs/heads/test\n", encoding="ascii")
        gitignore = cache_dir / ".gitignore"
        gitignore.write_text("secret.py\n", encoding="ascii")
        secret = cache_dir / "secret.py"
        visible = cache_dir / "visible.py"
        secret.write_text("fastterm_gitignore_token\n", encoding="utf-8")
        visible.write_text("fastterm_gitignore_token\n", encoding="utf-8")
        os.utime(secret, (settled, settled))
        os.utime(visible, (settled, settled))
        for _ in range(2):
            body = cached("fastterm_gitignore_token")
            assert "visible.py" in body and "secret.py" not in body, (size, body)
            body = call("glob", pattern="*.py", path=temp)
            assert "visible.py" in body and "secret.py" not in body, (size, body)
            body = call("tree", path=temp, depth=2)
            assert "visible.py" in body and "secret.py" not in body, (size, body)
        gitignore.write_text("", encoding="ascii")
        grep_unignored = cached("fastterm_gitignore_token")
        glob_unignored = call("glob", pattern="*.py", path=temp)
        tree_unignored = call("tree", path=temp, depth=2)
        assert "secret.py" in grep_unignored and "visible.py" in grep_unignored, (size, grep_unignored)
        assert "secret.py" in glob_unignored and "visible.py" in glob_unignored, (size, glob_unignored)
        assert "secret.py" in tree_unignored and "visible.py" in tree_unignored, (size, tree_unignored)
        gitignore.write_text("visible.py\n", encoding="ascii")
        grep_swapped = cached("fastterm_gitignore_token")
        glob_swapped = call("glob", pattern="*.py", path=temp)
        tree_swapped = call("tree", path=temp, depth=2)
        assert "secret.py" in grep_swapped and "visible.py" not in grep_swapped, (size, grep_swapped)
        assert "secret.py" in glob_swapped and "visible.py" not in glob_swapped, (size, glob_swapped)
        assert "secret.py" in tree_swapped and "visible.py" not in tree_swapped, (size, tree_swapped)


def report(name, samples):
    print(json.dumps({"test": name, "ms": {k: round(median(v), 2) for k, v in samples.items()}}), flush=True)


def report_latency(name, samples):
    def stats(values):
        ordered = sorted(values)
        return {"p50": round(median(ordered), 2), "p95": round(ordered[(len(ordered) * 95 + 99)//100 - 1], 2)}
    print(json.dumps({"case": name, "stdio_ms": {key: stats(values) for key, values in samples.items()}}), flush=True)


def benchmark_run(previous, current):
    with TemporaryDirectory(prefix="fastterm latency ") as temp, Client(previous) as old, Client(current) as new:
        (Path(temp) / "sample.txt").write_bytes(b"sample\nsecond\n")
        (Path(temp) / ".hidden").touch()
        for client in (old, new):
            client.initialize()

        for name, before, after in [
            ("Bash transport", ("bash", "printf ok"), ("bash", "printf ok")),
            ("Bash ls -> direct ls", ("bash", "ls"), ("direct", "ls")),
            ("Bash ls -a -> direct la", ("bash", "ls -a"), ("direct", "la")),
            ("Bash cat -> direct cat", ("bash", "cat sample.txt"), ("direct", "cat sample.txt")),
            ("Bash head -> direct head", ("bash", "head -n 1 sample.txt"), ("direct", "head -n 1 sample.txt")),
            ("PowerShell transport", ("pwsh", "'ok'"), ("pwsh", "'ok'")),
        ]:
            samples = {"baseline": [], "candidate": []}
            pair = (("baseline", old, before), ("candidate", new, after))
            for i in range(33):
                outputs = []
                for label, client, (shell, command) in (pair if i % 2 == 0 else pair[::-1]):
                    elapsed, body, error = client.tool("run", command=command, shell=shell, cwd=temp, raw=True)
                    assert not error, body
                    outputs.append(re.sub(r"\n?\[exit 0 · [\d.]+ms\]$", "", body))
                    if i >= 3:
                        samples[label].append(elapsed)
                assert outputs[0] == outputs[1], (name, outputs)
            report_latency(name, samples)

        for name, options in [
            ("Bash", {"shell": "bash", "command": "printf ok", "raw": True}),
            ("PowerShell", {"shell": "pwsh", "command": "'ok'"}),
            ("argv", {"argv": [sys.executable, "-c", "print('ok')"]}),
        ]:
            values = []
            for i in range(33):
                elapsed, job = queued(new, **options)
                assert completed(new, job)[0].startswith("ok\n[exit")
                if i >= 3:
                    values.append(elapsed)
            report_latency(f"{name} background acknowledgement", {"candidate": values})


def benchmark_shells(previous, current):
    cold = {"baseline": [], "candidate": []}
    commands = [("baseline", previous), ("candidate", current)]
    for i in range(7):
        for label, executable in (commands if i % 2 == 0 else commands[::-1]):
            start = perf_counter()
            with Client(executable) as client:
                client.initialize()
                _, body, error = client.tool("run", shell="bash", command="printf 'ok\\n'", raw=True)
                cold[label].append((perf_counter() - start) * 1000)
                assert not error and body.startswith("ok\n")
    report("cold start through first Bash command", cold)

    cases = {
        "warm Bash": ("bash", "printf 'ok\\n'"),
        "Bash output (4 KiB)": ("bash", "printf '%04096d' 42"),
        "Bash output (1 MiB)": ("bash", "printf '%01048576d' 42"),
        "warm PowerShell": ("pwsh", "Write-Output 'ok'"),
        "PowerShell object table": (
            "pwsh", "1..4 | ForEach-Object { [pscustomobject]@{Name='name'; Index=$_} } | Format-Table",
        ),
    }
    with Client(previous) as old, Client(current) as new:
        pair = [("baseline", old), ("candidate", new)]
        for _, client in pair:
            client.initialize()
        for name, (shell, command) in cases.items():
            samples = {label: [] for label, _ in pair}
            for i in range(33):
                output = []
                for label, client in (pair if i % 2 == 0 else pair[::-1]):
                    elapsed, body, error = client.tool("run", shell=shell, command=command, raw=True)
                    assert not error, (label, body)
                    output.append(re.sub(r"\n?\[exit 0 · \d+(?:\.\d+)?ms\]$", "", body).strip())
                    if i >= 3:
                        samples[label].append(elapsed)
                assert output[0] == output[1], (name, output)
            report(name, samples)


def benchmark(legacy, current, root):
    cold = {"Bun": [], "Rust": []}
    commands = [("Bun", legacy), ("Rust", current)]
    for i in range(5):
        for label, command in (commands if i % 2 == 0 else commands[::-1]):
            with Client(command) as client:
                cold[label].append(client.initialize())
    report("cold initialize", cold)
    root = root.resolve().as_posix()
    with Client(legacy) as old, Client(current) as new:
        cases = {
            "warm Bash": ("run", {"command": "printf 'ok\\n'", "raw": True}, 15),
            "warm PowerShell": ("run", {"command": "Write-Output 'ok'", "shell": "pwsh", "raw": True}, 15),
            "Bash batch x4": ("run", {"commands": ["printf 'ok\\n'"] * 4, "raw": True}, 7),
            "grep full ComfyUI": ("grep", {"path": root, "pattern": "def load", "glob": "*.py", "head_limit": 500}, 7),
            "glob full ComfyUI": ("glob", {"path": root, "pattern": "**/*.py", "limit": 25}, 7),
            "tree full ComfyUI": ("tree", {"path": root, "depth": 2, "max_lines": 60}, 7),
            "outline ComfyUI": ("outline", {"paths": [f"{root}/comfy/sd.py"]}, 11),
        }
        pair = [("Bun", old), ("Rust", new)]
        for _, client in pair:
            client.initialize()
        for name, (tool, params, rounds) in cases.items():
            samples = {"Bun": [], "Rust": []}
            for i in range(rounds + 1):
                responses = []
                for label, client in (pair if i % 2 == 0 else pair[::-1]):
                    elapsed, text, error = client.tool(tool, **params)
                    assert not error, (name, label, text)
                    responses.append(text)
                    if i:
                        samples[label].append(elapsed)
                if tool == "grep":
                    paths = [sorted(s.splitlines()[:-1]) for s in responses]
                    assert paths[0] == paths[1] and paths[0], paths
                elif tool in {"tree", "glob"}:
                    counts = [re.search(r"(\d+) files", s)[1] for s in responses]
                    assert counts[0] == counts[1], counts
                elif tool == "run":
                    assert all(s.count("ok\n[exit 0") == len(params.get("commands", [0])) for s in responses), responses
            report(name, samples)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    executable = "fastterm-rust.exe" if os.name == "nt" else "fastterm-rust"
    parser.add_argument("--exe", type=Path, default=Path(__file__).parent / "target/release" / executable)
    parser.add_argument("--benchmark", type=Path)
    parser.add_argument("--benchmark-run", type=Path, help="Compare command latency against a baseline executable")
    parser.add_argument("--compare-shell", type=Path, help="Compare against another FastTerm executable")
    args = parser.parse_args()
    current = [args.exe.resolve()]
    verify(current)
    if args.benchmark_run:
        benchmark_run([args.benchmark_run.resolve()], current)
    if args.compare_shell:
        benchmark_shells([args.compare_shell.resolve()], current)
    if args.benchmark:
        bun = which("bun")
        if bun is None:
            parser.error("Bun is required to benchmark the previous server.")
        if Path(bun).suffix.lower() in {".cmd", ".bat"}:
            # npm's shim runs through cmd.exe, whose output can break the JSON stream; time the real executable.
            bun = check_output([bun, "-e", "process.stdout.write(process.execPath)"], text=True).splitlines()[-1]
        benchmark([bun, Path(__file__).with_name("server.ts").resolve()], current, args.benchmark)


if __name__ == "__main__":
    main()

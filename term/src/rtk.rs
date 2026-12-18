//! Zero-spawn in-process RTK command rewriter.
//!
//! Replaces synchronous `rtk.exe rewrite <cmd>` process spawns (~75-570 ms per miss)
//! with an O(N) quote-aware whitelist rewriter (< 2 microseconds) while preserving
//! `rtk <subcommand>` output compression and full chain (`&&`, `||`, `;`, `|`) support.

pub fn rewrite_command(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() || command.contains('\n') || command.contains('\r') {
        return None;
    }

    let segments = split_chain(command)?;
    let mut out = String::with_capacity(command.len() + 16);
    let mut changed = false;

    for (seg, sep) in segments {
        if let Some(rewritten) = rewrite_segment(seg) {
            out.push_str(&rewritten);
            changed = true;
        } else {
            out.push_str(seg);
        }
        out.push_str(sep);
    }

    changed.then_some(out)
}

/// Split top-level `&&`, `||`, `;`, `|` outside quotes.
/// Rejects redirects (`<`, `>`), command substitutions (`$(`, `` ` ``), subshells (`(`, `)`, `{`, `}`),
/// and single background `&` so complex shell constructs always execute untouched.
fn split_chain(src: &str) -> Option<Vec<(&str, &str)>> {
    let bytes = src.as_bytes();
    let mut res = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }

        match b {
            b'\'' | b'"' => {
                quote = Some(b);
                i += 1;
            }
            b'\\' => {
                i += if i + 1 < bytes.len() { 2 } else { 1 };
            }
            b'`' | b'<' | b'>' | b'(' | b')' | b'{' | b'}' => return None,
            b'$' if bytes.get(i + 1) == Some(&b'(') => return None,
            b'&' => {
                if bytes.get(i + 1) == Some(&b'&') {
                    res.push((&src[start..i], "&&"));
                    i += 2;
                    start = i;
                } else {
                    return None;
                }
            }
            b'|' => {
                if bytes.get(i + 1) == Some(&b'|') {
                    res.push((&src[start..i], "||"));
                    i += 2;
                    start = i;
                } else {
                    res.push((&src[start..i], "|"));
                    i += 1;
                    start = i;
                }
            }
            b';' => {
                res.push((&src[start..i], ";"));
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }

    if quote.is_some() {
        return None;
    }
    res.push((&src[start..], ""));
    Some(res)
}

struct Token<'a> {
    raw: &'a str,
    start: usize,
}

fn tokenize_spans(seg: &str) -> Vec<Token<'_>> {
    let bytes = seg.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let t_start = i;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
            } else {
                if matches!(b, b' ' | b'\t') {
                    break;
                }
                if matches!(b, b'\'' | b'"') {
                    quote = Some(b);
                } else if b == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                }
                i += 1;
            }
        }
        tokens.push(Token {
            raw: &seg[t_start..i],
            start: t_start,
        });
    }
    tokens
}

fn is_env_assign(tok: &str) -> bool {
    let Some((k, _)) = tok.split_once('=') else {
        return false;
    };
    let mut chars = k.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn has_meta_flag(args: &[Token<'_>]) -> bool {
    args.iter()
        .any(|t| matches!(t.raw, "--version" | "-V" | "--help" | "-h" | "help" | "version"))
}

fn rewrite_segment(seg: &str) -> Option<String> {
    let tokens = tokenize_spans(seg);
    if tokens.is_empty() {
        return None;
    }

    let mut cmd_idx = 0usize;
    while cmd_idx < tokens.len() && is_env_assign(tokens[cmd_idx].raw) {
        cmd_idx += 1;
    }
    if cmd_idx >= tokens.len() {
        return None;
    }

    let cmd = tokens[cmd_idx].raw;
    // Do not rewrite explicit paths, variable expansions, or already-rewritten rtk commands
    if cmd == "rtk" || cmd.contains('/') || cmd.contains('\\') || cmd.contains('$') {
        return None;
    }

    let rest = &tokens[cmd_idx + 1..];
    if has_meta_flag(rest) {
        return None;
    }

    let prefix = &seg[..tokens[cmd_idx].start];
    let tail_from = |idx: usize| -> &str {
        if idx < tokens.len() {
            &seg[tokens[idx].start..]
        } else {
            ""
        }
    };

    let replacement: String = match cmd {
        // Direct proxy commands (note: `grep` is intentionally excluded because `rtk grep` breaks `{m,n}` regex quantifiers)
        "ls" | "tree" | "find" | "rg" | "ast-grep" | "diff" | "wc" | "curl" | "wget"
        | "pytest" | "mypy" | "tsc" | "prettier" | "jest" | "playwright" | "prisma" | "psql"
        | "aws" | "bunx" => format!("rtk {}", &seg[tokens[cmd_idx].start..]),

        // Renamed / normalized subcommands in RTK 1.2.x
        "eslint" => {
            let tail = tail_from(cmd_idx + 1);
            if tail.is_empty() {
                "rtk lint".into()
            } else {
                format!("rtk lint {tail}")
            }
        }
        "vitest" => {
            let next_idx = if rest.first().is_some_and(|t| t.raw == "run") {
                cmd_idx + 2
            } else {
                cmd_idx + 1
            };
            let tail = tail_from(next_idx);
            if tail.is_empty() {
                "rtk vitest".into()
            } else {
                format!("rtk vitest {tail}")
            }
        }
        "next" => {
            if rest.first().is_some_and(|t| t.raw == "build") {
                let tail = tail_from(cmd_idx + 2);
                if tail.is_empty() {
                    "rtk next".into()
                } else {
                    format!("rtk next {tail}")
                }
            } else {
                return None;
            }
        }
        "npx" => {
            let pkg = rest.first()?.raw;
            let tail = tail_from(cmd_idx + 2);
            let mapped = match pkg {
                "tsc" => "tsc",
                "eslint" => "lint",
                "prisma" => "prisma",
                "vitest" => "vitest",
                "playwright" => "playwright",
                "prettier" => "prettier",
                "jest" => "jest",
                _ => return None,
            };
            if tail.is_empty() {
                format!("rtk {mapped}")
            } else {
                format!("rtk {mapped} {tail}")
            }
        }

        // Subcommand-whitelisted tools
        "git" => {
            let sub = find_git_subcommand(rest)?;
            if matches!(
                sub,
                "status"
                    | "diff"
                    | "log"
                    | "commit"
                    | "push"
                    | "pull"
                    | "fetch"
                    | "branch"
                    | "checkout"
                    | "switch"
                    | "add"
                    | "stash"
                    | "show"
                    | "merge"
                    | "rebase"
                    | "cherry-pick"
                    | "reset"
                    | "tag"
                    | "remote"
                    | "worktree"
                    | "clone"
                    | "init"
            ) {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "gh" => {
            let sub = first_subcommand(rest)?;
            if matches!(
                sub,
                "pr" | "issue" | "run" | "api" | "repo" | "release" | "workflow"
            ) {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "cargo" => {
            let sub = first_subcommand_skip_plus(rest)?;
            if matches!(
                sub,
                "build"
                    | "b"
                    | "test"
                    | "t"
                    | "check"
                    | "c"
                    | "clippy"
                    | "fmt"
                    | "bench"
                    | "install"
                    | "nextest"
            ) {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "npm" => {
            if first_subcommand(rest) == Some("run") {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "pnpm" => {
            let sub = first_subcommand(rest)?;
            if matches!(
                sub,
                "install" | "i" | "add" | "outdated" | "list" | "ls" | "audit" | "up" | "update"
            ) {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "bun" => {
            let sub = first_subcommand(rest)?;
            if matches!(sub, "test" | "run" | "install" | "add" | "remove" | "x") {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "ruff" => {
            let sub = first_subcommand(rest)?;
            if matches!(sub, "check" | "format") {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "pip" => {
            let sub = first_subcommand(rest)?;
            if matches!(
                sub,
                "list" | "install" | "uninstall" | "outdated" | "show" | "check" | "freeze"
            ) {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "uv" => {
            let sub = first_subcommand(rest)?;
            if matches!(sub, "run" | "pip") {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "docker" => {
            let sub = first_subcommand(rest)?;
            if matches!(
                sub,
                "ps" | "images"
                    | "logs"
                    | "compose"
                    | "inspect"
                    | "build"
                    | "exec"
                    | "stats"
                    | "network"
                    | "volume"
            ) {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "kubectl" => {
            let sub = first_subcommand(rest)?;
            if matches!(
                sub,
                "get" | "logs" | "describe" | "top" | "apply" | "delete" | "rollout"
            ) {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "go" => {
            let sub = first_subcommand(rest)?;
            if matches!(sub, "test" | "build" | "vet") {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        "dotnet" => {
            let sub = first_subcommand(rest)?;
            if matches!(sub, "build" | "restore" | "format") {
                format!("rtk {}", &seg[tokens[cmd_idx].start..])
            } else {
                return None;
            }
        }
        _ => return None,
    };

    Some(format!("{prefix}{replacement}"))
}

fn first_subcommand<'a>(args: &'a [Token<'a>]) -> Option<&'a str> {
    args.iter().find(|t| !t.raw.starts_with('-')).map(|t| t.raw)
}

fn first_subcommand_skip_plus<'a>(args: &'a [Token<'a>]) -> Option<&'a str> {
    args.iter()
        .find(|t| !t.raw.starts_with('-') && !t.raw.starts_with('+'))
        .map(|t| t.raw)
}

fn find_git_subcommand<'a>(args: &'a [Token<'a>]) -> Option<&'a str> {
    let mut i = 0usize;
    while i < args.len() {
        let s = args[i].raw;
        if matches!(s, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") {
            i += 2;
            continue;
        }
        if s.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(s);
    }
    None
}

/// Quote-aware check for whether a Bash command is strictly stateless and safe
/// to recycle a pooled worker shell after execution (No Guess whitelist).
pub(crate) fn is_bash_stateless(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty()
        || command.contains('\n')
        || command.contains('\r')
        || command.contains('\0')
    {
        return false;
    }
    let Some(segments) = split_chain_recycle(command) else {
        return false;
    };
    for seg in segments {
        let tokens = tokenize_spans(seg);
        if tokens.is_empty() {
            continue;
        }
        // Reject any leading env assignment (`FOO=1 cmd` or bare `FOO=1`)
        if is_env_assign(tokens[0].raw) {
            return false;
        }
        let cmd = tokens[0].raw;
        // Reject dynamic command names, expansions, quotes, or explicit paths
        if cmd.contains('$')
            || cmd.contains('\'')
            || cmd.contains('"')
            || cmd.contains('\\')
            || cmd.contains('/')
            || cmd.contains('=')
        {
            return false;
        }
        // Strict whitelist of pure/external commands that cannot mutate parent shell state
        let allowed = matches!(
            cmd,
            "printf"
                | "echo"
                | "true"
                | "false"
                | "test"
                | "["
                | "pwd"
                | "ls"
                | "cat"
                | "head"
                | "tail"
                | "wc"
                | "cut"
                | "sort"
                | "uniq"
                | "tr"
                | "grep"
                | "egrep"
                | "fgrep"
                | "rg"
                | "sed"
                | "awk"
                | "find"
                | "stat"
                | "file"
                | "diff"
                | "cmp"
                | "comm"
                | "tee"
                | "xargs"
                | "basename"
                | "dirname"
                | "realpath"
                | "readlink"
                | "which"
                | "env"
                | "printenv"
                | "id"
                | "whoami"
                | "uname"
                | "date"
                | "sleep"
                | "seq"
                | "yes"
                | "od"
                | "hexdump"
                | "xxd"
                | "base64"
                | "sha256sum"
                | "sha1sum"
                | "sha512sum"
                | "md5sum"
                | "cksum"
                | "b2sum"
                | "git"
                | "gh"
                | "cargo"
                | "rustc"
                | "rustup"
                | "python"
                | "python3"
                | "py"
                | "node"
                | "npm"
                | "npx"
                | "pnpm"
                | "yarn"
                | "bun"
                | "bunx"
                | "deno"
                | "go"
                | "java"
                | "javac"
                | "mvn"
                | "gradle"
                | "dotnet"
                | "cmake"
                | "ninja"
                | "make"
                | "gcc"
                | "g++"
                | "clang"
                | "clang++"
                | "pytest"
                | "ruff"
                | "mypy"
                | "tsc"
                | "eslint"
                | "prettier"
                | "vitest"
                | "jest"
                | "playwright"
                | "docker"
                | "kubectl"
                | "curl"
                | "wget"
                | "tar"
                | "gzip"
                | "unzip"
                | "zip"
                | "rtk"
                | "jq"
                | "yq"
                | "tree"
                | "du"
                | "df"
                | "ps"
                | "mkdir"
                | "touch"
                | "cp"
                | "mv"
                | "rm"
                | "ln"
                | "chmod"
        );
        if !allowed {
            return false;
        }
        // `printf -v VAR ...` assigns to a shell variable in Bash!
        if cmd == "printf"
            && tokens[1..]
                .iter()
                .any(|t| t.raw == "-v" || t.raw.starts_with("-v"))
        {
            return false;
        }
    }
    true
}

/// Like `split_chain`, but also allows benign stderr/devnull redirects (`2>&1`, `>/dev/null`, `2>/dev/null`, `</dev/null`)
/// while rejecting all command substitutions, subshells, brace groups, background `&`, and arbitrary redirects.
fn split_chain_recycle(src: &str) -> Option<Vec<&str>> {
    let bytes = src.as_bytes();
    let mut res = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q == b'"' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }

        match b {
            b'\'' | b'"' => {
                quote = Some(b);
                i += 1;
            }
            b'\\' => {
                i += if i + 1 < bytes.len() { 2 } else { 1 };
            }
            b'`' | b'(' | b')' | b'{' | b'}' => return None,
            b'$' if bytes.get(i + 1) == Some(&b'(') => return None,
            b'<' | b'>' => {
                // Allow only exact safe patterns: `2>&1`, `>/dev/null`, `1>/dev/null`, `2>/dev/null`, `</dev/null`
                let tail = &src[i..];
                if tail.starts_with(">&1") && i > 0 && bytes[i - 1] == b'2' {
                    i += 3;
                } else if tail.starts_with(">/dev/null") || tail.starts_with("</dev/null") {
                    i += 10;
                } else if tail.starts_with("> /dev/null") || tail.starts_with("< /dev/null") {
                    i += 11;
                } else {
                    return None;
                }
            }
            b'&' => {
                if bytes.get(i + 1) == Some(&b'&') {
                    res.push(&src[start..i]);
                    i += 2;
                    start = i;
                } else {
                    return None;
                }
            }
            b'|' => {
                if bytes.get(i + 1) == Some(&b'|') {
                    res.push(&src[start..i]);
                    i += 2;
                    start = i;
                } else {
                    res.push(&src[start..i]);
                    i += 1;
                    start = i;
                }
            }
            b';' => {
                res.push(&src[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }

    if quote.is_some() {
        return None;
    }
    res.push(&src[start..]);
    Some(res)
}

#[cfg(test)]
mod tests {
    use super::{is_bash_stateless, rewrite_command};

    #[test]
    fn bash_stateless_whitelist_blocks_state_leaks() {
        assert!(is_bash_stateless("printf 'task_001\\n'"));
        assert!(is_bash_stateless("sha256sum payload.bin"));
        assert!(is_bash_stateless("test -z \"$FT_BATCH\" && printf clean"));
        assert!(is_bash_stateless("git status -s 2>&1"));
        assert!(!is_bash_stateless("export FOO=1"));
        assert!(!is_bash_stateless("FOO=1 printf ok"));
        assert!(!is_bash_stateless("set -e"));
        assert!(!is_bash_stateless("set -o pipefail"));
        assert!(!is_bash_stateless("read X <<< 1"));
        assert!(!is_bash_stateless("pushd /tmp"));
        assert!(!is_bash_stateless("eval \"export A=1\""));
        assert!(!is_bash_stateless("printf -v LEAK '%s' bad"));
        assert!(!is_bash_stateless("cd /tmp && ls"));
        assert!(!is_bash_stateless("source ./env.sh"));
        assert!(!is_bash_stateless(". ./env.sh"));
        assert!(!is_bash_stateless("echo $(export A=1)"));
    }

    #[test]
    fn rewrites_supported_subcommands_and_chains() {
        assert_eq!(
            rewrite_command("git status -s").as_deref(),
            Some("rtk git status -s")
        );
        assert_eq!(
            rewrite_command("git -C /tmp diff HEAD").as_deref(),
            Some("rtk git -C /tmp diff HEAD")
        );
        assert_eq!(
            rewrite_command("cd /tmp && cargo test --lib").as_deref(),
            Some("cd /tmp && rtk cargo test --lib")
        );
        assert_eq!(
            rewrite_command("FOO=1 eslint src/").as_deref(),
            Some("FOO=1 rtk lint src/")
        );
        assert_eq!(
            rewrite_command("npx tsc --noEmit").as_deref(),
            Some("rtk tsc --noEmit")
        );
        assert_eq!(
            rewrite_command("vitest run").as_deref(),
            Some("rtk vitest")
        );
        assert_eq!(
            rewrite_command("next build").as_deref(),
            Some("rtk next")
        );
    }

    #[test]
    fn skips_unsupported_redirects_meta_flags_and_grep() {
        assert_eq!(rewrite_command("git rev-parse HEAD"), None);
        assert_eq!(rewrite_command("cargo --version"), None);
        assert_eq!(rewrite_command("git status > out.txt"), None);
        assert_eq!(rewrite_command("grep -E 'a{1,3}' file.txt"), None);
        assert_eq!(rewrite_command("rtk git status"), None);
    }
}

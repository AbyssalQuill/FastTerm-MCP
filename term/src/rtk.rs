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

#[cfg(test)]
mod tests {
    use super::rewrite_command;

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

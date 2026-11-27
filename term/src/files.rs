use crate::{Result, number, resolve, search, slash, string};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read,
    path::Path,
    sync::{LazyLock, Mutex},
};

static RULES: LazyLock<HashMap<&'static str, Regex>> = LazyLock::new(|| {
    [
        ("ts", r"^\s*(export\s+)?(default\s+)?(async\s+)?(function\*?\s+\w+|class\s+\w+|interface\s+\w+|type\s+\w+\s*[=<]|enum\s+\w+|(const|let)\s+\w+\s*(:[^=]+)?=\s*(async\s*)?(\([^)]*\)|\w+)\s*=>|namespace\s+\w+)|^\s*(public|private|protected|static|async|readonly|\s)*\w+\s*\([^)]*\)\s*(:\s*[^{]+)?\{\s*$"),
        ("py", r"^\s*(async\s+)?(def|class)\s+\w+"),
        ("java", r"^\s*(public|private|protected|static|final|abstract|synchronized|\s)*(class|interface|enum|record|[\w<>\[\],\s]+\s+\w+\s*\([^;]*\)\s*(throws [\w,\s]+)?\s*\{?)"),
        ("cpp", r"^\s*(template\s*<[^>]*>\s*)?(class|struct|enum|namespace|inline|static|constexpr|[\w:*&<>~]+\s+[\w:~]+\s*\()"),
        ("go", r"^\s*(func|type)\s+"),
        ("rs", r"^\s*(pub(\([^)]*\))?\s+)?(async\s+)?(fn|struct|enum|trait|impl|mod|type|const|static)\s+"),
        ("md", r"^#{1,6}\s+"),
        ("css", r"^\s*[^\s@{}][^{}]*\{\s*$|^@"),
        ("sh", r"^\s*(function\s+\w+|\w+\s*\(\)\s*)\{?\s*$|\bfunction\s+\w+"),
        ("ps1", r"(?i)^\s*(function|filter|class)\s+[\w-]+"),
    ].into_iter().map(|(lang, pattern)| (lang, Regex::new(pattern).unwrap())).collect()
});
static CONTROL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(if|else|for|while|switch|catch|return|do|try|with|elif|except)\b").unwrap()
});

fn outline_file(cwd: &Path, label: &str, limit: usize) -> String {
    let path = resolve(cwd, label);
    let loaded = (|| {
        let file = File::open(&path)?;
        let mut data = Vec::new();
        if file.metadata()?.len() <= 5_000_000 {
            file.take(5_000_001).read_to_end(&mut data)?;
        } else {
            return Ok::<_, std::io::Error>(None);
        }
        Ok((data.len() <= 5_000_000).then_some(data))
    })();
    let data = match loaded {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return format!("{label}: too large"),
        Err(e) => return format!("{label}: {e}"),
    };
    let text = String::from_utf8_lossy(&data);
    let mut head = format!("{label} ({} lines)", text.split('\n').count());
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_lowercase();
    let lang = match ext.as_str() {
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "vue" => "ts",
        "java" | "kt" | "cs" => "java",
        "c" | "h" | "cpp" | "cc" | "cxx" | "hpp" => "cpp",
        "md" | "mdx" => "md",
        "css" | "scss" => "css",
        "psm1" => "ps1",
        s => s,
    };
    let Some(re) = RULES.get(lang) else {
        let ext = if ext.is_empty() {
            "this file".into()
        } else {
            format!(".{ext}")
        };
        return format!("{head}\n  [no outline rules for {ext}; read it with offset/limit]");
    };
    let mut active_fence = None;
    let mut hits = 0;
    for (i, line) in text.lines().enumerate() {
        if hits >= limit {
            break;
        }
        let trimmed = line.trim_start();
        if lang == "md" && (trimmed.starts_with("\x60\x60\x60") || trimmed.starts_with("~~~")) {
            let marker = trimmed.as_bytes()[0];
            if active_fence == Some(marker) {
                active_fence = None;
            } else if active_fence.is_none() {
                active_fence = Some(marker);
            }
            continue;
        }
        if active_fence.is_some()
            || trimmed.is_empty()
            || line.len() > 400
            || (lang != "md"
                && lang != "css"
                && (line.len() - trimmed.len() > 4 || CONTROL.is_match(line)))
        {
            continue;
        }
        if re.is_match(line) {
            let snippet: String = line.trim_end().chars().take(140).collect();
            head.push_str(&format!("\n  {:>5}: {snippet}", i + 1));
            hits += 1;
        }
    }
    if hits == 0 {
        head.push_str("\n  [no symbols found]");
    }
    if hits >= limit {
        head.push_str(&format!("\n  [stopped at {limit} symbols]"));
    }
    head
}

pub fn outline(cwd: &Path, args: &Value) -> Result<String> {
    let paths = args["paths"].as_array().ok_or("Provide a paths array.")?;
    let limit = number(args, "max_symbols", 200).min(10_000);
    let mut output = Vec::with_capacity(paths.len());
    for path in paths {
        output.push(outline_file(
            cwd,
            path.as_str().ok_or("Every path must be a string.")?,
            limit,
        ));
    }
    Ok(output.join("\n\n"))
}

#[derive(Default)]
struct Node {
    count: usize,
    count_here: usize,
    files: Vec<String>,
    extensions: HashMap<String, usize>,
    dirs: HashMap<String, Node>,
}

impl Node {
    fn insert(&mut self, relative: &Path) {
        let mut node = self;
        node.count += 1;
        let mut components = relative.components().peekable();
        while let Some(part) = components.next() {
            let name = part.as_os_str().to_string_lossy().into_owned();
            if components.peek().is_some() {
                node = node.dirs.entry(name).or_default();
                node.count += 1;
            } else {
                node.count_here += 1;
                let ext = Path::new(&name)
                    .extension()
                    .and_then(|s| s.to_str())
                    .map(|s| format!(".{s}"))
                    .unwrap_or_else(|| name.clone());
                *node.extensions.entry(ext).or_default() += 1;
                if node.count_here <= 12 {
                    node.files.push(name);
                } else if node.count_here == 13 {
                    node.files.clear();
                }
            }
        }
    }

    fn merge(&mut self, other: Self) {
        self.count += other.count;
        self.count_here += other.count_here;
        if self.count_here <= 12 {
            self.files.extend(other.files);
        } else {
            self.files.clear();
        }
        for (ext, count) in other.extensions {
            *self.extensions.entry(ext).or_default() += count;
        }
        for (name, node) in other.dirs {
            self.dirs.entry(name).or_default().merge(node);
        }
    }

    fn render(&self, depth: usize, max_depth: usize, out: &mut Vec<String>, max_lines: usize) {
        if out.len() >= max_lines {
            return;
        }
        let indent = "  ".repeat(depth);
        let mut dirs: Vec<_> = self.dirs.iter().collect();
        dirs.sort_unstable_by(|(a, x), (b, y)| y.count.cmp(&x.count).then_with(|| a.cmp(b)));
        for (name, child) in dirs {
            if out.len() >= max_lines {
                return;
            }
            out.push(format!("{indent}{name}/ ({})", child.count));
            if depth < max_depth {
                child.render(depth + 1, max_depth, out, max_lines);
            }
        }
        if self.count_here <= 12 {
            let mut files: Vec<_> = self.files.iter().collect();
            files.sort_unstable();
            for name in files {
                if out.len() >= max_lines {
                    break;
                }
                out.push(format!("{indent}{name}"));
            }
        } else if out.len() < max_lines {
            let mut exts: Vec<_> = self.extensions.iter().collect();
            exts.sort_unstable_by(|(a, x), (b, y)| y.cmp(x).then_with(|| a.cmp(b)));
            let summary: Vec<_> = exts
                .into_iter()
                .map(|(name, count)| format!("{count} {name}"))
                .collect();
            out.push(format!(
                "{indent}[{} files: {}]",
                self.count_here,
                summary.join(", ")
            ));
        }
    }
}

struct TreeShard<'a>(Node, &'a Mutex<Node>);

impl TreeShard<'_> {
    fn visit(&mut self, root: &Path, entry: ignore::DirEntry) {
        if entry.file_type().is_some_and(|kind| kind.is_file())
            && let Ok(relative) = entry.path().strip_prefix(root)
        {
            self.0.insert(relative);
        }
    }
}

impl Drop for TreeShard<'_> {
    fn drop(&mut self) {
        self.1.lock().unwrap().merge(std::mem::take(&mut self.0));
    }
}

pub fn tree(cwd: &Path, args: &Value) -> Result<String> {
    let root = resolve(cwd, string(args, "path")?);
    if !fs::metadata(&root).is_ok_and(|m| m.is_dir()) {
        return Err(format!("Directory not found: {}", slash(&root)));
    }
    let depth = number(args, "depth", 3).min(128);
    let max_lines = number(args, "max_lines", 200).clamp(1, 100_000);
    let top = Mutex::new(Node::default());
    search::walk(&root, &["!node_modules"], false, true)?
        .threads(search::worker_count())
        .build_parallel()
        .run(|| {
            let mut shard = TreeShard(Node::default(), &top);
            let root = &root;
            Box::new(move |entry| {
                if let Ok(entry) = entry {
                    shard.visit(root, entry);
                }
                ignore::WalkState::Continue
            })
        });
    let top = top.into_inner().unwrap();
    let mut out = vec![format!(
        "{}/ ({} files, .gitignore-aware, node_modules/.git skipped)",
        slash(&root).trim_end_matches('/'),
        top.count
    )];
    top.render(1, depth, &mut out, max_lines);
    if out.len() >= max_lines {
        out.push(format!(
            "  [stopped at {max_lines} lines; raise max_lines or narrow path]"
        ));
    }
    Ok(out.join("\n"))
}

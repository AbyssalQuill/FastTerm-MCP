use crate::{Result, cache, number, resolve, search, slash, string};
use rayon::prelude::*;
use regex::Regex;
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::Read,
    path::Path,
    sync::{Arc, LazyLock, Mutex},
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
    let cached = cache::read_cached_file(&path);
    let owned_data;
    let slice: &[u8] = if let Some(ref c) = cached {
        if c.bytes.len() > 5_000_000 {
            return format!("{label}: too large");
        }
        &c.bytes
    } else {
        let loaded = (|| {
            let file = File::open(&path)?;
            let size = file.metadata()?.len();
            if size <= 5_000_000 {
                let mut data = Vec::with_capacity((size as usize).saturating_add(1));
                file.take(5_000_001).read_to_end(&mut data)?;
                Ok::<_, std::io::Error>((data.len() <= 5_000_000).then_some(data))
            } else {
                Ok(None)
            }
        })();
        match loaded {
            Ok(Some(bytes)) => {
                owned_data = bytes;
                &owned_data
            }
            Ok(None) => return format!("{label}: too large"),
            Err(e) => return format!("{label}: {e}"),
        }
    };

    let text = String::from_utf8_lossy(slice);
    let line_count = memchr::memchr_iter(b'\n', slice).count() + 1;
    let mut head = format!("{label} ({line_count} lines)");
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
    let labels: Result<Vec<&str>> = paths
        .iter()
        .map(|p| p.as_str().ok_or_else(|| "Every path must be a string.".into()))
        .collect();
    let labels = labels?;
    let output: Vec<String> = if labels.len() > 1 {
        labels
            .par_iter()
            .map(|&label| outline_file(cwd, label, limit))
            .collect()
    } else {
        labels
            .iter()
            .map(|&label| outline_file(cwd, label, limit))
            .collect()
    };
    Ok(output.join("\n\n"))
}

#[derive(Default)]
pub struct TreeNode {
    pub count: usize,
    count_here: usize,
    files: Vec<String>,
    extensions: HashMap<String, usize>,
    dirs: HashMap<String, TreeNode>,
    /// Pre-sorted display slices built once on finalization so hot `tree` renders in < 0.03 ms!
    sorted_dirs: Vec<(Box<str>, TreeNode)>,
    sorted_files: Vec<Box<str>>,
    ext_summary: Box<str>,
}

impl TreeNode {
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

    /// Freeze and pre-sort children/files/extensions once so repeated `tree` queries do zero sorting.
    fn finalize(&mut self) {
        let mut dirs: Vec<(Box<str>, TreeNode)> = self
            .dirs
            .drain()
            .map(|(k, mut v)| {
                v.finalize();
                (k.into_boxed_str(), v)
            })
            .collect();
        dirs.sort_unstable_by(|(a, x), (b, y)| y.count.cmp(&x.count).then_with(|| a.cmp(b)));
        self.sorted_dirs = dirs;

        if self.count_here <= 12 {
            let mut files: Vec<Box<str>> = self.files.drain(..).map(String::into_boxed_str).collect();
            files.sort_unstable();
            self.sorted_files = files;
        } else {
            let mut exts: Vec<(String, usize)> = self.extensions.drain().collect();
            exts.sort_unstable_by(|(a, x), (b, y)| y.cmp(x).then_with(|| a.cmp(b)));
            let summary: Vec<String> = exts
                .into_iter()
                .map(|(name, count)| format!("{count} {name}"))
                .collect();
            self.ext_summary = format!("[{} files: {}]", self.count_here, summary.join(", "))
                .into_boxed_str();
        }
        self.extensions.clear();
        self.extensions.shrink_to_fit();
    }

    fn render(&self, depth: usize, max_depth: usize, out: &mut Vec<String>, max_lines: usize) {
        if out.len() >= max_lines {
            return;
        }
        let indent = "  ".repeat(depth);
        for (name, child) in &self.sorted_dirs {
            if out.len() >= max_lines {
                return;
            }
            out.push(format!("{indent}{name}/ ({})", child.count));
            if depth < max_depth {
                child.render(depth + 1, max_depth, out, max_lines);
            }
        }
        if self.count_here <= 12 {
            for name in &self.sorted_files {
                if out.len() >= max_lines {
                    break;
                }
                out.push(format!("{indent}{name}"));
            }
        } else if out.len() < max_lines {
            out.push(format!("{indent}{}", self.ext_summary));
        }
    }
}

struct TreeShard<'a>(TreeNode, &'a Mutex<TreeNode>);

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

/// Non-blocking fast path for `tree` when a live watched `TreeSnapshot` is already in memory (< 20 us).
pub fn try_tree_fast(cwd: &Path, args: &Value) -> Option<Result<String>> {
    let raw = args["path"].as_str()?;
    let root = resolve(cwd, raw);
    let (_, _, Some(top)) = cache::lookup_tree_snapshot(&root)? else {
        return None;
    };
    let depth = number(args, "depth", 3).min(128);
    let max_lines = number(args, "max_lines", 200).clamp(1, 100_000);
    Some(Ok(render_tree(&root, &top, depth, max_lines)))
}

fn render_tree(root: &Path, top: &TreeNode, depth: usize, max_lines: usize) -> String {
    let mut out = Vec::with_capacity(max_lines.min(64) + 2);
    out.push(format!(
        "{}/ ({} files, .gitignore-aware, node_modules/.git skipped)",
        slash(root).trim_end_matches('/'),
        top.count
    ));
    top.render(1, depth, &mut out, max_lines);
    if out.len() >= max_lines {
        out.push(format!(
            "  [stopped at {max_lines} lines; raise max_lines or narrow path]"
        ));
    }
    out.join("\n")
}

pub fn tree(cwd: &Path, args: &Value) -> Result<String> {
    let root = resolve(cwd, string(args, "path")?);
    let depth = number(args, "depth", 3).min(128);
    let max_lines = number(args, "max_lines", 200).clamp(1, 100_000);

    // Fast path: if a live watched TreeSnapshot already exists, skip `fs::metadata(&root)` syscall!
    let snap_lookup = cache::lookup_tree_snapshot(&root);
    let top: Arc<TreeNode> = if let Some((_, _, Some(hit))) = snap_lookup {
        hit
    } else {
        if !fs::metadata(&root).is_ok_and(|m| m.is_dir()) {
            return Err(format!("Directory not found: {}", slash(&root)));
        }
        let top = Mutex::new(TreeNode::default());
        search::walk(&root, &["!node_modules"], false, true)?
            .threads(search::worker_count())
            .build_parallel()
            .run(|| {
                let mut shard = TreeShard(TreeNode::default(), &top);
                let root = &root;
                Box::new(move |entry| {
                    if let Ok(entry) = entry {
                        shard.visit(root, entry);
                    }
                    ignore::WalkState::Continue
                })
            });
        let mut node = top.into_inner().unwrap();
        node.finalize();
        let node = Arc::new(node);
        if let Some((prefix, version, None)) = snap_lookup {
            cache::store_tree_snapshot(prefix, version, node.clone());
        }
        node
    };

    Ok(render_tree(&root, &top, depth, max_lines))
}

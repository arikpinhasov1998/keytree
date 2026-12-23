//! KeyTree - search a folder (e.g. a network drive) for file names matching one
//! or more keywords, show the matches as a tree, and export the list of paths.
//!
//! Folders are read in parallel, which is what makes it fast on network drives
//! (most of the time there is spent waiting on the server for each folder listing).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

use clap::Parser;
use ignore::{WalkBuilder, WalkState};

const NL: &str = if cfg!(windows) { "\r\n" } else { "\n" };

#[derive(Parser, Debug)]
#[command(
    name = "KeyTree",
    version,
    about = "Find files by keyword on a drive, show them as a tree, and export the paths.",
    after_help = "Run with no arguments (or double-click KeyTree.exe) to be asked step by step.\n\n\
Examples:\n  KeyTree.exe \"Z:\\\" invoice budget 2024\n  \
KeyTree.exe \"\\\\server\\share\\Projects\" report final --all\n  \
KeyTree.exe \"Z:\\\" contract --ext pdf docx --out C:\\Temp\\results"
)]
struct Args {
    /// Folder or network drive to search, e.g. Z:\ or \\server\share
    root: Option<String>,
    /// One or more keywords (case-insensitive)
    keywords: Vec<String>,
    /// File name must contain ALL keywords (default: ANY keyword)
    #[arg(long)]
    all: bool,
    /// Also match folder names
    #[arg(long)]
    include_dirs: bool,
    /// Only these file extensions, e.g. --ext pdf docx
    #[arg(long, num_args = 1.., value_name = "EXT")]
    ext: Vec<String>,
    /// Folder to save results (default: new "KeyTree results\<date-time>" folder)
    #[arg(long)]
    out: Option<PathBuf>,
    /// Don't print the tree on screen
    #[arg(long)]
    no_tree: bool,
    /// Number of folders to read at the same time (default: 32)
    #[arg(long, default_value_t = 32)]
    threads: usize,
}

#[derive(Debug, Clone)]
struct Match {
    path: PathBuf,
    is_dir: bool,
    hits: Vec<String>,
    size: Option<u64>,
    modified: Option<SystemTime>,
}

// ------------------------------------------------------------------ matching
/// Returns the keywords found in `name`, or None if it doesn't qualify.
fn match_name(name: &str, keywords: &[String], lower: &[String], all: bool) -> Option<Vec<String>> {
    let name = name.to_lowercase();
    let hits: Vec<String> = keywords
        .iter()
        .zip(lower)
        .filter(|(_, k)| name.contains(k.as_str()))
        .map(|(orig, _)| orig.clone())
        .collect();
    let ok = if all { hits.len() == lower.len() } else { !hits.is_empty() };
    ok.then_some(hits)
}

fn has_ext(name: &str, exts: &[String]) -> bool {
    exts.is_empty() || {
        let n = name.to_lowercase();
        exts.iter().any(|e| n.ends_with(e.as_str()))
    }
}

// ----------------------------------------------------------------- searching
fn scan(
    root: &Path,
    keywords: &[String],
    all: bool,
    include_dirs: bool,
    exts: &[String],
    threads: usize,
) -> (Vec<Match>, Vec<String>) {
    let lower: Vec<String> = keywords.iter().map(|k| k.to_lowercase()).collect();
    let matches = Mutex::new(Vec::new());
    let errors = Mutex::new(Vec::new());
    let scanned = AtomicUsize::new(0);
    let found = AtomicUsize::new(0);

    let walker = WalkBuilder::new(root)
        .standard_filters(false) // don't skip hidden / .gitignore'd files
        .hidden(false)
        .follow_links(false)
        .threads(threads.max(1))
        .build_parallel();

    walker.run(|| {
        let (matches, errors, scanned, found, lower) = (&matches, &errors, &scanned, &found, &lower);
        Box::new(move |res| {
            let entry = match res {
                Ok(e) => e,
                Err(e) => {
                    errors.lock().unwrap().push(e.to_string());
                    return WalkState::Continue;
                }
            };
            if entry.depth() == 0 {
                return WalkState::Continue;
            }
            let n = scanned.fetch_add(1, Ordering::Relaxed) + 1;
            if n % 5000 == 0 {
                eprint!("\r  scanned {n} items, found {} ...", found.load(Ordering::Relaxed));
            }

            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            if is_dir && !include_dirs {
                return WalkState::Continue;
            }
            let name = entry.file_name().to_string_lossy();
            if !is_dir && !has_ext(&name, exts) {
                return WalkState::Continue;
            }
            if let Some(hits) = match_name(&name, keywords, lower, all) {
                let md = entry.metadata().ok();
                matches.lock().unwrap().push(Match {
                    path: entry.path().to_path_buf(),
                    is_dir,
                    hits,
                    size: md.as_ref().filter(|m| m.is_file()).map(|m| m.len()),
                    modified: md.and_then(|m| m.modified().ok()),
                });
                found.fetch_add(1, Ordering::Relaxed);
            }
            WalkState::Continue
        })
    });
    eprint!("\r{:70}\r", "");

    let mut matches = matches.into_inner().unwrap();
    matches.sort_by_key(|m| m.path.to_string_lossy().to_lowercase());
    (matches, errors.into_inner().unwrap())
}

// ----------------------------------------------------------------- tree view
#[derive(Default)]
struct Node {
    children: BTreeMap<String, Node>,
    hit: Option<(bool, Vec<String>)>,
}

fn build_tree(root: &Path, matches: &[Match]) -> Node {
    let mut tree = Node::default();
    for m in matches {
        let rel = m.path.strip_prefix(root).unwrap_or(&m.path);
        let mut node = &mut tree;
        for part in rel.components() {
            let key = part.as_os_str().to_string_lossy().into_owned();
            node = node.children.entry(key).or_default();
        }
        node.hit = Some((m.is_dir, m.hits.clone()));
    }
    tree
}

fn render_tree(root: &Path, tree: &Node) -> Vec<String> {
    let mut lines = vec![root.display().to_string()];
    render_node(tree, "", &mut lines);
    lines
}

fn render_node(node: &Node, prefix: &str, lines: &mut Vec<String>) {
    let mut kids: Vec<(&String, &Node)> = node.children.iter().collect();
    // folders first, then alphabetical (case-insensitive)
    kids.sort_by_key(|(name, child)| (child.children.is_empty(), name.to_lowercase()));
    for (i, (name, child)) in kids.iter().enumerate() {
        let last = i + 1 == kids.len();
        let mut label = (*name).clone();
        match &child.hit {
            Some((is_dir, hits)) => {
                if *is_dir {
                    label.push(MAIN_SEPARATOR);
                }
                label.push_str(&format!("   <-- [{}]", hits.join(", ")));
            }
            None if !child.children.is_empty() => label.push(MAIN_SEPARATOR),
            None => {}
        }
        lines.push(format!("{prefix}{}{label}", if last { "└── " } else { "├── " }));
        render_node(child, &format!("{prefix}{}", if last { "    " } else { "│   " }), lines);
    }
}

// -------------------------------------------------------------------- output
fn human_size(n: u64) -> String {
    let mut v = n as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if v < 1024.0 {
            return if unit == "B" { format!("{n} B") } else { format!("{v:.1} {unit}") };
        }
        v /= 1024.0;
    }
    format!("{v:.1} PB")
}

fn write_outputs(out_dir: &Path, matches: &[Match], tree: &[String]) -> io::Result<[PathBuf; 3]> {
    fs::create_dir_all(out_dir)?;
    let txt = out_dir.join("matches.txt");
    let csv_path = out_dir.join("matches.csv");
    let tree_path = out_dir.join("tree.txt");

    let mut f = BufWriter::new(File::create(&txt)?);
    for m in matches {
        write!(f, "{}{NL}", m.path.display())?;
    }
    f.flush()?;

    // BOM so Excel shows non-English (e.g. Hebrew) file names correctly
    let mut file = File::create(&csv_path)?;
    file.write_all(b"\xEF\xBB\xBF")?;
    let mut w = csv::WriterBuilder::new()
        .terminator(if cfg!(windows) { csv::Terminator::CRLF } else { csv::Terminator::Any(b'\n') })
        .from_writer(file);
    w.write_record(["path", "name", "type", "matched_keywords", "size", "modified"])?;
    for m in matches {
        let name = m.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let size = m.size.map(human_size).unwrap_or_default();
        let modified = m
            .modified
            .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d %H:%M").to_string())
            .unwrap_or_default();
        w.write_record([
            m.path.display().to_string(),
            name,
            (if m.is_dir { "folder" } else { "file" }).to_string(),
            m.hits.join("; "),
            size,
            modified,
        ])?;
    }
    w.flush()?;

    fs::write(&tree_path, tree.join(NL) + NL)?;
    Ok([txt, csv_path, tree_path])
}

// ---------------------------------------------------------------------- main
fn prompt(q: &str) -> String {
    print!("{q}");
    io::stdout().flush().ok();
    let mut s = String::new();
    io::stdin().read_line(&mut s).ok();
    s.trim().trim_matches('"').trim().to_string()
}

fn split_keywords(s: &str) -> Vec<String> {
    s.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .collect()
}

fn normalize_root(root: &str) -> PathBuf {
    let mut r = root.trim().trim_matches('"').to_string();
    // "Z:" alone means "current folder on Z", users almost always mean the drive root
    if r.len() == 2 && r.ends_with(':') {
        r.push('\\');
    }
    let p = PathBuf::from(r);
    std::path::absolute(&p).unwrap_or(p)
}

fn main() {
    let args = Args::parse();
    let interactive = args.root.is_none() || args.keywords.is_empty();
    run(args, interactive);
    if interactive {
        // keep the window open when started by double-clicking the .exe
        prompt("\nPress Enter to close...");
    }
}

fn run(args: Args, interactive: bool) {
    let (root, keywords, all) = if interactive {
        println!("=== KeyTree {} - keyword file finder ===", env!("CARGO_PKG_VERSION"));
        let root = prompt("Folder / drive to search (e.g. Z:\\  or  \\\\server\\share): ");
        let kw = split_keywords(&prompt("Keywords (separate with spaces or commas): "));
        let mode = prompt("Match ANY keyword or ALL keywords? [any/all] (default any): ");
        (root, kw, mode.eq_ignore_ascii_case("all"))
    } else {
        (args.root.clone().unwrap(), args.keywords.clone(), args.all)
    };

    if keywords.is_empty() {
        println!("No keywords given.");
        return;
    }
    let root = normalize_root(&root);
    if !root.is_dir() {
        println!("Folder not found or not reachable: {}", root.display());
        return;
    }
    let exts: Vec<String> = args
        .ext
        .iter()
        .map(|e| format!(".{}", e.trim_start_matches('.').to_lowercase()))
        .collect();

    println!(
        "\nSearching {}\nKeywords: {}  ({} must match)\n",
        root.display(),
        keywords.join(", "),
        if all { "ALL" } else { "ANY" }
    );

    let start = Instant::now();
    let (matches, errors) = scan(&root, &keywords, all, args.include_dirs, &exts, args.threads);

    let tree = if matches.is_empty() {
        vec![root.display().to_string(), "(no matches)".to_string()]
    } else {
        render_tree(&root, &build_tree(&root, &matches))
    };
    if !args.no_tree {
        println!("{}", tree.join("\n"));
    }

    println!("\n{} match(es) in {:.1}s", matches.len(), start.elapsed().as_secs_f64());
    if !errors.is_empty() {
        println!("{} folder(s) could not be read (no permission / offline), e.g.:", errors.len());
        for e in errors.iter().take(5) {
            println!("    {e}");
        }
    }

    let out_dir = args.out.clone().unwrap_or_else(|| {
        PathBuf::from("KeyTree results").join(chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string())
    });
    match write_outputs(&out_dir, &matches, &tree) {
        Ok(files) => {
            println!("\nSaved:");
            for f in &files {
                println!("    {}", std::path::absolute(f).unwrap_or_else(|_| f.clone()).display());
            }
            if cfg!(windows) && interactive {
                // show the results folder in Explorer
                let _ = std::process::Command::new("explorer")
                    .arg(std::path::absolute(&out_dir).unwrap_or(out_dir.clone()))
                    .spawn();
            }
        }
        Err(e) => println!("\nCould not save results to {}: {e}", out_dir.display()),
    }
}

// --------------------------------------------------------------------- tests
#[cfg(test)]
mod tests {
    use super::*;

    fn kw(list: &[&str]) -> (Vec<String>, Vec<String>) {
        let k: Vec<String> = list.iter().map(|s| s.to_string()).collect();
        let l = k.iter().map(|s| s.to_lowercase()).collect();
        (k, l)
    }

    #[test]
    fn any_and_all_matching() {
        let (k, l) = kw(&["Report", "budget"]);
        assert_eq!(match_name("Final_REPORT.docx", &k, &l, false), Some(vec!["Report".into()]));
        assert_eq!(match_name("Final_REPORT.docx", &k, &l, true), None);
        assert_eq!(
            match_name("report_budget.xlsx", &k, &l, true),
            Some(vec!["Report".into(), "budget".into()])
        );
        assert_eq!(match_name("notes.txt", &k, &l, false), None);
    }

    #[test]
    fn extension_filter() {
        let exts = vec![".pdf".to_string()];
        assert!(has_ext("A.PDF", &exts));
        assert!(!has_ext("a.docx", &exts));
        assert!(has_ext("a.docx", &[]));
    }

    #[test]
    fn keyword_splitting() {
        assert_eq!(split_keywords("a, b  c,,d"), vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn scan_and_tree_on_real_folder() {
        let base = std::env::temp_dir().join(format!("keytree_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for d in ["Finance/2024", "HR/Contracts", "Empty"] {
            fs::create_dir_all(base.join(d)).unwrap();
        }
        for f in ["Finance/2024/Invoice_Jan.pdf", "Finance/2024/budget.xlsx", "HR/Contracts/contract_x.docx", "HR/notes.txt"] {
            fs::write(base.join(f), b"x").unwrap();
        }
        let (k, _) = kw(&["invoice", "contract"]);
        let (matches, errors) = scan(&base, &k, false, false, &[], 4);
        assert!(errors.is_empty());
        assert_eq!(matches.len(), 2);

        let tree = render_tree(&base, &build_tree(&base, &matches));
        let text = tree.join("\n");
        assert!(text.contains("Invoice_Jan.pdf   <-- [invoice]"));
        assert!(text.contains("contract_x.docx   <-- [contract]"));
        assert!(!text.contains("Empty"));
        assert!(!text.contains("notes.txt"));

        let out = base.join("out");
        write_outputs(&out, &matches, &tree).unwrap();
        let listed = fs::read_to_string(out.join("matches.txt")).unwrap();
        assert_eq!(listed.lines().count(), 2);
        fs::remove_dir_all(&base).ok();
    }
}

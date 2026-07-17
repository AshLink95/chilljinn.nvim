//! cj-shell: capturing shell. Runs build commands, parses compiler errors into
//! the DB (with offline `rustc --explain`) for chilljinn to read. No model.
#![allow(dead_code)]

#[path = "../db.rs"]
mod db;
#[path = "../lang.rs"]
mod lang;
#[path = "../diag.rs"]
mod diag;

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use rustyline::completion::{Completer, FilenameCompleter, Pair};
use rustyline::error::ReadlineError;
use rustyline::{CompletionType, Config, EditMode, Editor};
use rustyline::{Helper, Highlighter, Hinter, Validator};

const STALE_SECS: i64 = 3600; // errors older than an hour are likely fixed

/// First word -> commands from $PATH (bash-style); later words -> file paths.
#[derive(Helper, Highlighter, Hinter, Validator)]
struct ShellHelper {
    files: FilenameCompleter,
    commands: Vec<String>,
}

impl Completer for ShellHelper {
    type Candidate = Pair;
    fn complete(&self, line: &str, pos: usize, ctx: &rustyline::Context<'_>)
        -> rustyline::Result<(usize, Vec<Pair>)>
    {
        let head = &line[..pos];
        // First token -> command names; otherwise filenames.
        if !head.trim_start().contains(char::is_whitespace) {
            let word = head.trim_start();
            let start = pos - word.len();
            let matches = self.commands.iter()
                .filter(|c| c.starts_with(word))
                .map(|c| Pair { display: c.clone(), replacement: c.clone() })
                .collect();
            return Ok((start, matches));
        }
        self.files.complete(line, pos, ctx)
    }
}

/// Executable names found on $PATH, deduped.
fn path_commands() -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for e in entries.flatten() {
                if let Ok(name) = e.file_name().into_string() {
                    seen.insert(name);
                }
            }
        }
    }
    let mut v: Vec<String> = seen.into_iter().collect();
    v.sort();
    v
}

const HELP: &str = "\
cj-shell — contained capturing shell for ChillJinn

Run build/run commands here as usual. Their output is echoed live and any
compiler errors are parsed into ChillJinn's DB (with offline `rustc --explain`
per error code), so the running chilljinn can suggest fixes on the offending line.
Errors are wiped when the project next compiles clean, and stale rows (>1h) are
pruned on startup.

USAGE:
    cj-shell [OPTIONS]

OPTIONS:
    --no-vim      Use emacs key bindings instead of vi motions (vi is default).
    -h, --help    Show this help.

EDITING:
    vi motions (like `set -o vi`) by default; --no-vim switches to emacs.
    Tab completes commands from $PATH on the first word, file paths after.
";

fn main() -> anyhow::Result<()> {
    if std::env::args().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return Ok(());
    }
    // Force color once for the whole session; children inherit these.
    // Piped stdout looks non-tty to tools, so they'd otherwise go monochrome.
    // SAFETY: set at startup before any threads spawn.
    unsafe {
        std::env::set_var("CARGO_TERM_COLOR", "always");
        std::env::set_var("CLICOLOR_FORCE", "1");
        std::env::set_var("FORCE_COLOR", "1");
    }

    let mut store = db::TrieDB::new(&db::db_path())?;
    store.prune_errors(STALE_SECS)?;
    let (language, _) = lang::detect(Path::new(".")).unwrap_or(("rust".into(), "stable".into()));
    let vi = !std::env::args().any(|a| a == "--no-vim");
    let mode = if vi { "vi" } else { "emacs" };
    println!("cj-shell [{language}] — {mode} motions + tab completion. 'exit' to quit.");

    // Vi editing (like `set -o vi`) unless --no-vim; list-style tab completion.
    let config = Config::builder()
        .edit_mode(if vi { EditMode::Vi } else { EditMode::Emacs })
        .completion_type(CompletionType::List)
        .build();
    let mut rl: Editor<ShellHelper, _> = Editor::with_config(config)?;
    rl.set_helper(Some(ShellHelper { files: FilenameCompleter::new(), commands: path_commands() }));

    loop {
        let cmd = match rl.readline("cj> ") {
            Ok(line) => line,
            Err(ReadlineError::Eof | ReadlineError::Interrupted) => break,
            Err(e) => return Err(e.into()),
        };
        let cmd = cmd.trim();
        if cmd.is_empty() {
            continue;
        }
        rl.add_history_entry(cmd)?;
        if cmd == "exit" {
            break;
        }

        // 2>&1 merges stderr so one stream carries both — no second reader.
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(format!("{cmd} 2>&1"))
            .stdout(Stdio::piped())
            .spawn()?;
        let out = child.stdout.take().expect("piped");

        let mut captured = String::new();
        for line in BufReader::new(out).lines() {
            let line = line?;
            println!("{line}");
            captured.push_str(&line);
            captured.push('\n');
        }
        child.wait()?;

        // On a build, wipe then re-insert: errors no longer emitted disappear.
        if is_build(cmd) {
            store.clear_errors()?;
            let n = diag::record(&mut store, &language, &captured)?;
            println!("[cj] {}", if n > 0 { format!("logged {n} error(s)") } else { "clean".into() });
        }
        // 1h TTL on every command, not just startup.
        store.prune_errors(STALE_SECS)?;
    }
    Ok(())
}

/// Does this command build/run code? (substring heuristic)
fn is_build(cmd: &str) -> bool {
    ["cargo", "rustc", "make", "gcc", "clang", "cc ", "python", "go build", "tsc", "npm run build"]
        .iter()
        .any(|k| cmd.contains(k))
}

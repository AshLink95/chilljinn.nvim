use crate::db::TrieDB;
use std::process::Command;

/// Parse compiler stderr into per-file errors + lazy-fill explanations.
/// Formats: GNU one-line, MSVC/tsc, cargo/rustc two-line, Python traceback,
/// gdb/rust-gdb backtrace (signal + first user frame).
/// Returns errors stored.
pub fn record(db: &mut TrieDB, lang: &str, stderr: &str) -> rusqlite::Result<usize> {
    let mut by_file: std::collections::HashMap<String, Vec<(String, u32, String)>> =
        std::collections::HashMap::new();
    let mut pending: Option<(String, String)> = None; // cargo two-line (code, msg)
    let mut py_loc: Option<(String, u32)> = None; // python: last `File "..", line N`
    let mut gdb_sig: Option<(String, String)> = None; // gdb: (signal, description)

    for line in stderr.lines() {
        let t = strip_ansi(line);
        let t = t.trim();
        if let Some((file, ln, code, msg)) = parse_gnu(t).or_else(|| parse_msvc(t)) {
            by_file.entry(file).or_default().push((code, ln, msg));
            pending = None;
        } else if let Some((file, ln)) = parse_py_file(t) {
            py_loc = Some((file, ln)); // deepest frame wins
        } else if let (Some((file, ln)), Some((code, msg))) = (&py_loc, parse_py_exc(t)) {
            by_file.entry(file.clone()).or_default().push((code, *ln, msg));
            py_loc = None;
        } else if let Some(sig) = parse_gdb_signal(t) {
            gdb_sig = Some(sig);
        } else if let (Some((sig, desc)), Some((file, ln))) = (&gdb_sig, parse_gdb_frame(t)) {
            // First frame in the user's own code (skip std/dep frames).
            if is_user_frame(&file) {
                by_file.entry(file).or_default().push((sig.clone(), ln, desc.clone()));
                gdb_sig = None;
            }
        } else if let Some((code, msg)) = parse_header(t) {
            pending = Some((code, msg));
        } else if let (Some((code, msg)), Some((file, ln))) = (&pending, parse_location(t)) {
            by_file.entry(file).or_default().push((code.clone(), ln, msg.clone()));
            pending = None;
        }
    }

    let mut total = 0;
    for (file, rows) in &by_file {
        db.replace_errors(file, rows)?;
        for (code, _, _) in rows {
            ensure_explanation(db, lang, code)?;
        }
        total += rows.len();
    }
    Ok(total)
}

/// GNU one-liner: "path:line[:col]: error: message". code is "" (GNU has none).
fn parse_gnu(line: &str) -> Option<(String, u32, String, String)> {
    let (loc, rest) = split_level(line)?;
    let mut it = loc.rsplitn(3, ':');
    let a = it.next()?;
    let b = it.next();
    // "file:line:col" -> a=col, b=line ; "file:line" -> a=line
    let (file, ln) = match b.and_then(|b| b.trim().parse::<u32>().ok()) {
        Some(line_no) => (loc.rsplitn(3, ':').nth(2)?.to_string(), line_no), // file:line:col
        None => {
            let ln: u32 = a.trim().parse().ok()?;
            (loc.rsplit_once(':')?.0.to_string(), ln) // file:line
        }
    };
    Some((file.trim().to_string(), ln, String::new(), rest.trim().to_string()))
}

/// Split "…loc…: <level>: message" where level ends in "error".
fn split_level(line: &str) -> Option<(&str, &str)> {
    for pat in [": error:", ": fatal error:"] {
        if let Some(i) = line.find(pat) {
            return Some((&line[..i], &line[i + pat.len()..]));
        }
    }
    None
}

/// gdb: `Program received signal SIGSEGV, Segmentation fault.` -> (SIGSEGV, desc).
fn parse_gdb_signal(line: &str) -> Option<(String, String)> {
    let s = line.split("received signal ").nth(1)?;
    let (sig, desc) = s.split_once(',').unwrap_or((s, ""));
    Some((sig.trim().to_string(), desc.trim().trim_end_matches('.').to_string()))
}

/// gdb frame: `#1 0x.. in func (..) at src/main.rs:42` -> ("src/main.rs", 42).
fn parse_gdb_frame(line: &str) -> Option<(String, u32)> {
    let loc = line.rsplit_once(" at ")?.1.trim();
    let (file, ln) = loc.rsplit_once(':')?;
    Some((file.to_string(), ln.trim().parse().ok()?))
}

/// A frame in the user's own code, not std/toolchain/dependency source.
fn is_user_frame(file: &str) -> bool {
    !(file.contains("/rustc/")
        || file.contains("/registry/")
        || file.contains("/.cargo/")
        || file.starts_with("library/")
        || file.starts_with("/usr/"))
}

/// MSVC/tsc: `path(line,col): error CODE: message` (C/C++, C#, TypeScript).
/// code is e.g. "C2143" / "TS1005".
fn parse_msvc(line: &str) -> Option<(String, u32, String, String)> {
    let i = line.find("): ")?;
    let (loc, after) = (&line[..i], &line[i + 3..]);
    if !after.starts_with("error") && !after.starts_with("warning") {
        return None;
    }
    let paren = loc.find('(')?;
    let file = loc[..paren].trim().to_string();
    let ln: u32 = loc[paren + 1..].split([',', ')']).next()?.trim().parse().ok()?;
    let (level_code, msg) = after.split_once(": ")?; // "error C2143" , "message"
    let code = level_code.split_whitespace().nth(1).unwrap_or("").to_string();
    Some((file, ln, code, msg.trim().to_string()))
}

/// Python traceback frame: `File "path", line N[, in ..]` -> (path, N).
fn parse_py_file(line: &str) -> Option<(String, u32)> {
    let rest = line.strip_prefix("File \"")?;
    let (path, after) = rest.split_once('"')?;
    let after = after.strip_prefix(", line ")?;
    let num: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    Some((path.to_string(), num.parse().ok()?))
}

/// Python exception line: `SyntaxError: msg` -> ("SyntaxError", "msg").
/// Matches names ending Error/Exception/Warning so ordinary text is skipped.
fn parse_py_exc(line: &str) -> Option<(String, String)> {
    let (head, msg) = line.split_once(": ")?;
    let ok = head.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.')
        && (head.ends_with("Error") || head.ends_with("Exception") || head.ends_with("Warning"));
    ok.then(|| (head.to_string(), msg.to_string()))
}

/// "error[E0308]: msg" -> ("E0308", "msg"). Codeless -> code "".
fn parse_header(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("error")?;
    let (code, msg) = match rest.strip_prefix('[') {
        Some(after) => {
            let (code, tail) = after.split_once(']')?;
            (code.to_string(), tail.strip_prefix(':')?)
        }
        None => (String::new(), rest.strip_prefix(':')?),
    };
    Some((code, msg.trim().to_string()))
}

/// "--> src/main.rs:10:5" -> ("src/main.rs", 10).
fn parse_location(line: &str) -> Option<(String, u32)> {
    let rest = line.strip_prefix("-->")?.trim();
    let mut it = rest.splitn(3, ':');
    let file = it.next()?.to_string();
    let ln: u32 = it.next()?.parse().ok()?;
    Some((file, ln))
}

/// Store an explanation for a new `code` (offline `rustc --explain` for rust).
fn ensure_explanation(db: &TrieDB, lang: &str, code: &str) -> rusqlite::Result<()> {
    if code.is_empty() || db.explanation(lang, code)?.is_some() {
        return Ok(());
    }
    let text = match lang {
        "rust" => Command::new("rustc")
            .args(["--explain", code])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned()),
        _ => None,
    };
    if let Some(text) = text {
        db.insert_explanation(lang, code, text.trim())?;
    }
    Ok(())
}

/// Drop ANSI CSI colour sequences.
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for e in chars.by_ref() {
                if e.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}


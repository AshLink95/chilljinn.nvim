use crate::db::TrieDB;

/// Comment block of stdlib + project sigs for the identifiers in `code`,
/// prepended to the FIM prefix. Empty if nothing matches. DB + RAM reads only.
pub fn build(db: &TrieDB, proj: &crate::index::ProjectIndex, lang: &str, version: &str, code: &str) -> rusqlite::Result<String> {
    let idents = identifiers(code);
    // Prefix-complete only in reference position; after `let`/`fn`/… the token
    // is a new name, not a symbol to complete.
    let typing = if is_reference(code) { trailing_ident(code) } else { "" };
    // Priority tiers: stdlib, then user defs, then dependencies.
    let stdlib = db.api_sigs_for(lang, version, &idents)?;
    let (user, deps) = proj.tiered(&idents, typing, 10);

    // Keep real signatures only, deduped, tier order preserved.
    let mut seen = std::collections::HashSet::new();
    let lines: Vec<String> = stdlib
        .iter()
        .chain(user.iter())
        .chain(deps.iter())
        .map(|s| s.replace('\n', " "))
        .filter(|l| is_useful(l))
        .filter(|l| seen.insert(l.clone()))
        .collect();

    let c = comment_prefix(lang);
    let mut out = String::new();
    // Learned style rules first — always, even with no sigs.
    let style = db.instructions().unwrap_or_default();
    for s in &style {
        out.push_str(&format!("{c} style: {}\n", s.replace('\n', " ")));
    }
    if lines.is_empty() {
        return Ok(out);
    }
    out.push_str(&format!("{c} available {lang} {version} API (use exactly):\n"));
    for l in lines {
        out.push_str(&format!("{c} {l}\n"));
    }
    Ok(out)
}

/// True if the cursor completes a reference, not a new binding. After a
/// name-introducing keyword (`let`, `fn`, …) the token is a fresh name.
pub fn is_reference(code: &str) -> bool {
    let t = trailing_ident(code);
    let before = code[..code.len() - t.len()].trim_end();
    let last = before.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
    !matches!(
        last,
        "let" | "fn" | "mut" | "const" | "static" | "struct" | "enum" | "trait" | "type" | "mod" | "class" | "def"
    )
}

/// Trailing identifier run of `s` — the token being typed at the cursor.
pub fn trailing_ident(s: &str) -> &str {
    let b = s.as_bytes();
    let mut i = s.len();
    while i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
        i -= 1;
    }
    &s[i..]
}

/// Word-boundary identifiers, deduped.
pub fn identifiers(code: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    code.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| w.len() > 2)
        .filter(|w| seen.insert(*w))
        .map(String::from)
        .collect()
}

/// Drop entries with no callable/def value (bare `mod`/`impl` headers).
fn is_useful(sig: &str) -> bool {
    let t = sig.trim_start_matches("pub ").trim_start();
    !(t.starts_with("mod ") || t.starts_with("impl "))
}

fn comment_prefix(lang: &str) -> &'static str {
    match lang {
        "python" => "#",
        _ => "//", // rust, c, js, ...
    }
}


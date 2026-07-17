use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tree_sitter::{Node, Parser};

/// In-memory `name -> "signature — doc"` maps. `local` = this project's defs
/// (drive completion + grammar). `deps` = library defs (inject only when
/// referenced by exact name, so they don't pollute prefix completion).
#[derive(Default)]
pub struct ProjectIndex {
    local: HashMap<String, String>,
    deps: HashMap<String, String>,
}

impl ProjectIndex {
    pub fn empty() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn from_local(local: HashMap<String, String>) -> Self {
        Self { local, deps: HashMap::new() }
    }

    /// Project-only index.
    pub fn load(root: &Path) -> Self {
        Self { local: scan_dirs(std::slice::from_ref(&root.to_path_buf())), deps: HashMap::new() }
    }

    /// `roots[0]` = project (local), the rest = dependency source dirs (deps).
    pub fn load_roots(roots: &[PathBuf]) -> Self {
        let local = roots.first().map(|r| scan_dirs(std::slice::from_ref(r))).unwrap_or_default();
        let deps = if roots.len() > 1 { scan_dirs(&roots[1..]) } else { HashMap::new() };
        Self { local, deps }
    }

    /// "signature — doc" for exact `names` — project first, then libraries.
    pub fn get(&self, names: &[String]) -> Vec<String> {
        names
            .iter()
            .filter_map(|n| self.local.get(n).or_else(|| self.deps.get(n)).cloned())
            .collect()
    }

    /// Sigs for exact `names` + `prefix` matches, split by tier:
    /// `(user, deps)`. Callers emit stdlib first, then user, then deps.
    pub fn tiered(&self, names: &[String], prefix: &str, limit: usize) -> (Vec<String>, Vec<String>) {
        let collect = |m: &HashMap<String, String>, use_prefix: bool| {
            let mut out: Vec<String> = names.iter().filter_map(|n| m.get(n).cloned()).collect();
            if use_prefix && !prefix.is_empty() {
                let mut pm: Vec<(&String, &String)> =
                    m.iter().filter(|(n, _)| n.starts_with(prefix)).collect();
                pm.sort_by(|a, b| a.0.cmp(b.0));
                for (_, s) in pm.into_iter().take(limit) {
                    if !out.contains(s) {
                        out.push(s.clone());
                    }
                }
            }
            out
        };
        // user: exact + prefix. deps: exact only (avoid prefix noise).
        (collect(&self.local, true), collect(&self.deps, false))
    }

    /// Project def names (to seed the completion trie).
    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.local.keys()
    }

    pub fn len(&self) -> usize {
        self.local.len() + self.deps.len()
    }

    /// GBNF constraining the completion of `prefix` to a real symbol, and — for
    /// a type — to a real `::method`. `tail` (args/chains) can't start with `:`,
    /// so an invented `::method` is unreachable. None when nothing matches.
    pub fn completion_grammar(&self, prefix: &str, limit: usize, lang: &str) -> Option<String> {
        if prefix.is_empty() {
            return None;
        }
        let mut bases: Vec<&String> =
            self.local.keys().filter(|n| !n.contains("::") && n.starts_with(prefix)).collect();
        bases.sort();
        bases.truncate(limit);

        let (sep, guard) = member_sep(lang); // ("::", ':') rust | (".", '.') python
        let alts: Vec<String> = bases
            .iter()
            .filter_map(|b| alt_rule(&b[prefix.len()..], &self.members_of(b), sep))
            .collect();
        if alts.is_empty() {
            return None;
        }
        // `tail` (args/chains) can't start with the separator, so an invented
        // member is unreachable.
        Some(format!(
            "root ::= ({}) tail\ntail ::= ( [^{guard}\\r\\n] [^\\r\\n]* )?",
            alts.join(" | ")
        ))
    }

    /// Method names of type `ty` (from `ty::method` entries).
    fn members_of(&self, ty: &str) -> Vec<String> {
        let pfx = format!("{ty}::");
        let mut m: Vec<String> = self
            .local
            .keys()
            .filter_map(|k| k.strip_prefix(&pfx))
            .filter(|s| !s.contains("::"))
            .map(String::from)
            .collect();
        m.sort();
        m.dedup();
        m
    }

    /// Print project defs, sorted (dbg)
    pub fn dump(&self) {
        let mut v: Vec<_> = self.local.iter().collect();
        v.sort();
        for (name, sig) in v {
            println!("  {name} :: {sig}");
        }
    }

    pub fn is_empty(&self) -> bool {
        self.local.is_empty() && self.deps.is_empty()
    }
}

/// Collect + parallel-parse source files under `roots` (file-capped).
fn scan_dirs(roots: &[PathBuf]) -> HashMap<String, String> {
    const MAX_FILES: usize = 6000;
    let mut files = Vec::new();
    for r in roots {
        let _ = collect(r, &mut files);
        if files.len() >= MAX_FILES {
            files.truncate(MAX_FILES);
            break;
        }
    }
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let mut sigs = HashMap::new();
    std::thread::scope(|s| {
        let handles: Vec<_> = files
            .chunks(files.len().div_ceil(cores).max(1))
            .map(|c| s.spawn(move || scan_files(c)))
            .collect();
        for h in handles {
            if let Ok(p) = h.join() {
                sigs.extend(p);
            }
        }
    });
    sigs
}

/// Parse a batch of files into a partial name->sig map. One file in memory at
/// a time (`src` dropped each iteration).
fn scan_files(paths: &[PathBuf]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for path in paths {
        let Some(lang) = lang_of(path) else { continue };
        let Ok(src) = fs::read_to_string(path) else { continue };
        for (name, sig, doc) in parse_defs(lang, &src) {
            let value = if doc.is_empty() { sig } else { format!("{sig} — {doc}") };
            out.insert(name, value);
        }
    }
    out
}

/// Text of each named top-level item (for snippet sampling). None if no grammar.
pub fn top_level_texts(lang: &str, code: &str) -> Option<Vec<String>> {
    let mut parser = Parser::new();
    let language = grammar(lang)?;
    parser.set_language(&language).ok()?;
    let tree = parser.parse(code, None)?;
    let root = tree.root_node();
    let mut cursor = root.walk();
    Some(
        root.children(&mut cursor)
            .filter(|n| n.is_named())
            .map(|n| code[n.byte_range()].to_string())
            .collect(),
    )
}

/// Top-level definitions of `src` as (name, signature, doc). Used by both the
/// project index and source population.
pub fn parse_defs(lang: &str, src: &str) -> Vec<(String, String, String)> {
    let mut parser = Parser::new();
    let Some(language) = grammar(lang) else { return vec![] };
    if parser.set_language(&language).is_err() {
        return vec![];
    }
    let Some(tree) = parser.parse(src, None) else { return vec![] };
    let root = tree.root_node();
    let bytes = src.as_bytes();

    let mut out = Vec::new();
    let mut cursor = root.walk();
    for mut node in root.children(&mut cursor) {
        // Python wraps decorated defs; step into the inner definition.
        if node.kind() == "decorated_definition"
            && let Some(inner) = node.child_by_field_name("definition")
        {
            node = inner;
        }
        if !is_definition(lang, node.kind()) {
            continue;
        }
        let Some(name) = node
            .child_by_field_name("name")
            .or_else(|| node.child_by_field_name("type")) // rust impl blocks
            .and_then(|n| n.utf8_text(bytes).ok())
        else { continue };

        // An impl block owns no standalone signature (the struct/enum owns the
        // name); it only contributes methods. Emit everything else.
        if node.kind() != "impl_item" {
            out.push((name.to_string(), sig_line(src, node), doc_comment(lang, node, bytes).unwrap_or_default()));
        }

        // Index methods as canonical `Type::method` (rust impl, python class).
        let method_kind = match node.kind() {
            "impl_item" => Some("function_item"),
            "class_definition" => Some("function_definition"),
            _ => None,
        };
        if let Some(mk) = method_kind
            && let Some(body) = node.child_by_field_name("body")
        {
            // Strip generics so `impl<T> Option<T>` methods key on `Option`,
            // matching the enum/struct's own name.
            let ty = name.split(['<', ' ']).next().unwrap_or(name);
            let mut c = body.walk();
            for m in body.children(&mut c) {
                if m.kind() != mk {
                    continue;
                }
                let Some(mn) = m.child_by_field_name("name").and_then(|x| x.utf8_text(bytes).ok())
                else { continue };
                out.push((format!("{ty}::{mn}"), sig_line(src, m), doc_comment(lang, m, bytes).unwrap_or_default()));
            }
        }
    }
    out
}

/// Signature = first non-empty line of a node, up to the body opener.
fn sig_line(src: &str, node: Node) -> String {
    let first = src[node.byte_range()].lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    first.split(['{']).next().unwrap_or(first).trim_end_matches(':').trim().to_string()
}

/// Topmost line of the comment block directly above `node`.
fn doc_comment(lang: &str, node: Node, bytes: &[u8]) -> Option<String> {
    let ckind = comment_kind(lang);
    let mut sib = node.prev_sibling()?;
    let mut lines = Vec::new();
    while sib.kind() == ckind {
        if let Ok(t) = sib.utf8_text(bytes) {
            let t = t.trim().trim_start_matches(['/', '#']).trim();
            if !t.is_empty() {
                lines.push(t.to_string());
            }
        }
        match sib.prev_sibling() {
            Some(p) => sib = p,
            None => break,
        }
    }
    lines.last().cloned() // topmost comment line = the summary
}

/// A GBNF double-quoted string literal (escape `\` and `"`).
fn gbnf_literal(s: &str) -> String {
    let esc = s.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{esc}\"")
}

/// Member access separator per language: (grammar literal, guard char).
fn member_sep(lang: &str) -> (&'static str, char) {
    match lang {
        "python" => (".", '.'),
        _ => ("::", ':'),
    }
}

/// One `root` alternative: the symbol `suffix`, plus `(sep (m1|m2|…))?` when it
/// has members. None if there's nothing to complete.
fn alt_rule(suffix: &str, members: &[String], sep: &str) -> Option<String> {
    let base = (!suffix.is_empty()).then(|| gbnf_literal(suffix));
    match (base, members.is_empty()) {
        (None, true) => None,
        (Some(b), true) => Some(b),
        (base, false) => {
            let s = gbnf_literal(sep);
            let mems = members.iter().map(|m| gbnf_literal(m)).collect::<Vec<_>>().join(" | ");
            Some(match base {
                Some(b) => format!("{b} ({s} ({mems}))?"),
                None => format!("({s} ({mems}))"),
            })
        }
    }
}

fn grammar(lang: &str) -> Option<tree_sitter::Language> {
    match lang {
        "rust" => Some(tree_sitter_rust::LANGUAGE.into()),
        "python" => Some(tree_sitter_python::LANGUAGE.into()),
        _ => None,
    }
}

fn comment_kind(lang: &str) -> &'static str {
    match lang {
        "python" => "comment",
        _ => "line_comment", // rust
    }
}

/// Recursively gather source files, skipping build/vcs/hidden dirs.
fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if path.is_dir() {
            if matches!(name, "target" | ".git" | "node_modules") || name.starts_with('.') {
                continue;
            }
            collect(&path, out)?;
        } else if lang_of(&path).is_some() {
            out.push(path);
        }
    }
    Ok(())
}

fn lang_of(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()? {
        "rs" => Some("rust"),
        "py" => Some("python"),
        _ => None, // add grammars per language here
    }
}

/// Definition node kinds differ per grammar.
fn is_definition(lang: &str, kind: &str) -> bool {
    match lang {
        "python" => matches!(kind, "function_definition" | "class_definition"),
        _ => matches!(
            kind,
            "function_item" | "struct_item" | "enum_item" | "trait_item" | "impl_item"
                | "mod_item" | "const_item" | "static_item" | "type_item" | "union_item"
                | "macro_definition"
        ),
    }
}


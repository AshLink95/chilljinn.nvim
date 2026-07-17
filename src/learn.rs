use crate::db::TrieDB;
use crate::model::Model;

const MAX_INSTRUCTIONS: usize = 30; // stop learning once the ruleset is full
const SAMPLE_BUDGET: usize = 4000; // total chars stored per `:CJ sample`

/// Result of an `:CJ imply` run.
pub enum Imply {
    Added(usize),
    Empty, // no examples
    Full,  // instruction table full
    Failed,
}

/// Extract real-code snippets from `code` into the examples table. Returns the
/// count stored. Skips trivial/brace-only chunks and string-heavy spans, so a
/// long in-file string never lands as an example.
pub fn sample(db: &TrieDB, lang: &str, code: &str) -> usize {
    let mut n = 0;
    let mut budget = SAMPLE_BUDGET;
    for chunk in chunks(lang, code) {
        if budget == 0 {
            break;
        }
        let c = chunk.trim();
        if !is_codey(c) {
            continue;
        }
        let c = &c[..c.len().min(budget)];
        if db.insert_example(c).is_ok() {
            n += 1;
            budget = budget.saturating_sub(c.len());
        }
    }
    n
}

/// Have the model distill the examples into NEW instructions, then clear the
/// examples (like errors clear after a run).
pub fn imply(model: &Model, db: &TrieDB) -> Imply {
    let examples = db.examples().unwrap_or_default();
    if examples.is_empty() {
        return Imply::Empty;
    }
    let existing = db.instructions().unwrap_or_default();
    if existing.len() >= MAX_INSTRUCTIONS {
        return Imply::Full;
    }
    let derived = match model.distill(&examples, &existing) {
        Ok(v) => v,
        Err(_) => return Imply::Failed,
    };
    let mut added = 0;
    for ins in derived {
        let ins = ins.trim();
        if ins.len() > 3 && !existing.iter().any(|e| e == ins) && db.insert_instruction(ins).is_ok() {
            added += 1;
        }
    }
    let _ = db.clear_examples();
    Imply::Added(added)
}

/// Top-level items (tree-sitter) or blank-line blocks as candidate snippets.
fn chunks(lang: &str, code: &str) -> Vec<String> {
    crate::index::top_level_texts(lang, code)
        .unwrap_or_else(|| code.split("\n\n").map(String::from).collect())
}

/// Real code, not a trivial or string-dominated chunk.
fn is_codey(s: &str) -> bool {
    s.len() >= 20
        && quoted_len(s) * 2 <= s.len() // < half inside string literals
        && s.chars().any(|c| "(){}=;.".contains(c)) // some code punctuation
}

/// Bytes inside `"…"` / `'…'` spans.
fn quoted_len(s: &str) -> usize {
    let (mut n, mut q) = (0usize, None::<char>);
    for c in s.chars() {
        match q {
            Some(open) => {
                n += c.len_utf8();
                if c == open {
                    q = None;
                }
            }
            None if c == '"' || c == '\'' => {
                q = Some(c);
                n += 1;
            }
            None => {}
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::TrieDB;

    #[test]
    fn is_codey_accepts_real_code_rejects_junk() {
        assert!(is_codey("fn foo(x: i32) -> i32 { x + 1 }"));
        // too short
        assert!(!is_codey("x=1"));
        // braces/blank only, no length
        assert!(!is_codey("   {   }   "));
        // long but no code punctuation
        assert!(!is_codey("this is just a long sentence of prose words here"));
    }

    #[test]
    fn is_codey_rejects_string_dominated() {
        // A long in-file string literal must never qualify as an example.
        let s = "let msg = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\";";
        assert!(quoted_len(s) * 2 > s.len());
        assert!(!is_codey(s));
        // but code with a small string is fine
        assert!(is_codey("println!(\"hi\"); let y = compute(x);"));
    }

    #[test]
    fn quoted_len_counts_both_quote_kinds() {
        assert_eq!(quoted_len("no quotes here"), 0);
        assert_eq!(quoted_len("a\"bc\"d"), 4); // "bc" incl. both quotes
        assert_eq!(quoted_len("x = 'q' + 1"), 3); // 'q'
        // unterminated quote runs to end
        assert_eq!(quoted_len("a\"bc"), 3);
    }

    #[test]
    fn sample_stores_code_skips_junk_and_never_empty() {
        let db = TrieDB::new(":memory:").unwrap();
        let code = "\
fn add(a: i32, b: i32) -> i32 {
    a + b
}

fn noop() {}
";
        let n = sample(&db, "rust", code);
        assert!(n >= 1);
        let ex = db.examples().unwrap();
        assert_eq!(ex.len(), n);
        assert!(ex.iter().all(|e| !e.trim().is_empty()));
        assert!(ex.iter().any(|e| e.contains("fn add")));
    }

    #[test]
    fn sample_empty_file_stores_nothing() {
        let db = TrieDB::new(":memory:").unwrap();
        assert_eq!(sample(&db, "rust", ""), 0);
        assert_eq!(sample(&db, "rust", "\n\n   \n"), 0);
        assert!(db.examples().unwrap().is_empty());
    }

    #[test]
    fn sample_respects_budget() {
        let db = TrieDB::new(":memory:").unwrap();
        // One giant codey chunk longer than the budget -> stored truncated, capped.
        let big = format!("fn f() {{ {} }}", "let x = y + z; ".repeat(1000));
        let n = sample(&db, "rust", &big);
        let total: usize = db.examples().unwrap().iter().map(|e| e.len()).sum();
        assert!(n >= 1);
        assert!(total <= SAMPLE_BUDGET, "stored {total} > budget {SAMPLE_BUDGET}");
    }
}

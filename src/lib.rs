// db/lang/diag are shared with the cj-shell bin (via #[path]); each target
// uses a subset.
#![allow(dead_code)]
mod trie;
mod db;
mod model;
mod lang;
mod context;
mod fetch;
mod index;
mod deps;
mod diag;
#[cfg(test)]
mod tests;
use crate::db::TrieDB;
use crate::index::ProjectIndex;
use crate::model::Model;
use crate::trie::{OpTN, Trie};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, RwLock};

use mlua::prelude::*;

/// A background model-completion request for the current line.
struct Req {
    filename: String,
    line: u32,
    prefix: String, // sig context already prepended
    suffix: String,
    error: Option<String>,
    grammar: Option<String>, // GBNF constraining to real symbols
}

type TxSlot = Arc<Mutex<Option<std::sync::mpsc::Sender<Req>>>>;

#[mlua::lua_module]
fn libchilljinn(lua: &Lua) -> LuaResult<LuaTable> {
    let exports = lua.create_table()?;

    // The .so runs inside nvim, so current_dir() is the session pwd.
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let (lang, version) = lang::detect(&cwd).unwrap_or_else(|| ("rust".into(), "stable".into()));
    let vkey = lang::minor(&version);

    // `base`: project def names (instant). `sugg`: the model's full-line
    // candidates. `index`: name->sig. `tx`: worker channel, Some while active.
    // Nothing loads until `activate()` (`:CJ start`).
    let base: Arc<Mutex<Trie>> = Arc::new(Mutex::new(Trie::new()));
    let sugg: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let index: Arc<RwLock<ProjectIndex>> = Arc::new(RwLock::new(ProjectIndex::empty()));
    let tx: TxSlot = Arc::new(Mutex::new(None));

    // activate(): index the project (bg), seed `base`, load the model worker.
    let activate = {
        let (base, sugg, index, tx) = (base.clone(), sugg.clone(), index.clone(), tx.clone());
        let (cwd, lang, vkey) = (cwd.clone(), lang.clone(), vkey.clone());
        lua.create_function(move |_, ()| {
            let mut slot = tx.lock().unwrap();
            if slot.is_some() {
                return Ok(false); // already active
            }
            {
                let (idx, base_bg, root) = (index.clone(), base.clone(), cwd.clone());
                let (l, vk) = (lang.clone(), vkey.clone());
                std::thread::spawn(move || {
                    let mut roots = vec![root.clone()];
                    roots.extend(deps::source_dirs(&l, &root));
                    let built = ProjectIndex::load_roots(&roots);
                    if let Ok(mut b) = base_bg.lock() {
                        for name in built.names() {
                            b.insert(name);
                        }
                    }
                    if let Ok(mut g) = idx.write() {
                        *g = built;
                    }
                    if let Ok(db) = TrieDB::new(&db::db_path()) {
                        if db.source_count().unwrap_or(0) == 0 {
                            let _ = db.load_sources(db::SOURCES_PATH);
                        }
                        let _ = fetch::populate_sources(&db, &l, &vk);
                    }
                });
            }
            let (t, rx) = std::sync::mpsc::channel::<Req>();
            spawn_model_worker(rx, sugg.clone());
            *slot = Some(t);
            Ok(true)
        })?
    };
    exports.set("activate", activate)?;

    // deactivate(): drop the worker channel (worker exits, model freed) and
    // depopulate every trie/index.
    let deactivate = {
        let (base, sugg, index, tx) = (base.clone(), sugg.clone(), index.clone(), tx.clone());
        lua.create_function(move |_, ()| {
            *tx.lock().unwrap() = None; // sender dropped -> worker recv() ends
            if let Ok(mut b) = base.lock() {
                *b = Trie::new();
            }
            if let Ok(mut s) = sugg.lock() {
                s.clear();
            }
            if let Ok(mut g) = index.write() {
                *g = ProjectIndex::empty();
            }
            Ok(())
        })?
    };
    exports.set("deactivate", deactivate)?;

    let db = TrieDB::new(&db::db_path()).unwrap();
    let last_key = Mutex::new(String::new());
    let complete = lua.create_function(
        move |this, (filename, line, prefix, suffix, use_grammar): (String, u32, String, String, bool)| {
            let word = context::trailing_ident(&prefix);
            let mut items = candidates(&base, word);
            if let Ok(s) = sugg.lock() {
                items.extend(s.iter().cloned());
            }

            // New line -> clear stale suggestions, kick a fresh gen (if active).
            let key = format!("{filename}:{line}");
            let changed = { let mut k = last_key.lock().unwrap(); std::mem::replace(&mut *k, key.clone()) != key };
            if changed {
                if let Ok(mut s) = sugg.lock() {
                    s.clear();
                }
                let (sigs, grammar) = {
                    let proj = index.read().unwrap_or_else(|e| e.into_inner());
                    let sigs = context::build(&db, &proj, &lang, &vkey, &prefix).unwrap_or_default();
                    let grammar = (use_grammar && context::is_reference(&prefix))
                        .then(|| proj.completion_grammar(word, 40, &lang))
                        .flatten();
                    (sigs, grammar)
                };
                let error = db.error_at(&filename, line).ok().flatten().map(|(c, m)| format!("{c}: {m}"));
                if let Some(t) = tx.lock().unwrap().as_ref() {
                    let _ = t.send(Req {
                        filename, line, prefix: format!("{sigs}{prefix}"), suffix, error, grammar,
                    });
                }
            }

            dedup(&mut items);
            this.create_sequence_from(items)
        },
    )?;
    exports.set("complete", complete)?;

    Ok(exports)
}

/// Spawn the worker that owns the model and fills `sugg` with full-line
/// candidates for the latest requested line.
fn spawn_model_worker(rx: Receiver<Req>, sugg: Arc<Mutex<Vec<String>>>) {
    std::thread::spawn(move || {
        let Ok(model) = Model::load() else { return }; // no model -> base only
        while let Ok(mut req) = rx.recv() {
            while let Ok(newer) = rx.try_recv() {
                req = newer; // debounce: only the latest line matters
            }
            let cands = model
                .complete_n(&req.filename, req.line, &req.prefix, &req.suffix, req.error.as_deref(), 3, req.grammar.as_deref(), None)
                .unwrap_or_default();
            // FIM continues from the cursor; prepend the typed word so the item
            // is the whole expression and cmp replaces the word cleanly — unless
            // the model already echoed the word.
            let word = context::trailing_ident(&req.prefix).to_string();
            let full: Vec<String> = cands
                .iter()
                .map(|c| if word.is_empty() || c.starts_with(&word) { c.clone() } else { format!("{word}{c}") })
                .collect();
            if let Ok(mut s) = sugg.lock() {
                *s = full;
            }
        }
    });
}

/// Completions of `word` from a trie: `word` + each suffix.
fn candidates(trie: &Mutex<Trie>, word: &str) -> Vec<String> {
    if word.is_empty() {
        return vec![]; // empty -> everything matches; let cmp filter otherwise
    }
    let t = trie.lock().unwrap();
    t.find(word)
        .map(|n| Some(n).get_all_words().into_iter().map(|s| format!("{word}{s}")).collect())
        .unwrap_or_default()
}

fn dedup(v: &mut Vec<String>) {
    let mut seen = std::collections::HashSet::new();
    v.retain(|s| seen.insert(s.clone()));
}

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
mod learn;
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

/// Worker messages: a completion request, or an `:CJ imply` distill run
/// (reply sent back over the one-shot channel).
enum Msg {
    Complete(Req),
    Imply(std::sync::mpsc::Sender<learn::Imply>),
}

type TxSlot = Arc<Mutex<Option<std::sync::mpsc::Sender<Msg>>>>;
/// Receiver for the in-flight `:CJ imply` run (polled, never blocked on).
type ImplySlot = Arc<Mutex<Option<std::sync::mpsc::Receiver<learn::Imply>>>>;

/// Map an imply outcome to the status string the lua side reports.
fn imply_status(r: learn::Imply) -> String {
    match r {
        learn::Imply::Added(n) => format!("added {n}"),
        learn::Imply::Empty => "empty".to_string(),
        learn::Imply::Full => "full".to_string(),
        learn::Imply::Failed => "failed".to_string(),
    }
}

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
            let (t, rx) = std::sync::mpsc::channel::<Msg>();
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
    let sample_lang = lang.clone();
    let imply_tx = tx.clone();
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
                    let _ = t.send(Msg::Complete(Req {
                        filename, line, prefix: format!("{sigs}{prefix}"), suffix, error, grammar,
                    }));
                }
            }

            dedup(&mut items);
            this.create_sequence_from(items)
        },
    )?;
    exports.set("complete", complete)?;

    // sample(code): store real-code snippets from the file into `examples`.
    // Own DB handle; tree-sitter chunking. Returns count stored.
    let sample = {
        let lang = sample_lang;
        lua.create_function(move |_, code: String| {
            let Ok(db) = TrieDB::new(&db::db_path()) else {
                return Ok(0usize);
            };
            Ok(learn::sample(&db, &lang, &code))
        })?
    };
    exports.set("sample", sample)?;

    // imply(): kick a distill run on the worker (owns the model) and return
    // immediately with the reply receiver stashed. Never blocks nvim — the lua
    // side polls `imply_poll()`. Returns "started" | "asleep" | "busy".
    let imply_slot: ImplySlot = Arc::new(Mutex::new(None));
    let imply = {
        let (tx, slot) = (imply_tx, imply_slot.clone());
        lua.create_function(move |_, ()| {
            let mut g = slot.lock().unwrap();
            if g.is_some() {
                return Ok("busy".to_string()); // a run is already in flight
            }
            let Some(t) = tx.lock().unwrap().clone() else {
                return Ok("asleep".to_string());
            };
            let (reply, back) = std::sync::mpsc::channel::<learn::Imply>();
            if t.send(Msg::Imply(reply)).is_err() {
                return Ok("asleep".to_string());
            }
            *g = Some(back);
            Ok("started".to_string())
        })?
    };
    exports.set("imply", imply)?;

    // imply_poll(): non-blocking check on the stashed run. Returns "pending"
    // while the worker is busy, the result status once ready, or "idle".
    let imply_poll = {
        let slot = imply_slot;
        lua.create_function(move |_, ()| {
            let mut g = slot.lock().unwrap();
            let Some(rx) = g.as_ref() else {
                return Ok("idle".to_string());
            };
            match rx.try_recv() {
                Ok(r) => {
                    *g = None;
                    Ok(imply_status(r))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => Ok("pending".to_string()),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    *g = None;
                    Ok("failed".to_string())
                }
            }
        })?
    };
    exports.set("imply_poll", imply_poll)?;

    Ok(exports)
}

/// Spawn the worker that owns the model and fills `sugg` with full-line
/// candidates for the latest requested line.
fn spawn_model_worker(rx: Receiver<Msg>, sugg: Arc<Mutex<Vec<String>>>) {
    std::thread::spawn(move || {
        let Ok(model) = Model::load() else { return }; // no model -> base only
        let db = TrieDB::new(&db::db_path()).ok();
        while let Ok(msg) = rx.recv() {
            // Drain: run every Imply, keep only the latest Complete (debounce).
            let mut latest: Option<Req> = None;
            let mut queue = vec![msg];
            while let Ok(m) = rx.try_recv() {
                queue.push(m);
            }
            for m in queue {
                match m {
                    Msg::Complete(req) => latest = Some(req),
                    Msg::Imply(reply) => {
                        let r = match &db {
                            Some(d) => learn::imply(&model, d),
                            None => learn::Imply::Failed,
                        };
                        let _ = reply.send(r);
                    }
                }
            }
            let Some(req) = latest else { continue };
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

use rusqlite::{Connection, OptionalExtension, Result};

pub struct TrieDB {
    conn: Connection,
}

pub const SOURCES_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/sources.txt");

/// `~/.local/share/chilljinn` — holds the DB and models. Created if missing.
pub fn data_dir() -> std::path::PathBuf {
    let d = dirs::data_dir().unwrap_or_else(|| ".".into()).join("chilljinn");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Path to the single SQLite file, in the data dir.
pub fn db_path() -> String {
    data_dir().join("chilljinn.db").to_string_lossy().into_owned()
}

impl TrieDB {
    pub fn new(path: &str) -> Result<Self> {
        let conn = Connection::open(path)?;

        // Verbatim signature + description per symbol, keyed by lang+version.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS api_sigs (
                lang TEXT NOT NULL,
                version TEXT NOT NULL,
                symbol TEXT NOT NULL,
                signature TEXT NOT NULL,
                description TEXT NOT NULL,
                PRIMARY KEY (lang, version, symbol)
            )",
            [],
        )?;

        // Sig fetch sources, one per lang. url may contain {version};
        // loaded_version marks the version last populated.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS doc_sources (
                lang TEXT PRIMARY KEY,
                url  TEXT NOT NULL,
                loaded_version TEXT
            )",
            [],
        )?;

        // Parsed compiler errors, replaced per file on each run.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS errors (
                file TEXT NOT NULL,
                line INTEGER NOT NULL,
                code TEXT NOT NULL,
                message TEXT NOT NULL,
                ts INTEGER DEFAULT (strftime('%s','now'))
            )",
            [],
        )?;

        // Explanation per error code, lazy-filled (`rustc --explain`).
        conn.execute(
            "CREATE TABLE IF NOT EXISTS error_docs (
                lang TEXT NOT NULL,
                code TEXT NOT NULL,
                explanation TEXT NOT NULL,
                PRIMARY KEY (lang, code)
            )",
            [],
        )?;

        // Pattern learning: `examples` = transient code snippets (`:CJ sample`),
        // cleared after `:CJ imply` distills them into `instructions` — persistent
        // style rules injected into the completion prompt.
        conn.execute(
            "CREATE TABLE IF NOT EXISTS examples (
                id INTEGER PRIMARY KEY,
                snippet TEXT NOT NULL,
                ts INTEGER DEFAULT (strftime('%s','now'))
            )",
            [],
        )?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS instructions (
                id INTEGER PRIMARY KEY,
                instruction TEXT NOT NULL UNIQUE,
                ts INTEGER DEFAULT (strftime('%s','now'))
            )",
            [],
        )?;

        Ok(Self { conn })
    }

    pub fn insert_example(&self, snippet: &str) -> Result<()> {
        self.conn.execute("INSERT INTO examples (snippet) VALUES (?1)", [snippet])?;
        Ok(())
    }
    pub fn examples(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT snippet FROM examples ORDER BY id")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }
    pub fn clear_examples(&self) -> Result<()> {
        self.conn.execute("DELETE FROM examples", [])?;
        Ok(())
    }
    pub fn insert_instruction(&self, instruction: &str) -> Result<()> {
        self.conn.execute("INSERT OR IGNORE INTO instructions (instruction) VALUES (?1)", [instruction])?;
        Ok(())
    }
    pub fn instructions(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT instruction FROM instructions ORDER BY id")?;
        stmt.query_map([], |r| r.get(0))?.collect()
    }
    pub fn clear_instructions(&self) -> Result<()> {
        self.conn.execute("DELETE FROM instructions", [])?;
        Ok(())
    }

    /// Replace all logged errors for `file` with a fresh parsed set
    /// (code, line, contents).
    pub fn replace_errors(&mut self, file: &str, rows: &[(String, u32, String)]) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM errors WHERE file = ?1", [file])?;
        for (code, line, msg) in rows {
            tx.execute(
                "INSERT INTO errors (file, line, code, message) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![file, line, code, msg],
            )?;
        }
        tx.commit()
    }

    /// Wipe all logged errors — the project compiled clean, nothing to warn on.
    pub fn clear_errors(&self) -> Result<()> {
        self.conn.execute("DELETE FROM errors", [])?;
        Ok(())
    }

    /// Drop errors older than `max_age_secs` — stale, likely already fixed.
    pub fn prune_errors(&self, max_age_secs: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM errors WHERE ts < strftime('%s','now') - ?1",
            [max_age_secs],
        )?;
        Ok(())
    }

    /// Error on a line as (code, message), if any. For the "cursor on error
    /// line, suggest fix" case.
    pub fn error_at(&self, file: &str, line: u32) -> Result<Option<(String, String)>> {
        self.conn.query_row(
            "SELECT code, message FROM errors WHERE file = ?1 AND line = ?2 ORDER BY ts DESC LIMIT 1",
            rusqlite::params![file, line],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()
    }

    pub fn explanation(&self, lang: &str, code: &str) -> Result<Option<String>> {
        self.conn.query_row(
            "SELECT explanation FROM error_docs WHERE lang = ?1 AND code = ?2",
            [lang, code],
            |r| r.get(0),
        ).optional()
    }

    pub fn insert_explanation(&self, lang: &str, code: &str, explanation: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO error_docs (lang, code, explanation) VALUES (?1, ?2, ?3)",
            [lang, code, explanation],
        )?;
        Ok(())
    }

    /// Sig rows for lang+version — 0 means "not populated for this version".
    pub fn content_count(&self, lang: &str, version: &str) -> Result<usize> {
        let s: u32 = self.conn.query_row(
            "SELECT count(*) FROM api_sigs WHERE lang=?1 AND version=?2", [lang, version], |r| r.get(0))?;
        Ok(s as usize)
    }

    pub fn source_count(&self) -> Result<usize> {
        self.conn.query_row("SELECT COUNT(*) FROM doc_sources", [], |r| r.get::<_, u32>(0))
            .map(|c| c as usize)
    }

    pub fn insert_source(&self, lang: &str, url: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO doc_sources (lang, url) VALUES (?1, ?2)",
            [lang, url],
        )?;
        Ok(())
    }

    /// Load `lang url` lines (whitespace-separated, `#` comments) into
    /// doc_sources. Setup-time only. Returns rows loaded.
    pub fn load_sources(&self, path: &str) -> Result<usize> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        let mut n = 0;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some((lang, url)) = line.split_once(char::is_whitespace) {
                self.insert_source(lang, url.trim())?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// Is this lang's source already populated for `version`? (-> no-op)
    pub fn source_loaded(&self, lang: &str, version: &str) -> Result<bool> {
        let loaded: Option<String> = self.conn.query_row(
            "SELECT loaded_version FROM doc_sources WHERE lang = ?1",
            [lang],
            |r| r.get::<_, Option<String>>(0),
        ).optional()?.flatten();
        Ok(loaded.as_deref() == Some(version))
    }

    /// Mark a lang's source populated for `version`.
    pub fn mark_source_loaded(&self, lang: &str, version: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE doc_sources SET loaded_version = ?2 WHERE lang = ?1",
            [lang, version],
        )?;
        Ok(())
    }

    /// Source URL for `lang` with {version} substituted. None if unset.
    pub fn source_url(&self, lang: &str, version: &str) -> Result<Option<String>> {
        let url: Option<String> = self.conn.query_row(
            "SELECT url FROM doc_sources WHERE lang = ?1",
            [lang],
            |row| row.get(0),
        ).optional()?;
        Ok(url.map(|u| u.replace("{version}", version)))
    }

    pub fn insert_api_sig(&self, lang: &str, version: &str, symbol: &str, signature: &str, description: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO api_sigs (lang, version, symbol, signature, description) VALUES (?1, ?2, ?3, ?4, ?5)",
            [lang, version, symbol, signature, description],
        )?;
        Ok(())
    }

    /// "signature — description" for `symbols` at lang+version. Exact-match
    /// only — sqlite-vec fuzzy retrieval is a later step. Missing keys skipped.
    pub fn api_sigs_for(&self, lang: &str, version: &str, symbols: &[String]) -> Result<Vec<String>> {
        if symbols.is_empty() {
            return Ok(vec![]);
        }
        let placeholders = std::iter::repeat_n("?", symbols.len()).collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT signature, description FROM api_sigs WHERE lang = ?1 AND version = ?2 AND symbol IN ({placeholders})"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let mut params: Vec<&dyn rusqlite::ToSql> = vec![&lang, &version];
        for s in symbols {
            params.push(s);
        }
        let rows = stmt.query_map(params.as_slice(), |row| {
            let sig: String = row.get(0)?;
            let desc: String = row.get(1)?;
            Ok(if desc.is_empty() { sig } else { format!("{sig} — {desc}") })
        })?.collect::<Result<Vec<String>, _>>()?;
        Ok(rows)
    }
}

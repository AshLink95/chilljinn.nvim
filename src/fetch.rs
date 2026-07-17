use crate::db::TrieDB;

/// Fetch a `doc_sources` URL (parseable code/stubs) and tree-sitter it into
/// sigs. Setup-time, network. Skipped if already loaded for this version;
/// fills only missing symbols.
pub fn populate_sources(db: &TrieDB, lang: &str, version: &str) -> anyhow::Result<()> {
    if db.source_loaded(lang, version)? {
        return Ok(());
    }
    let Some(url) = db.source_url(lang, version)? else { return Ok(()) };

    let code = http_get(&url)?;
    // let mut added = 0;
    for (symbol, signature, description) in crate::index::parse_defs(lang, &code) {
        if db.api_sigs_for(lang, version, std::slice::from_ref(&symbol))?.is_empty() {
            db.insert_api_sig(lang, version, &symbol, &signature, &description)?;
            // added += 1;
        }
    }
    db.mark_source_loaded(lang, version)?;
    // eprintln!("populated {added} sigs for {lang} {version} (grammar-parsed)");
    Ok(())
}

fn http_get(url: &str) -> anyhow::Result<String> {
    Ok(ureq::get(url).call()?.body_mut().read_to_string()?)
}

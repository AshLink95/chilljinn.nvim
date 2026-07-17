use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::{AddBos, LlamaModel, params::LlamaModelParams};
use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::sampling::LlamaSampler;
use std::num::NonZeroU32;
use std::time::{Duration, Instant};

/// Cap per side of the cursor fed to FIM (the editor can pass less).
const MAX_SIDE_CHARS: usize = 4000;

/// Line-comment marker by file extension (to stop/strip comments).
fn comment_of(filename: &str) -> &'static str {
    if filename.ends_with(".py") { "#" } else { "//" }
}
/// Wall-clock budget for a `complete_n` batch (all candidates together).
const GEN_BUDGET: Duration = Duration::from_millis(2000);

/// Last `max` chars, on a char boundary.
fn tail(s: &str, max: usize) -> &str {
    match s.char_indices().nth_back(max.saturating_sub(1)) {
        Some((i, _)) if s.len() > max => &s[i..],
        _ => s,
    }
}

/// First `max` chars, on a char boundary.
fn head(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

pub struct Model {
    backend: LlamaBackend,
    model: LlamaModel,
}

impl Model {
    pub fn load() -> anyhow::Result<Self> {
        llama_cpp_2::send_logs_to_tracing(llama_cpp_2::LogOptions::default());
        let backend = LlamaBackend::init()?;
        let model_path = std::fs::read_to_string(
            dirs::data_dir()
                .ok_or_else(|| anyhow::anyhow!("no data dir"))?
                .join("chilljinn/models/current_model"),
        )?;
        let model = LlamaModel::load_from_file(
            &backend,
            model_path.trim(),
            &LlamaModelParams::default().with_n_gpu_layers(u32::MAX),
        )?;
        Ok(Self { backend, model })
    }

    /// Greedy one-line FIM completion. `error`, if set, steers a fix.
    pub fn complete(&self, filename: &str, line: u32, prefix: &str, suffix: &str, error: Option<&str>, max_tokens: Option<usize>) -> anyhow::Result<String> {
        let prompt = build_prompt(filename, line, prefix, suffix, error);
        self.generate(&prompt, None, max_tokens.unwrap_or(1024), None, Some(Instant::now() + GEN_BUDGET), comment_of(filename))
    }

    /// Up to `n` distinct candidates in parallel: greedy best (candidate 0) +
    /// temperature samples, deduped. (No beam search in llama.cpp.)
    #[allow(clippy::too_many_arguments)]
    pub fn complete_n(&self, filename: &str, line: u32, prefix: &str, suffix: &str, error: Option<&str>, n: usize, grammar: Option<&str>, max_tokens: Option<usize>) -> anyhow::Result<Vec<String>> {
        // Serial: one GPU context at a time. Parallel OOMed (N contexts on
        // device) and didn't speed up (device already saturated per gen).
        let prompt = build_prompt(filename, line, prefix, suffix, error);
        let comment = comment_of(filename);
        let max = max_tokens.unwrap_or(256);
        let deadline = Instant::now() + GEN_BUDGET; // whole batch shares the budget
        let mut out = Vec::new();
        // Greedy best first, then samples until we have `n` or run out of time.
        let greedy = self.generate(&prompt, None, max, grammar, Some(deadline), comment)?.trim().to_string();
        if !greedy.is_empty() {
            out.push(greedy);
        }
        let mut seed = 0u32;
        while out.len() < n && (seed as usize) < 2 * n && Instant::now() < deadline {
            let c = self.generate(&prompt, Some(seed), max, grammar, Some(deadline), comment)?.trim().to_string();
            if !c.is_empty() && !out.contains(&c) {
                out.push(c);
            }
            seed += 1;
        }
        Ok(out)
    }

    /// Review code `examples` and derive NEW style rules not already in
    /// `existing`. One imperative rule per line. Chat prompt (not FIM).
    pub fn distill(&self, examples: &[String], existing: &[String]) -> anyhow::Result<Vec<String>> {
        let ex: String = examples.join("\n\n");
        let ex = ex.chars().take(2000).collect::<String>();
        let have = if existing.is_empty() { "(none yet)".to_string() } else { existing.join("\n") };
        let prompt = format!(
            "<|im_start|>system\nYou infer a programmer's coding style.<|im_end|>\n\
             <|im_start|>user\nStudy these code snippets:\n\n{ex}\n\n\
             Existing style rules:\n{have}\n\n\
             Output short imperative style rules that reproduce this style (naming, spacing, \
             error handling, idioms), one per line, no numbering. Only NEW rules not in the \
             existing list. If nothing new, output nothing.<|im_end|>\n<|im_start|>assistant\n"
        );
        let text = self.chat(&prompt, 400)?;
        Ok(text.lines().map(|l| l.trim_start_matches(['-', '*', ' ']).trim().to_string()).filter(|l| !l.is_empty()).collect())
    }

    /// Greedy chat decode to EOG (no inline stop). Bounded.
    fn chat(&self, prompt: &str, max: usize) -> anyhow::Result<String> {
        let mut ctx = self.model.new_context(
            &self.backend,
            LlamaContextParams::default().with_n_ctx(NonZeroU32::new(4096)),
        )?;
        let tokens = self.model.str_to_token(prompt, AddBos::Never)?;
        if tokens.len() >= 3500 {
            anyhow::bail!("prompt too long");
        }
        let mut batch = LlamaBatch::new(1024, 1);
        let last = tokens.len() - 1;
        for (i, &tok) in tokens.iter().enumerate() {
            batch.add(tok, i as i32, &[0], i == last)?;
        }
        ctx.decode(&mut batch)?;
        let mut sampler = LlamaSampler::greedy();
        let mut bytes = Vec::new();
        for (pos, _) in (tokens.len() as i32..).zip(0..max) {
            let tok = sampler.sample(&ctx, -1);
            if self.model.is_eog_token(tok) {
                break;
            }
            bytes.extend_from_slice(&self.model.token_to_piece_bytes(tok, 64, false, None)?);
            batch.clear();
            batch.add(tok, pos, &[0], true)?;
            ctx.decode(&mut batch)?;
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// One generation. `seed = None` -> greedy (deterministic); `Some` ->
    /// temperature sampling. `grammar` (GBNF) constrains output when set. Stops
    /// at the first newline (inline).
    fn generate(&self, prompt: &str, seed: Option<u32>, max: usize, grammar: Option<&str>, deadline: Option<Instant>, comment: &str) -> anyhow::Result<String> {
        let mut ctx = self.model.new_context(
            &self.backend,
            LlamaContextParams::default().with_n_ctx(NonZeroU32::new(4096)),
        )?;
        let tokens = self.model.str_to_token(prompt, AddBos::Never)?;
        let mut batch = LlamaBatch::new(1024, 1);
        let last = tokens.len() - 1;
        for (i, &tok) in tokens.iter().enumerate() {
            batch.add(tok, i as i32, &[0], i == last)?;
        }
        ctx.decode(&mut batch)?;

        // Grammar sampler (if any) first — it masks illegal tokens; then the
        // selector picks among what's left.
        let mut chain: Vec<LlamaSampler> = Vec::new();
        if let Some(g) = grammar {
            chain.push(LlamaSampler::grammar(&self.model, g, "root")?);
        }
        match seed {
            None => chain.push(LlamaSampler::greedy()),
            Some(s) => chain.extend([
                LlamaSampler::top_k(40),
                LlamaSampler::top_p(0.95, 1),
                LlamaSampler::temp(0.8),
                LlamaSampler::dist(s),
            ]),
        }
        let mut sampler = LlamaSampler::chain_simple(chain);

        let mut bytes = Vec::new();
        for (pos, _) in (tokens.len() as i32..).zip(0..max) {
            // Latency gate: stop if we've blown the wall-clock budget.
            if deadline.is_some_and(|d| Instant::now() >= d) {
                break;
            }
            let tok = sampler.sample(&ctx, -1);
            if self.model.is_eog_token(tok) {
                break;
            }
            bytes.extend_from_slice(&self.model.token_to_piece_bytes(tok, 64, false, None)?);
            // Stop at a code boundary: newline, statement end, or comment start.
            let cb = comment.as_bytes();
            if bytes.contains(&b'\n') || bytes.contains(&b';') || bytes.windows(cb.len()).any(|w| w == cb) {
                break;
            }
            batch.clear();
            batch.add(tok, pos, &[0], true)?;
            ctx.decode(&mut batch)?;
        }
        // Trim any trailing comment; keep one line.
        let mut out = String::from_utf8_lossy(&bytes).into_owned();
        if let Some(i) = out.find(comment) {
            out.truncate(i);
        }
        if let Some(i) = out.find('\n') {
            out.truncate(i);
        }
        Ok(out.trim_end().to_string())
    }
}

/// FIM prompt: file_sep (extension) + optional fix hint + fim prefix/suffix.
/// `prefix`/`suffix` are capped to bounded chunks around the cursor.
fn build_prompt(filename: &str, line: u32, prefix: &str, suffix: &str, error: Option<&str>) -> String {
    let prefix = tail(prefix, MAX_SIDE_CHARS);
    let suffix = head(suffix, MAX_SIDE_CHARS);
    let hint = match error {
        Some(e) => format!("// line {line}: fix error: {e}\n"),
        None => String::new(),
    };
    format!("<|file_sep|>{filename}\n{hint}<|fim_prefix|>{prefix}<|fim_suffix|>{suffix}<|fim_middle|>")
}

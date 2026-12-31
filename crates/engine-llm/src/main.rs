//! Text-generation worker. Speaks the framing in `common` over stdin/stdout.

use anyhow::{ensure, Context, Result};
use common::{read_msg, write_msg, LlmConfig, LlmRequest, Ready, WorkerReply};
use llama_cpp_2::context::{params::LlamaContextParams, LlamaContext};
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::{params::LlamaModelParams, LlamaChatMessage, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;
use llama_cpp_2::token::LlamaToken;
use std::io::BufReader;
use std::num::NonZeroU32;

const BATCH: usize = 512;

/// Prompt syntax. Known families are written by hand so that reasoning is
/// switched off and dictated text can never be read as control tokens.
enum Format {
    ChatMl { no_think: bool },
    Gemma4,
    Embedded,
}

struct Engine<'a> {
    model: &'a LlamaModel,
    ctx: LlamaContext<'a>,
    format: Format,
    /// Tokens currently held in the KV cache.
    cached: Vec<LlamaToken>,
}

impl<'a> Engine<'a> {
    fn new(model: &'a LlamaModel, ctx: LlamaContext<'a>) -> Self {
        let arch = model.meta_val_str("general.architecture").unwrap_or_default();
        let template = model.meta_val_str("tokenizer.chat_template").unwrap_or_default();
        let format = match arch.as_str() {
            "gemma4" => Format::Gemma4,
            _ if template.contains("<|im_start|>") => Format::ChatMl { no_think: template.contains("<think>") },
            _ => Format::Embedded,
        };
        Self { model, ctx, format, cached: Vec::new() }
    }

    fn tokenize(&self, req: &LlmRequest) -> Result<Vec<LlamaToken>> {
        let mut turns = vec![("system", req.system.as_str())];
        for (user, assistant) in &req.examples {
            turns.push(("user", user));
            turns.push(("assistant", assistant));
        }
        turns.push(("user", &req.user));

        let vocab = self.model.vocab();
        let mut tokens = Vec::new();
        if vocab.should_add_bos() {
            tokens.push(vocab.bos());
        }
        let (open, close, generate) = match &self.format {
            Format::Gemma4 => ("<|turn>", "<turn|>\n", "<|turn>model\n"),
            Format::ChatMl { no_think: true } => {
                ("<|im_start|>", "<|im_end|>\n", "<|im_start|>assistant\n<think>\n\n</think>\n\n")
            }
            Format::ChatMl { no_think: false } => ("<|im_start|>", "<|im_end|>\n", "<|im_start|>assistant\n"),
            Format::Embedded => {
                let chat = turns
                    .iter()
                    .map(|(role, text)| LlamaChatMessage::new(role.to_string(), text.replace('\0', "")))
                    .collect::<Result<Vec<_>, _>>()?;
                let prompt = self.model.apply_chat_template(&self.model.chat_template(None)?, &chat, true)?;
                tokens.extend(vocab.tokenize(prompt.as_bytes(), false, true));
                return Ok(tokens);
            }
        };
        for (role, text) in turns {
            let role = if role == "assistant" && matches!(self.format, Format::Gemma4) { "model" } else { role };
            tokens.extend(vocab.tokenize(format!("{open}{role}\n").as_bytes(), false, true));
            tokens.extend(vocab.tokenize(text.trim().as_bytes(), false, false));
            tokens.extend(vocab.tokenize(close.as_bytes(), false, true));
        }
        tokens.extend(vocab.tokenize(generate.as_bytes(), false, true));
        Ok(tokens)
    }

    /// Evaluates `prompt`, reusing whatever prefix is already in the cache.
    fn prefill(&mut self, prompt: &[LlamaToken]) -> Result<()> {
        let mut keep = self.cached.iter().zip(prompt).take_while(|(a, b)| a == b).count().min(prompt.len() - 1);
        if keep < self.cached.len() && !self.ctx.clear_kv_cache_seq(Some(0), Some(keep as u32), None)? {
            // Recurrent models cannot rewind part of a sequence.
            self.ctx.clear_kv_cache();
            keep = 0;
        }
        self.cached.truncate(keep);
        for chunk in prompt[keep..].chunks(BATCH) {
            let mut batch = LlamaBatch::new(BATCH, 1);
            for (i, token) in chunk.iter().enumerate() {
                let pos = self.cached.len() + i;
                batch.add(*token, pos as i32, &[0], pos + 1 == prompt.len())?;
            }
            self.ctx.decode(&mut batch)?;
            self.cached.extend_from_slice(chunk);
        }
        Ok(())
    }

    fn run(&mut self, req: &LlmRequest) -> Result<String> {
        let prompt = self.tokenize(req)?;
        let room = (self.ctx.n_ctx() as usize).saturating_sub(prompt.len());
        ensure!(room > req.max_tokens / 2, "text is too long for the model's context window");
        if let Err(e) = self.prefill(&prompt) {
            self.reset();
            return Err(e);
        }

        let vocab = self.model.vocab();
        let mut sampler = LlamaSampler::greedy();
        let mut bytes = Vec::new();
        let mut batch = LlamaBatch::new(1, 1);
        let mut finished = false;
        for _ in 0..req.max_tokens.min(room - 1) {
            let token = sampler.sample(&self.ctx, -1);
            if vocab.is_eog(token) {
                finished = true;
                break;
            }
            bytes.extend(vocab.token_to_piece(token, false, None));
            batch.clear();
            batch.add(token, self.cached.len() as i32, &[0], true)?;
            if let Err(e) = self.ctx.decode(&mut batch) {
                self.reset();
                return Err(e.into());
            }
            self.cached.push(token);
        }
        ensure!(finished, "the model did not finish its answer");
        Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
    }

    fn reset(&mut self) {
        self.ctx.clear_kv_cache();
        self.cached.clear();
    }
}

fn load(backend: &LlamaBackend, config: &LlmConfig) -> Result<LlamaModel> {
    let mut params = LlamaModelParams::default().with_n_gpu_layers(if config.cpu { 0 } else { 999 });
    if config.cpu {
        // Zero layers is not enough: compute would still be offloaded to the GPU.
        params = params.with_devices(&[])?;
    }
    LlamaModel::load_from_file(backend, &config.model, &params).with_context(|| format!("loading {}", config.model))
}

fn main() -> Result<()> {
    let mut input = BufReader::new(std::io::stdin().lock());
    let mut output = std::io::stdout().lock();

    let config: LlmConfig = read_msg(&mut input)?.context("no configuration received")?;
    let backend = LlamaBackend::init()?;
    let threads = std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).max(1)) as i32;
    let ctx_params = LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new(config.context))
        .with_n_batch(BATCH as u32)
        .with_n_threads(threads)
        .with_n_threads_batch(threads)
        // Keeps the whole window so the shared system prompt stays reusable.
        .with_swa_full(true);

    let fail = |output: &mut std::io::StdoutLock, e: anyhow::Error| -> ! {
        let _ = write_msg(output, &Ready { error: Some(format!("{e:#}")), ..Default::default() });
        std::process::exit(1)
    };
    let model = load(&backend, &config).unwrap_or_else(|e| fail(&mut output, e));
    let ctx = model.new_context(&backend, ctx_params).unwrap_or_else(|e| fail(&mut output, e.into()));
    let mut engine = Engine::new(&model, ctx);

    let device = if config.cpu {
        "CPU".to_owned()
    } else {
        llama_cpp_2::list_llama_ggml_backend_devices()
            .into_iter()
            .find(|d| !d.backend.eq_ignore_ascii_case("cpu"))
            .map_or("CPU".to_owned(), |d| format!("{} ({})", d.description, d.backend))
    };
    write_msg(&mut output, &Ready { device, error: None })?;

    while let Some(req) = read_msg::<LlmRequest>(&mut input)? {
        let reply = match engine.run(&req) {
            Ok(text) => WorkerReply { text, ..Default::default() },
            Err(e) => WorkerReply { error: Some(format!("{e:#}")), ..Default::default() },
        };
        write_msg(&mut output, &reply)?;
    }
    Ok(())
}

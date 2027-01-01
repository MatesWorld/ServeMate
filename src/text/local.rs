//! Text models that run on this computer, through llama.cpp. A request is a
//! prompt, exactly as the model should read it, and the reply is what the
//! model writes after it. These are small fine-tuned models that continue a
//! prompt; they take no separate instructions, unlike the chat providers.
//!
//! One worker thread owns llama.cpp: it loads one model at a time and runs
//! one request after another.
//!
//! Latency: the worker remembers the text the model read last. A caller that
//! knows how its next prompt starts sends that start ahead (`warm`), and the
//! request that follows only reads what is new. A reply that mostly copies a
//! known text (`draft`) is checked against it many tokens at a time.

use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use llama_cpp_2::context::params::LlamaContextParams;
use llama_cpp_2::context::LlamaContext;
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::LlamaModelParams;
use llama_cpp_2::model::LlamaModel;
use llama_cpp_2::token::LlamaToken;
use llama_cpp_2::LlamaStateSeqFlags;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use super::{ModelInfo, ProviderKind, ProviderStatus};
use crate::models::{Library, ModelKind};
use crate::problem::{Problem, ServerError};

pub const ID: &str = "local";
/// How many prompt tokens are decoded at a time: working memory, not a limit.
/// Sizing the batch to 128 (down from 512) cuts `s1_mini`'s logits scratch by
/// 4x (~260–350 MiB VRAM/RAM) while keeping short/medium dictations in a single
/// pass with zero quality loss.
const BATCH_TOKENS: usize = 128;
/// How many tokens a session holds at first. Most dictations fit under 512
/// tokens (warm prefix + prompt + reply); longer ones grow in `CONTEXT_GROW_STEP`
/// increments up to what the model was trained with.
const INITIAL_CONTEXT_TOKENS: usize = 512;
/// Granularity for growing a session past `INITIAL_CONTEXT_TOKENS`, avoiding
/// over-allocating double the KV cache for a slightly longer dictation.
const CONTEXT_GROW_STEP: usize = 256;
/// How long the text read ahead by `warm` is kept for the request it is for.
const WARM_KEEP: Duration = Duration::from_secs(600);
/// How long the text of a reply is kept, for a request that follows it up.
const REPLY_KEEP: Duration = Duration::from_secs(30);

/// One prompt for a model to continue.
#[derive(Debug, Deserialize)]
pub struct CompletionRequest {
    pub model: String,
    /// The exact text the model is fed, special tokens included.
    pub prompt: String,
    /// The most tokens the reply may hold.
    pub max_tokens: usize,
    /// Texts that end the reply; the reply stops before the first one.
    #[serde(default)]
    pub stop: Vec<String>,
    /// A text the reply is expected to mostly copy, up to where the first
    /// stop text would follow. It changes how fast the reply comes, never
    /// what the reply is.
    #[serde(default)]
    pub draft: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Completion {
    pub text: String,
    pub finish: Finish,
}

/// Why a reply ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Finish {
    /// The model ended its turn, or wrote a stop text.
    Stop,
    /// The reply reached `max_tokens`.
    Length,
    /// The model's context ran out.
    Context,
}

enum Job {
    Inspect(
        PathBuf,
        String,
        oneshot::Sender<anyhow::Result<[String; 2]>>,
    ),
    Complete {
        id: &'static str,
        path: PathBuf,
        request: CompletionRequest,
        reply: oneshot::Sender<Result<Completion, ServerError>>,
    },
    /// Loads a model ahead of the request that will use it, and reads the
    /// start of that request's prompt when the caller knows it.
    Load {
        id: &'static str,
        path: PathBuf,
        prompt: Option<String>,
    },
    /// Lets go of a model (`None`: whichever is loaded), then runs `then`
    /// before any other job: removing its file, which no queued request may
    /// load again first.
    Unload(Option<&'static str>, Box<dyn FnOnce() + Send>),
}

pub struct LocalText {
    library: Arc<Library>,
    worker: Option<(mpsc::Sender<Job>, JoinHandle<()>)>,
    closing: Arc<AtomicBool>,
}

impl Drop for LocalText {
    fn drop(&mut self) {
        // Metal tears down its device at process exit. Close the queue and
        // wait for the worker to free its session, model and backend first.
        if let Some((jobs, thread)) = self.worker.take() {
            // A disconnected channel still delivers queued model loads.
            self.closing.store(true, Ordering::Relaxed);
            drop(jobs);
            let _ = thread.join();
        }
    }
}

impl LocalText {
    pub fn new(library: Arc<Library>) -> Self {
        let (jobs, queue) = mpsc::channel();
        let closing = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&closing);
        let thread = std::thread::Builder::new()
            .name("text-model".into())
            .spawn(move || work(queue, &stop))
            .expect("start the text model thread");
        Self {
            library,
            worker: Some((jobs, thread)),
            closing,
        }
    }

    fn send(&self, job: Job) {
        let (jobs, _) = self.worker.as_ref().expect("worker lives until drop");
        let _ = jobs.send(job);
    }

    pub async fn inspect(
        &self,
        path: PathBuf,
        instructions: String,
    ) -> anyhow::Result<[String; 2]> {
        let (send, reply) = oneshot::channel();
        self.send(Job::Inspect(path, instructions, send));
        reply.await?
    }

    pub fn status(&self) -> ProviderStatus {
        let models: Vec<ModelInfo> = self
            .library
            .statuses()
            .into_iter()
            .filter(|model| model.kind == ModelKind::Text && model.installed)
            .map(|model| ModelInfo {
                efforts: Vec::new(),
                id: model.id.to_string(),
                name: model.name.to_string(),
                fast: false,
            })
            .collect();
        ProviderStatus {
            id: ID,
            name: "Models on this computer",
            kind: ProviderKind::Completion,
            ready: !models.is_empty(),
            problem: models.is_empty().then_some(Problem::NotInstalled),
            // Each of its models has a card of its own, with its own action
            // and whether it follows a writing style.
            action: None,
            link: None,
            writing_style: false,
            result: false,
            account: None,
            dictation_model: None,
            default_model: models
                .iter()
                .find(|m| !crate::models::is_custom(&m.id))
                .map(|model| model.id.clone()),
            models,
            fast: false,
            fast_allowed: false,
            fast_refused: false,
            effort: None,
            version: None,
            latest_version: None,
            install: None,
        }
    }

    pub async fn complete(&self, request: CompletionRequest) -> Result<Completion, ServerError> {
        let model = self.library.model(&request.model, ModelKind::Text)?;
        let path = self.library.installed(&model)?;
        if request.prompt.is_empty() || request.max_tokens == 0 {
            return Err(ServerError::new(
                Problem::BadRequest,
                "a prompt and max_tokens are needed",
            ));
        }
        let (reply, answer) = oneshot::channel();
        self.send(Job::Complete {
            id: model.id,
            path,
            request,
            reply,
        });
        answer
            .await
            .map_err(|_| ServerError::upstream("the text model stopped"))?
    }

    /// Loads `model` now, so a request that is about to come does not wait
    /// for it, and reads `prompt`, the start of that request's prompt. A
    /// model that is not installed is left alone.
    pub fn warm(&self, model: &str, prompt: Option<String>) {
        let Ok(model) = self.library.model(model, ModelKind::Text) else {
            return;
        };
        if let Ok(path) = self.library.installed(&model) {
            self.send(Job::Load {
                id: model.id,
                path,
                prompt: prompt.filter(|prompt| !prompt.is_empty()),
            });
        }
    }

    /// Runs `then` once `id` is not loaded: at once for a model this
    /// provider does not run, else on the worker after any running request,
    /// since a loaded model's file cannot be removed on Windows.
    pub async fn unloaded<T: Send + 'static>(
        &self,
        id: &str,
        then: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, ServerError> {
        let Ok(model) = self.library.model(id, ModelKind::Text) else {
            return Ok(then());
        };
        let (done, result) = oneshot::channel();
        self.send(Job::Unload(
            Some(model.id),
            Box::new(move || {
                let _ = done.send(then());
            }),
        ));
        result
            .await
            .map_err(|_| ServerError::upstream("the text model stopped"))
    }

    /// Lets go of whichever model is loaded, after any running request. The
    /// next request loads it again.
    pub fn unload(&self) {
        self.send(Job::Unload(None, Box::new(|| {})));
    }
}

/// The text the model read last: llama.cpp's context (its KV cache) and the
/// tokens in it. It borrows the model, so it lives only on the worker's stack.
struct Session<'a> {
    /// Always there, but while the session grows: the old context is freed
    /// before the larger one is made, so two are never held.
    context: Option<LlamaContext<'a>>,
    held: Vec<LlamaToken>,
    /// True for recurrent/hybrid models (`Emberon-2` / LFM2). Their `n_rs_seq`
    /// rollback snapshots are only valid for tokens decoded in the immediately
    /// preceding batch (`lfm2.cpp` writes slots `0..n_seq_tokens - 1`), so
    /// cross-request prefix truncation must clear state instead of calling
    /// `kv_cache_seq_rm`.
    recurrent: bool,
}

impl<'a> Session<'a> {
    fn context(&self) -> &LlamaContext<'a> {
        self.context.as_ref().expect("session has a context")
    }

    fn context_mut(&mut self) -> &mut LlamaContext<'a> {
        self.context.as_mut().expect("session has a context")
    }

    fn capacity(&self) -> usize {
        self.context().n_ctx() as usize
    }
}

/// What the worker does once the loaded model is done with.
enum Next {
    /// A job for another model.
    Job(Job),
    /// The model is to be let go of, then this runs.
    Unloaded(Box<dyn FnOnce() + Send>),
    /// The server is closing.
    Closed,
}

fn failed(what: &str, error: &dyn std::fmt::Display) -> ServerError {
    ServerError::upstream(format!("the text model could not {what}: {error}"))
}

/// The worker: llama.cpp and the loaded model never leave this thread.
fn work(queue: mpsc::Receiver<Job>, closing: &AtomicBool) {
    let mut backend: Option<LlamaBackend> = None;
    let mut waiting: Option<Job> = None;
    loop {
        let job = match waiting.take().map_or_else(|| queue.recv(), Ok) {
            Ok(job) => job,
            Err(_) => return,
        };
        if closing.load(Ordering::Relaxed) {
            return;
        }
        let (id, path) = match job {
            Job::Load { id, ref path, .. } | Job::Complete { id, ref path, .. } => {
                (id, path.clone())
            }
            Job::Inspect(path, instructions, reply) => {
                let result =
                    initialize(&mut backend).and_then(|b| inspect(b, &path, &instructions));
                let _ = reply.send(result);
                continue;
            }
            // Nothing is loaded here.
            Job::Unload(_, then) => {
                then();
                continue;
            }
        };
        let model = match load(&mut backend, id, &path) {
            Ok(model) => model,
            Err(error) => {
                match job {
                    Job::Complete { reply, .. } => {
                        let _ = reply.send(Err(error));
                    }
                    _ => log::warn!("{id} could not be loaded ahead: {}", error.message),
                }
                continue;
            }
        };
        let next = serve(
            backend.as_ref().expect("backend started"),
            id,
            &model,
            job,
            &queue,
            closing,
        );
        // Free this model before the next one takes its memory.
        drop(model);
        match next {
            Next::Job(job) => waiting = Some(job),
            Next::Unloaded(then) => then(),
            Next::Closed => return,
        }
    }
}

/// The model `id` from `path`; llama.cpp starts with the first one.
fn load(
    backend: &mut Option<LlamaBackend>,
    id: &str,
    path: &std::path::Path,
) -> Result<LlamaModel, ServerError> {
    let backend = initialize(backend).map_err(ServerError::upstream)?;
    let started = Instant::now();
    let params = LlamaModelParams::default().with_n_gpu_layers(u32::MAX);
    let model = LlamaModel::load_from_file(backend, path, &params)
        .map_err(|error| ServerError::upstream(format!("{id} could not be loaded: {error}")))?;
    log::info!("{id} loaded in {:?}", started.elapsed());
    Ok(model)
}

fn initialize(backend: &mut Option<LlamaBackend>) -> anyhow::Result<&LlamaBackend> {
    if backend.is_none() {
        let mut started = LlamaBackend::init()?;
        started.void_logs();
        *backend = Some(started);
    }
    Ok(backend.as_ref().expect("backend started"))
}

// Check the tensor layout and render the two sides of the turn once. No
// weights are allocated, and an existing dictation model can stay loaded.
fn inspect(
    backend: &LlamaBackend,
    path: &std::path::Path,
    instructions: &str,
) -> anyhow::Result<[String; 2]> {
    use anyhow::Context;
    use llama_cpp_2::model::LlamaChatMessage;
    let params = LlamaModelParams::default().with_no_alloc(true);
    let model = LlamaModel::load_from_file(backend, path, &params)
        .context("Choose a complete GGUF text or supported speech model.")?;
    let template = model
        .chat_template(None)
        .context("This GGUF has no chat template.")?;
    let marker = "TALKMATE_TRANSCRIPT_71F42985";
    let mut messages = Vec::new();
    if !instructions.is_empty() {
        messages.push(LlamaChatMessage::new("system".into(), instructions.into())?);
    }
    messages.push(LlamaChatMessage::new("user".into(), marker.into())?);
    let rendered = model
        .apply_chat_template(&template, &messages, true)
        .context("Unsupported chat template.")?;
    let (prefix, suffix) = rendered
        .split_once(marker)
        .context("The chat template omitted the transcript.")?;
    anyhow::ensure!(
        !suffix.contains(marker) && rendered.len() < 65536,
        "Unsupported chat template."
    );
    let vocab = model.vocab();
    let mut start = prefix.to_owned();
    let arch = model.meta_val_str("general.architecture")?;
    if (vocab.should_add_bos() || arch == "lfm2") && vocab.bos().0 >= 0 {
        if let Some(bos) = vocab.text(vocab.bos()).and_then(|t| t.to_str().ok()) {
            if !start.starts_with(bos) {
                start.insert_str(0, bos);
            }
        }
    }
    Ok([start, reply_start(&arch, template.to_str()?, suffix)])
}

/// Some templates open a thinking block themselves. Others expose it as
/// an option, while older Qwen templates don't advertise the switch.
fn reply_start(arch: &str, template: &str, suffix: &str) -> String {
    let mut end = suffix.to_owned();
    if !end.contains("</think>") {
        if end.trim_end().ends_with("<think>") {
            end.push_str("\n</think>\n\n");
        } else if matches!(
            arch,
            "qwen3" | "qwen3moe" | "qwen35" | "qwen35moe" | "smollm3"
        ) || (template.contains("enable_thinking") && template.contains("<think>"))
        {
            end.push_str("<think>\n\n</think>\n\n");
        }
    }
    end
}

/// Runs the jobs for the loaded model `id`, `first` and then the queue's,
/// until one needs the model gone.
fn serve(
    backend: &LlamaBackend,
    id: &'static str,
    model: &LlamaModel,
    first: Job,
    queue: &mpsc::Receiver<Job>,
    closing: &AtomicBool,
) -> Next {
    let mut session: Option<Session> = None;
    // When the session's memory is given back, if no request used it.
    let mut free_at = Instant::now();
    let mut first = Some(first);
    loop {
        let job = match first.take() {
            Some(job) => job,
            None if session.is_some() => {
                match queue.recv_timeout(free_at.saturating_duration_since(Instant::now())) {
                    Ok(job) => job,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        session = None;
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Next::Closed,
                }
            }
            // An imported model may be several GB. Release the weights too
            // after five idle minutes, keeping fast reuse for back-to-back turns.
            None if crate::models::is_custom(id) => {
                match queue.recv_timeout(Duration::from_secs(300)) {
                    Ok(job) => job,
                    Err(mpsc::RecvTimeoutError::Timeout) => return Next::Unloaded(Box::new(|| {})),
                    Err(_) => return Next::Closed,
                }
            }
            None => match queue.recv() {
                Ok(job) => job,
                Err(_) => return Next::Closed,
            },
        };
        if closing.load(Ordering::Relaxed) {
            return Next::Closed;
        }
        match job {
            Job::Inspect(path, instructions, reply) => {
                let _ = reply.send(inspect(backend, &path, &instructions));
            }
            Job::Unload(other, then) if other.is_none_or(|other| other == id) => {
                return Next::Unloaded(then)
            }
            Job::Unload(_, then) => then(),
            Job::Load { id: other, .. } | Job::Complete { id: other, .. } if other != id => {
                return Next::Job(job)
            }
            Job::Load { prompt: None, .. } => {}
            Job::Load {
                prompt: Some(prompt),
                ..
            } => {
                let started = Instant::now();
                let tokens = model.vocab().tokenize(prompt.as_bytes(), false, true);
                // A start too long for the model is left to the request.
                if tokens.is_empty() || tokens.len() >= model.n_ctx_train() as usize {
                    continue;
                }
                let read = open_session(backend, model, &mut session, tokens.len())
                    .and_then(|session| hold(backend, model, session, &tokens));
                match read {
                    Ok(()) => {
                        log::debug!(
                            "{id} read {} tokens ahead in {:?}",
                            tokens.len(),
                            started.elapsed()
                        );
                        free_at = Instant::now() + WARM_KEEP;
                    }
                    Err(error) => {
                        log::warn!("{id} could not read ahead: {}", error.message);
                        session = None;
                    }
                }
            }
            Job::Complete { request, reply, .. } => {
                let started = Instant::now();
                // The asker stops waiting when its dictation is cancelled.
                let result = generate(backend, model, &mut session, &request, &|| {
                    reply.is_closed() || closing.load(Ordering::Relaxed)
                });
                log::debug!(
                    "{id} replied in {:?} (success={})",
                    started.elapsed(),
                    result.is_ok()
                );
                if result.is_err() {
                    // What the session holds now is unknown.
                    session = None;
                }
                free_at = Instant::now() + REPLY_KEEP;
                let _ = reply.send(result);
            }
        }
    }
}

fn new_context<'a>(
    backend: &LlamaBackend,
    model: &'a LlamaModel,
    capacity: usize,
) -> Result<LlamaContext<'a>, ServerError> {
    // Half the logical count approximates the physical cores that matter.
    let threads = std::thread::available_parallelism().map_or(4, |count| count.get());
    let threads = (threads / 2).clamp(2, 8) as i32;
    // Keep F16 KV cache on desktop: Q8_0 KV only saves ~28 MiB at 512 ctx while
    // slowing S1-mini on Vulkan/CPU (+17–22%) and corrupting numbers on Emberon-2.
    let mut params = LlamaContextParams::default()
        .with_n_ctx(NonZeroU32::new(capacity as u32))
        .with_n_batch(BATCH_TOKENS as u32)
        .with_n_ubatch(BATCH_TOKENS as u32)
        .with_n_threads(threads)
        .with_n_threads_batch(threads)
        .with_flash_attention_policy(llama_cpp_sys_2::LLAMA_FLASH_ATTN_TYPE_ENABLED);
    if model.is_recurrent() || model.is_hybrid() {
        // Reserve recurrent-state snapshot slots so speculative drafting can
        // roll back disagreed tokens in O(1) without clearing state.
        params = params.with_n_rs_seq(draft_batch_tokens(backend, model) as u32);
    }
    model
        .new_context(backend, params)
        .map_err(|error| failed("start", &error))
}

fn session_capacity(required: usize, trained: usize) -> usize {
    INITIAL_CONTEXT_TOKENS
        .max(required)
        .div_ceil(CONTEXT_GROW_STEP)
        .saturating_mul(CONTEXT_GROW_STEP)
        .min(trained)
}

/// The session; a new one, with room for `required` tokens, when there is none.
fn open_session<'s, 'a>(
    backend: &LlamaBackend,
    model: &'a LlamaModel,
    session: &'s mut Option<Session<'a>>,
    required: usize,
) -> Result<&'s mut Session<'a>, ServerError> {
    if session.is_none() {
        let capacity = session_capacity(required, model.n_ctx_train() as usize);
        *session = Some(Session {
            context: Some(new_context(backend, model, capacity)?),
            held: Vec::new(),
            recurrent: model.is_recurrent() || model.is_hybrid(),
        });
    }
    Ok(session.as_mut().expect("session opened"))
}

/// Makes the session hold exactly `tokens`, growing it when they need more
/// room. What it already holds of their start is not read again.
fn hold<'a>(
    backend: &LlamaBackend,
    model: &'a LlamaModel,
    session: &mut Session<'a>,
    tokens: &[LlamaToken],
) -> Result<(), ServerError> {
    if session.held == tokens {
        return Ok(());
    }
    // What is not wanted goes first, so growing does not read it again.
    keep_common_start(session, tokens);
    grow(backend, model, session, tokens.len())?;
    read_from_common_start(session, tokens)
}

/// Gives the session room for `required` tokens, if it has less: rounded up
/// in `CONTEXT_GROW_STEP` increments, up to what the model was trained with.
/// What the session read moves into the larger one, so a long prompt read
/// ahead is not read again. It is read again only if it cannot move.
fn grow<'a>(
    backend: &LlamaBackend,
    model: &'a LlamaModel,
    session: &mut Session<'a>,
    required: usize,
) -> Result<(), ServerError> {
    let current = session.capacity();
    if required <= current {
        return Ok(());
    }
    let capacity = session_capacity(required, model.n_ctx_train() as usize);
    let held = std::mem::take(&mut session.held);
    let read = (!held.is_empty())
        .then(|| {
            session
                .context()
                .state_seq_get(0, LlamaStateSeqFlags::empty())
        })
        .and_then(Result::ok);
    session.context = None;
    session.context = Some(new_context(backend, model, capacity)?);
    if let Some(read) = read {
        if session.context_mut().state_seq_set(&read, 0).is_ok() {
            session.held = held;
            return Ok(());
        }
        session.context_mut().clear_kv_cache();
    }
    read_from_common_start(session, &held)
}

/// Reads into the session what it does not hold of `tokens` yet, and drops
/// what it holds past the start it shares with them. The model then knows
/// its choice after the last token. The session must have the room.
fn read_from_common_start(session: &mut Session, tokens: &[LlamaToken]) -> Result<(), ServerError> {
    let common = keep_common_start(session, tokens);
    for chunk in tokens[common..].chunks(BATCH_TOKENS) {
        let start = session.held.len();
        let mut batch = LlamaBatch::new(chunk.len(), 1);
        for (offset, token) in chunk.iter().enumerate() {
            let position = start + offset;
            batch
                .add(*token, position as i32, &[0], position + 1 == tokens.len())
                .map_err(|error| failed("read the prompt", &error))?;
        }
        session
            .context_mut()
            .decode(&mut batch)
            .map_err(|error| failed("read the prompt", &error))?;
        session.held.extend_from_slice(chunk);
    }
    Ok(())
}

/// Drops what the session holds past the start it shares with `tokens`, and
/// returns how many tokens stay. The last token is always read again, since
/// the model's next choice comes from reading it.
fn keep_common_start(session: &mut Session, tokens: &[LlamaToken]) -> usize {
    let common = common_start(&session.held, tokens).min(tokens.len().saturating_sub(1));
    if common < session.held.len() {
        if session.recurrent {
            clear(session);
            return 0;
        }
        if !drop_from(session, common) {
            return 0;
        }
    }
    common
}

fn clear(session: &mut Session) {
    session.context_mut().clear_kv_cache();
    session.held.clear();
}

/// How many tokens `held` and `wanted` share from their start.
fn common_start<T: PartialEq>(held: &[T], wanted: &[T]) -> usize {
    held.iter()
        .zip(wanted)
        .take_while(|(held, wanted)| held == wanted)
        .count()
}

/// Drops the held tokens from `position` on. A session that cannot drop part
/// of what it holds is emptied, and false is returned.
fn drop_from(session: &mut Session, position: usize) -> bool {
    let dropped = session
        .context_mut()
        .kv_cache_seq_rm(0, Some(position as u32), None)
        .is_ok();
    if dropped {
        session.held.truncate(position);
    } else {
        clear(session);
    }
    dropped
}

/// How many tokens one step reads: the model's latest choice together with
/// drafted ones, filling the batch to a multiple of this. A graphics card
/// reads up to 32 tokens in about the time of four; on a processor the cost
/// grows with the batch, and 9 does best. Hybrid/recurrent models (`Emberon-2`)
/// snapshot recurrent state across `n_rs_seq` slots for rollback: 16 on GPU
/// (32 overflows `lfm2.cpp`'s graph node limit) and 9 on CPU.
fn draft_batch_tokens(backend: &LlamaBackend, model: &LlamaModel) -> usize {
    if model.is_recurrent() || model.is_hybrid() {
        if backend.supports_gpu_offload() {
            16
        } else {
            9
        }
    } else if backend.supports_gpu_offload() {
        32
    } else {
        9
    }
}

/// Writes the reply to `request`. It stops early, with an error, once
/// `dropped` says nobody waits for the reply any more.
fn generate<'a>(
    backend: &LlamaBackend,
    model: &'a LlamaModel,
    session: &mut Option<Session<'a>>,
    request: &CompletionRequest,
    dropped: &dyn Fn() -> bool,
) -> Result<Completion, ServerError> {
    let vocab = model.vocab();
    // The prompt carries its own special tokens, so none is added.
    let prompt = vocab.tokenize(request.prompt.as_bytes(), false, true);
    if prompt.is_empty() {
        return Err(ServerError::new(Problem::BadRequest, "the prompt is empty"));
    }
    let trained = model.n_ctx_train() as usize;
    if prompt.len() >= trained {
        return Ok(Completion {
            text: String::new(),
            finish: Finish::Context,
        });
    }
    // The draft ends where the reply will, so a finished copy also drafts
    // the end of the turn.
    let mut source = request.draft.as_ref().map_or_else(Vec::new, |draft| {
        let end = request.stop.first().map_or("", String::as_str);
        vocab.tokenize(format!("{draft}{end}").as_bytes(), false, true)
    });
    // No reply is longer than this, and every step searches the draft.
    source.truncate(trained);
    // Room for the whole reply now, while little is held: growing later reads
    // everything again. A drafted reply is about as long as its draft.
    let expected = if source.is_empty() {
        request.max_tokens
    } else {
        (source.len() + source.len() / 4).min(request.max_tokens)
    };
    let room = (prompt.len() + expected + 1).min(trained);
    let session = open_session(backend, model, session, room)?;
    // What is not wanted goes first, so growing does not read it again.
    keep_common_start(session, &prompt);
    grow(backend, model, session, room)?;
    let common = session.held.len();
    let batch_tokens = draft_batch_tokens(backend, model);
    let mut drafter = Drafter::new(source, &prompt);
    // Tokens the model chose that the reply has not taken yet. Only the last
    // of them is not held.
    let mut chosen = read_and_check(
        backend,
        model,
        session,
        &mut drafter,
        &prompt[common..],
        batch_tokens,
    )?;
    let mut bytes: Vec<u8> = Vec::new();
    let mut generated = 0usize;
    let finish = loop {
        if dropped() {
            return Err(ServerError::upstream("the request was dropped"));
        }
        if chosen.is_empty() {
            if session.held.len() >= trained {
                break Finish::Context;
            }
            let latest = [drafter.last()];
            chosen = read_and_check(backend, model, session, &mut drafter, &latest, batch_tokens)?;
        }
        let token = chosen.pop_front().expect("a step chooses a token");
        if vocab.is_eog(token) {
            break Finish::Stop;
        }
        drafter.observe(token);
        // Keep control markers visible to the client's output checks.
        bytes.extend(vocab.token_to_piece(token, crate::models::is_custom(&request.model), None));
        if let Some(end) = first_stop(&bytes, &request.stop) {
            bytes.truncate(end);
            break Finish::Stop;
        }
        generated += 1;
        if generated >= request.max_tokens {
            break Finish::Length;
        }
    };
    Ok(Completion {
        text: String::from_utf8_lossy(&bytes).into_owned(),
        finish,
    })
}

/// Reads `pending`, the tokens the session does not hold yet, together with
/// a draft of what follows them. Returns the drafted tokens the model agrees
/// with and then its own next choice. The session keeps `pending` and the
/// agreed draft; the last returned token is not held yet.
///
/// The model checks every drafted token in the one read, so the result is
/// the text it would write one token at a time, in a fraction of the reads.
fn read_and_check<'a>(
    backend: &LlamaBackend,
    model: &'a LlamaModel,
    session: &mut Session<'a>,
    drafter: &mut Drafter,
    pending: &[LlamaToken],
    batch_tokens: usize,
) -> Result<VecDeque<LlamaToken>, ServerError> {
    let read = session.held.len() + pending.len();
    grow(backend, model, session, read)?;
    // The draft rides in the batch with the last pending token, and never
    // grows the session for tokens that may be dropped.
    let last_batch = (pending.len() - 1) % BATCH_TOKENS + 1;
    let room = ((batch_tokens - last_batch % batch_tokens) % batch_tokens)
        .min(BATCH_TOKENS - last_batch)
        .min(session.capacity().saturating_sub(read));
    let draft = drafter.propose(room);
    let mut tokens = pending.to_vec();
    tokens.extend_from_slice(&draft);
    for (index, chunk) in tokens.chunks(BATCH_TOKENS).enumerate() {
        let start = session.held.len();
        let mut batch = LlamaBatch::new(chunk.len(), 1);
        for (offset, token) in chunk.iter().enumerate() {
            // From the last pending token on, reading a token gives the
            // model's choice of the one after it.
            let chooses = index * BATCH_TOKENS + offset + 1 >= pending.len();
            batch
                .add(*token, (start + offset) as i32, &[0], chooses)
                .map_err(|error| failed("continue", &error))?;
        }
        session
            .context_mut()
            .decode(&mut batch)
            .map_err(|error| failed("continue", &error))?;
        session.held.extend_from_slice(chunk);
    }

    let mut chosen = VecDeque::with_capacity(draft.len() + 1);
    loop {
        let index = (last_batch - 1 + chosen.len()) as i32;
        let next = likeliest(session.context().get_logits_ith(index));
        chosen.push_back(next);
        if draft.get(chosen.len() - 1) != Some(&next) {
            break;
        }
    }
    let agreed = chosen.len() - 1;
    drafter.agreed(agreed);
    let keep = read + agreed;
    if keep < session.held.len() {
        let kept = session.held[..keep].to_vec();
        if !drop_from(session, keep) {
            read_from_common_start(session, &kept)?;
        }
    }
    Ok(chosen)
}

/// The token with the highest score, exactly as llama.cpp's greedy sampler
/// picks it, without the list of every token it builds for each choice. Equal
/// scores go to the first token. A score that is not a number never wins,
/// unless it is the first one, which nothing then beats.
fn likeliest(scores: &[f32]) -> LlamaToken {
    // Separate lanes let the compiler compare many scores at once.
    let mut lanes = [scores[0]; 16];
    let chunks = scores.chunks_exact(lanes.len());
    let rest = chunks.remainder();
    for chunk in chunks {
        for (lane, &score) in lanes.iter_mut().zip(chunk) {
            *lane = if score > *lane { score } else { *lane };
        }
    }
    let highest = lanes
        .iter()
        .chain(rest)
        .fold(scores[0], |a, &b| if b > a { b } else { a });
    let first = scores.iter().position(|&score| score == highest);
    LlamaToken(first.unwrap_or(0) as i32)
}

/// Drafts a reply from the text it is expected to copy: the tokens that
/// followed the reply's last one to three tokens there, the longest match
/// first. Of equally long matches, the nearest at or after where the last
/// agreed draft ended wins, then the nearest before it, so drafts move
/// forward through the source as the reply does. Before the reply starts, a
/// prompt that matches nothing drafts the source from its beginning.
struct Drafter {
    source: Vec<LlamaToken>,
    /// The prompt's end and the reply so far; only the last few matter.
    recent: Vec<LlamaToken>,
    started: bool,
    cursor: usize,
    proposed_at: usize,
}

impl Drafter {
    const LONGEST_MATCH: usize = 3;

    fn new(source: Vec<LlamaToken>, prompt: &[LlamaToken]) -> Self {
        Self {
            source,
            recent: prompt[prompt.len().saturating_sub(Self::LONGEST_MATCH)..].to_vec(),
            started: false,
            cursor: 0,
            proposed_at: 0,
        }
    }

    fn observe(&mut self, token: LlamaToken) {
        self.recent.push(token);
        self.started = true;
    }

    fn last(&self) -> LlamaToken {
        *self.recent.last().expect("the prompt is never empty")
    }

    fn propose(&mut self, limit: usize) -> Vec<LlamaToken> {
        if limit == 0 {
            return Vec::new();
        }
        let Some(start) = self.continuation().or((!self.started).then_some(0)) else {
            return Vec::new();
        };
        self.proposed_at = start;
        self.source[start..(start + limit).min(self.source.len())].to_vec()
    }

    /// Where the source continues the longest matching end of `recent`.
    fn continuation(&self) -> Option<usize> {
        (1..=Self::LONGEST_MATCH.min(self.recent.len()))
            .rev()
            .find_map(|length| {
                let end = &self.recent[self.recent.len() - length..];
                self.source
                    .windows(length)
                    .enumerate()
                    .filter(|(_, window)| *window == end)
                    .map(|(start, _)| start + length)
                    .filter(|&end| end < self.source.len())
                    .min_by_key(|&end| (end < self.cursor, end.abs_diff(self.cursor)))
            })
    }

    fn agreed(&mut self, count: usize) {
        if count > 0 {
            self.cursor = self.proposed_at + count;
        }
    }
}

/// Where the earliest of `stops` begins in `bytes`.
fn first_stop(bytes: &[u8], stops: &[String]) -> Option<usize> {
    stops
        .iter()
        .filter(|stop| !stop.is_empty())
        .filter_map(|stop| {
            bytes
                .windows(stop.len())
                .position(|window| window == stop.as_bytes())
        })
        .min()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Home;

    #[test]
    fn shutdown_skips_work_already_in_the_queue() {
        let (jobs, queue) = mpsc::channel();
        let (sent, ran) = mpsc::channel();
        jobs.send(Job::Unload(None, Box::new(move || sent.send(()).unwrap())))
            .unwrap();
        drop(jobs);

        work(queue, &AtomicBool::new(true));
        assert_eq!(ran.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn imported_templates_close_thinking_exactly_once() {
        let closed = "<think>\n\n</think>\n\n";
        assert_eq!(reply_start("qwen35", "", ""), closed);
        assert_eq!(reply_start("new", "enable_thinking <think>", ""), closed);
        assert_eq!(reply_start("new", "", "<think>\n"), closed);
        assert_eq!(reply_start("qwen3moe", "", closed), closed);
        assert_eq!(reply_start("lfm2", "preserve_thinking <think>", ""), "");
    }

    #[test]
    fn the_likeliest_token_is_the_one_a_greedy_sampler_picks() {
        // llama.cpp's own loop.
        let greedy = |scores: &[f32]| {
            (1..scores.len()).fold(0, |best, i| if scores[i] > scores[best] { i } else { best })
        };
        let (nan, inf) = (f32::NAN, f32::INFINITY);
        let odd = [nan, inf, -inf, 0.0, -0.0, f32::MIN, f32::MAX, 1.0];
        // Every place in the first lanes, the later ones and the rest.
        for length in 1..=40 {
            for low in odd {
                for high in odd {
                    for first in 0..length {
                        for second in first..length {
                            let mut scores = vec![low; length];
                            scores[first] = high;
                            scores[second] = high;
                            let picked = likeliest(&scores).0 as usize;
                            assert_eq!(picked, greedy(&scores), "{scores:?}");
                        }
                    }
                }
            }
        }
        assert_eq!(likeliest(&[1.0, 3.0, nan, 3.0]).0, 1);
        assert_eq!(likeliest(&[nan, 3.0, inf]).0, 0);
        assert_eq!(likeliest(&[-inf; 20]).0, 0);
    }

    #[test]
    fn session_capacity_starts_at_512_and_grows_in_256_steps() {
        assert_eq!(session_capacity(1, 32768), 512);
        assert_eq!(session_capacity(512, 32768), 512);
        assert_eq!(session_capacity(513, 32768), 768);
        assert_eq!(session_capacity(768, 32768), 768);
        assert_eq!(session_capacity(769, 32768), 1024);
        assert_eq!(session_capacity(50000, 32768), 32768);
    }

    #[test]
    fn a_reply_ends_before_the_earliest_stop_text() {
        let stops = ["<|im_end|>".to_string(), "\n\n".to_string(), String::new()];
        assert_eq!(first_stop(b"Hello.<|im_end|>", &stops), Some(6));
        assert_eq!(first_stop(b"Hello.\n\nMore<|im_end|>", &stops), Some(6));
        // Half a stop text is not one yet.
        assert_eq!(first_stop(b"Hello.<|im_", &stops), None);
        assert_eq!(first_stop(b"Hello.", &[]), None);
    }

    #[test]
    fn a_draft_follows_the_reply_through_its_source() {
        let tokens = |ids: &[i32]| ids.iter().map(|id| LlamaToken(*id)).collect::<Vec<_>>();
        // The source says "1 2 3 1 2 4"; the prompt ends in something else.
        let mut drafter = Drafter::new(tokens(&[1, 2, 3, 1, 2, 4]), &tokens(&[9]));
        // Before the reply starts, the source is drafted from its beginning.
        assert_eq!(drafter.propose(2), tokens(&[1, 2]));
        drafter.agreed(2);
        drafter.observe(LlamaToken(1));
        drafter.observe(LlamaToken(2));
        // "1 2" is in the source twice; the draft goes on from the first.
        assert_eq!(drafter.propose(8), tokens(&[3, 1, 2, 4]));
        drafter.agreed(3);
        for id in [3, 1, 2] {
            drafter.observe(LlamaToken(id));
        }
        // Now past the first "1 2", the second one is the nearer.
        assert_eq!(drafter.propose(8), tokens(&[4]));
        // A reply that leaves the source drafts nothing.
        drafter.observe(LlamaToken(7));
        assert_eq!(drafter.propose(8), tokens(&[]));
    }

    /// Needs a text model: `SERVEMATE_TEST_TEXT_MODEL` is its file.
    #[test]
    #[ignore = "requires SERVEMATE_TEST_TEXT_MODEL and native inference hardware"]
    fn reading_ahead_and_a_draft_change_no_reply() {
        let path = crate::config::env("TEST_TEXT_MODEL").unwrap();
        let mut backend = None;
        let model = load(&mut backend, "test", std::path::Path::new(&path)).unwrap();
        let backend = backend.as_ref().unwrap();
        let start = "<|im_start|>user
Repeat this text exactly.
";
        let request = |text: &str, draft: Option<&str>| CompletionRequest {
            model: String::new(),
            prompt: format!(
                "{start}{text}<|im_end|>
<|im_start|>assistant
"
            ),
            max_tokens: 96,
            stop: vec!["<|im_end|>".into()],
            draft: draft.map(Into::into),
        };
        let texts = [
            "so um the meeting is on tuesday at ten and i will send the notes after it",
            "hello",
            // Longer than the session starts with, so it grows mid-request.
            &"one two three four five six seven eight nine ten ".repeat(250),
        ];
        for text in texts {
            let waited_for = || false;
            let plain = generate(
                backend,
                &model,
                &mut None,
                &request(text, None),
                &waited_for,
            )
            .unwrap();
            // The session of an earlier reply, the start read ahead, a draft.
            let mut session = None;
            let other = request("something else", None);
            generate(backend, &model, &mut session, &other, &waited_for).unwrap();
            let ahead = model.vocab().tokenize(start.as_bytes(), false, true);
            let opened = open_session(backend, &model, &mut session, ahead.len()).unwrap();
            hold(backend, &model, opened, &ahead).unwrap();
            let drafted = request(text, Some(text));
            let fast = generate(backend, &model, &mut session, &drafted, &waited_for).unwrap();
            assert_eq!(fast, plain, "{:.40}", text);
            // A draft the reply does not follow costs time only.
            let misled = request(text, Some("nothing like the reply at all"));
            let misled = generate(backend, &model, &mut session, &misled, &waited_for).unwrap();
            // A reply nobody waits for is not written.
            assert!(generate(backend, &model, &mut session, &drafted, &|| true).is_err());
            assert_eq!(misled, plain, "{:.40}", text);
            // Most of the prompt read ahead in the smallest session: what it
            // read moves to a larger one for the reply.
            let prompt = model
                .vocab()
                .tokenize(drafted.prompt.as_bytes(), false, true);
            let mut session = None;
            let opened = open_session(backend, &model, &mut session, 1).unwrap();
            let ahead = &prompt[..(prompt.len() - 2).min(INITIAL_CONTEXT_TOKENS - 8)];
            hold(backend, &model, opened, ahead).unwrap();
            let moved = generate(backend, &model, &mut session, &drafted, &waited_for).unwrap();
            assert_eq!(moved, plain, "{:.40}", text);
        }
    }

    #[tokio::test]
    async fn the_provider_is_not_ready_until_a_text_model_is_downloaded() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalText::new(Arc::new(Library::new(&Home::at(dir.path()))));
        let status = local.status();
        assert!(!status.ready);
        assert_eq!(status.problem, Some(Problem::NotInstalled));
        let request = |model: &str| CompletionRequest {
            model: model.into(),
            prompt: "Hello".into(),
            max_tokens: 8,
            stop: Vec::new(),
            draft: None,
        };
        let error = local.complete(request("s1_mini")).await.unwrap_err();
        assert_eq!(error.problem, Problem::NotInstalled);
        // A speech model is not a text model.
        let error = local.complete(request("qwen3_asr")).await.unwrap_err();
        assert_eq!(error.problem, Problem::UnknownModel);
    }
}

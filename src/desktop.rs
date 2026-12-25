//! Private, local newline-JSON transport for bundled desktop applications.
//! No listener, shell, credential file, or authentication token in argv/env.
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::agent::Agent;
use crate::config::{
    Config, DEFAULT_MODEL, ModelKind, ProviderKind, fallback_model_options, model_kind_for_id,
};
use crate::tools::{Confirmation, Confirmer, ToolContext};

const FRAME_PREFIX: &str = "FINN_EVENT ";
static ENABLED: AtomicBool = AtomicBool::new(false);
static OUTPUT_FAILED: AtomicBool = AtomicBool::new(false);
static TASK_ID: Mutex<Option<String>> = Mutex::new(None);
static RECEIPT_STATE: Mutex<Option<ReceiptState>> = Mutex::new(None);
const MAX_COMMAND_BYTES: usize = 128 * 1024;
/// Both desktop clients reject frames above 4 MiB. Keep a full MiB of
/// headroom after JSON escaping and envelope serialization.
const MAX_OUTBOUND_FRAME_BYTES: usize = 3 * 1024 * 1024;
const OUTBOUND_LIMIT_MESSAGE: &str = "Desktop event exceeded the safe frame limit.";
const MAX_PUBLIC_STEPS: u64 = 64;
const MAX_STEP_TITLE_BYTES: usize = 160;
const MAX_ARTIFACT_PATH_BYTES: usize = 4096;
const MAX_ARTIFACT_NAME_BYTES: usize = 255;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum StepKind {
    Read,
    Write,
    Mail,
    Web,
    System,
    Delegate,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum StepStatus {
    Running,
    Completed,
    Failed,
    Denied,
    Uncertain,
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ArtifactEffect {
    Created,
    Changed,
    CreatedOrChanged,
    Trashed,
    Saved,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct PublicArtifact {
    effect: ArtifactEffect,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct PublicStep {
    index: u64,
    kind: StepKind,
    title: &'static str,
    status: StepStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    artifact: Option<PublicArtifact>,
    #[serde(skip)]
    mutation: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReceiptStatus {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Default)]
struct ReceiptState {
    steps: Vec<PublicStep>,
    truncated: bool,
}

impl ReceiptState {
    fn start_step(
        &mut self,
        index: u64,
        tool: &str,
        arguments: &str,
        home: &Path,
    ) -> Option<PublicStep> {
        if index == 0 || index > MAX_PUBLIC_STEPS {
            self.truncated = true;
            return None;
        }
        if self.steps.iter().any(|step| step.index == index) {
            return None;
        }
        let step = public_step(index, tool, arguments, home);
        self.steps.push(step.clone());
        Some(step)
    }

    fn finish_step(&mut self, index: u64, status: StepStatus) -> Option<PublicStep> {
        let step = self.steps.iter_mut().find(|step| step.index == index)?;
        if step.status != StepStatus::Running {
            return None;
        }
        step.status = status;
        Some(step.clone())
    }

    fn finalize(&mut self, status: ReceiptStatus) -> Vec<PublicStep> {
        let mut updates = Vec::new();
        for step in &mut self.steps {
            if step.status != StepStatus::Running {
                continue;
            }
            step.status = if step.mutation {
                StepStatus::Uncertain
            } else if status == ReceiptStatus::Cancelled {
                StepStatus::Cancelled
            } else {
                StepStatus::Failed
            };
            updates.push(step.clone());
        }
        updates
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn emit_if_enabled(value: Value) {
    if enabled() {
        emit(value);
    }
}

pub fn emit(mut value: Value) {
    if OUTPUT_FAILED.load(Ordering::Relaxed) {
        return;
    }
    if let Some(id) = TASK_ID.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        value["task_id"] = json!(id);
    }
    let frame = encode_frame(&value).unwrap_or_else(|| {
        OUTPUT_FAILED.store(true, Ordering::Relaxed);
        // This fixed event is deliberately tiny and is interpreted as a fatal
        // protocol/transport fault by both desktop clients.
        encode_frame(&json!({"event":"fatal","message":OUTBOUND_LIMIT_MESSAGE}))
            .expect("fixed fatal desktop event must fit the frame limit")
    });
    let mut out = io::stdout().lock();
    let _ = out.write_all(&frame);
    let _ = out.flush();
}

fn encode_frame(value: &Value) -> Option<Vec<u8>> {
    let body = serde_json::to_vec(value).ok()?;
    let frame_len = FRAME_PREFIX.len().checked_add(body.len())?.checked_add(1)?;
    if frame_len > MAX_OUTBOUND_FRAME_BYTES {
        return None;
    }
    let mut frame = Vec::with_capacity(frame_len);
    frame.extend_from_slice(FRAME_PREFIX.as_bytes());
    frame.extend_from_slice(&body);
    frame.push(b'\n');
    Some(frame)
}

fn tool_presentation(tool: &str) -> (StepKind, &'static str, bool) {
    match tool {
        "path_status" => (StepKind::Read, "Check a file or folder", false),
        "list_directory" => (StepKind::Read, "List a folder", false),
        "find_files" => (StepKind::Read, "Find files or folders", false),
        "find_large_files" => (StepKind::Read, "Find large files", false),
        "read_file" => (StepKind::Read, "Read a text file", false),
        "file_analyze" => (StepKind::Read, "Analyze isolated file copies", false),
        "file_generate" => (StepKind::Write, "Generate a new file", true),
        "artifact_read" => (StepKind::Read, "Inspect a document", false),
        "spreadsheet_preview_updates" => (StepKind::Read, "Preview spreadsheet changes", false),
        "document_preview_replace_text" => (StepKind::Read, "Preview document changes", false),
        "document_create" => (StepKind::Write, "Create a document", true),
        "document_replace_text" => (StepKind::Write, "Update a document", true),
        "spreadsheet_update" => (StepKind::Write, "Update a spreadsheet", true),
        "pdf_replace_text" => (StepKind::Write, "Update a PDF", true),
        "pdf_transform_pages" => (StepKind::Write, "Transform PDF pages", true),
        "image_transform" => (StepKind::Write, "Transform an image", true),
        "write_file" => (StepKind::Write, "Write a text file", true),
        "create_directory" => (StepKind::Write, "Create a folder", true),
        "move_to_trash" => (StepKind::Write, "Move an item to Trash", true),
        "download_url" => (StepKind::Web, "Download a file", true),
        "mail_search" | "mail_recent_attachments" | "mail_read" | "mail_list_attachments" => {
            (StepKind::Mail, "Read Apple Mail", false)
        }
        "mail_save_attachment" => (StepKind::Mail, "Save a mail attachment", true),
        "mail_send" => (StepKind::Mail, "Send an email", true),
        "codex_start" | "codex_resume" => (StepKind::Delegate, "Run a delegated coding task", true),
        "system_info" => (StepKind::System, "Inspect system information", false),
        // New tools must default to the conservative mutation classification:
        // cancellation then reports an uncertain outcome until the tool is
        // deliberately added to the read-only map above.
        _ => (StepKind::Other, "Run a local action", true),
    }
}

fn public_step(index: u64, tool: &str, arguments: &str, home: &Path) -> PublicStep {
    let (kind, title, mutation) = tool_presentation(tool);
    debug_assert!(title.len() <= MAX_STEP_TITLE_BYTES);
    PublicStep {
        index,
        kind,
        title,
        status: StepStatus::Running,
        artifact: public_artifact(tool, arguments, home),
        mutation,
    }
}

/// Creates an artifact only from a small, explicit mutation-tool map. Content,
/// URLs, email fields, delegated prompts, and tool results are never inspected
/// or copied into the public desktop protocol.
fn public_artifact(tool: &str, arguments: &str, home: &Path) -> Option<PublicArtifact> {
    let args: Value = serde_json::from_str(arguments).ok()?;
    let (path_key, effect) = match tool {
        "file_generate" => ("path", ArtifactEffect::Created),
        "write_file" | "document_create" => (
            "path",
            if args.get("overwrite").and_then(Value::as_bool) == Some(true) {
                ArtifactEffect::CreatedOrChanged
            } else {
                ArtifactEffect::Created
            },
        ),
        "document_replace_text"
        | "pdf_replace_text"
        | "pdf_transform_pages"
        | "image_transform" => (
            "output_path",
            if args.get("overwrite").and_then(Value::as_bool) == Some(true) {
                ArtifactEffect::CreatedOrChanged
            } else {
                ArtifactEffect::Created
            },
        ),
        "spreadsheet_update" => (
            "path",
            if args.get("create_if_missing").and_then(Value::as_bool) == Some(false) {
                ArtifactEffect::Changed
            } else {
                ArtifactEffect::CreatedOrChanged
            },
        ),
        "create_directory" => ("path", ArtifactEffect::CreatedOrChanged),
        "move_to_trash" => ("path", ArtifactEffect::Trashed),
        "download_url" => (
            "path",
            if args.get("overwrite").and_then(Value::as_bool) == Some(true) {
                ArtifactEffect::CreatedOrChanged
            } else {
                ArtifactEffect::Created
            },
        ),
        // With overwrite=false Apple Mail may choose a numbered destination,
        // so the requested path is not necessarily the artifact actually saved.
        "mail_save_attachment" if args.get("overwrite").and_then(Value::as_bool) == Some(true) => {
            ("path", ArtifactEffect::Saved)
        }
        _ => return None,
    };
    let raw_path = args.get(path_key)?.as_str()?;
    if raw_path.is_empty() || raw_path.chars().any(char::is_control) {
        return None;
    }
    let resolved = crate::tools::resolve_path(raw_path, home);
    let path = resolved.to_str()?;
    if path.len() > MAX_ARTIFACT_PATH_BYTES || path.chars().any(char::is_control) {
        return None;
    }
    let name = path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty() && !matches!(*name, "." | ".."))
        .filter(|name| name.len() <= MAX_ARTIFACT_NAME_BYTES && !name.chars().any(char::is_control))
        .map(str::to_owned);
    Some(PublicArtifact {
        effect,
        path: path.to_owned(),
        name,
    })
}

fn begin_receipt() {
    *RECEIPT_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(ReceiptState::default());
}

pub fn emit_step_started(index: u64, tool: &str, arguments: &str, home: &Path) {
    let step = RECEIPT_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|state| state.start_step(index, tool, arguments, home));
    if let Some(step) = step {
        emit_public_step(step);
    }
}

pub fn emit_step_finished(index: u64, status: &str) {
    let status = match status {
        "complete" => StepStatus::Completed,
        "denied" => StepStatus::Denied,
        _ => StepStatus::Failed,
    };
    let step = RECEIPT_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|state| state.finish_step(index, status));
    if let Some(step) = step {
        emit_public_step(step);
    }
}

fn emit_public_step(step: PublicStep) {
    let mut value = serde_json::to_value(step).expect("public step must serialize");
    value["event"] = json!("step");
    emit(value);
}

fn emit_receipt(status: ReceiptStatus) {
    let Some(mut state) = RECEIPT_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    else {
        return;
    };
    for step in state.finalize(status) {
        emit_public_step(step);
    }
    emit(json!({
        "event":"receipt",
        "status":status,
        "steps":state.steps,
        "truncated":state.truncated,
    }));
}

fn assistant_model_ids() -> Vec<String> {
    fallback_model_options()
        .into_iter()
        .filter(|model| model.kind == ModelKind::Assistant)
        .map(|model| model.id)
        .collect()
}

type PendingConfirmation = Option<(u64, oneshot::Sender<Confirmation>)>;

#[derive(Default)]
pub struct ConfirmationBridge {
    next_id: AtomicU64,
    pending: Mutex<PendingConfirmation>,
}

impl ConfirmationBridge {
    pub async fn ask(&self, question: &str) -> Confirmation {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, receiver) = oneshot::channel();
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, sender));
        emit(json!({"event":"confirmation", "id":id, "question":question}));
        receiver.await.unwrap_or(Confirmation::Unavailable)
    }

    fn resolve(&self, id: u64, answer: Option<bool>) -> bool {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending
            .as_ref()
            .is_some_and(|(expected, _)| *expected == id)
            && let Some((_, sender)) = pending.take()
        {
            let _ = sender.send(Confirmation::from_answer(answer));
            return true;
        }
        false
    }

    fn clear(&self) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}

fn parse_command(line: &str) -> Result<Value> {
    if line.len() > MAX_COMMAND_BYTES {
        bail!("Request is too large. Shorten it and try again.");
    }
    let command: Value = serde_json::from_str(line).context("Invalid app request")?;
    if !command.is_object() || command["command"].as_str().is_none() {
        bail!("Missing app command");
    }
    Ok(command)
}

fn desktop_config(command: &Value) -> Result<Config> {
    match command["provider"].as_str() {
        Some("openrouter") => {
            ensure_command_keys(
                command,
                &["command", "provider", "api_key", "model", "reasoning"],
            )?;
            let key = command["api_key"].as_str().unwrap_or("").trim();
            if key.is_empty() || key.len() > 4096 || key.chars().any(char::is_control) {
                bail!("Enter a valid OpenRouter API key in Settings.");
            }
            let model = command["model"].as_str().unwrap_or(DEFAULT_MODEL);
            if model.len() > 200
                || !model.contains('/')
                || model.chars().any(|c| c.is_whitespace() || c.is_control())
                || model_kind_for_id(model) != ModelKind::Assistant
            {
                bail!("Choose an assistant model.");
            }
            let reasoning = command["reasoning"].as_str().unwrap_or("medium");
            Config::desktop_openrouter(key, model, reasoning)
        }
        Some("local") => {
            ensure_command_keys(
                command,
                &["command", "provider", "base_url", "model", "vision"],
            )?;
            let base_url = command["base_url"]
                .as_str()
                .context("Enter the local model server URL.")?;
            let model = command["model"]
                .as_str()
                .context("Enter the local model ID.")?;
            let vision = command["vision"]
                .as_bool()
                .context("Choose whether the local model supports vision.")?;
            Config::desktop_local(base_url, model, vision)
        }
        _ => bail!("Choose OpenRouter or a local model provider."),
    }
}

fn ensure_command_keys(command: &Value, allowed: &[&str]) -> Result<()> {
    let object = command.as_object().context("Invalid app request")?;
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        bail!("The app sent unsupported provider settings.");
    }
    Ok(())
}

pub(crate) fn valid_chat_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn task_request(command: &Value) -> Result<(&str, &str, Option<&str>)> {
    let task = command["text"].as_str().unwrap_or("").trim();
    let id = command["id"].as_str().unwrap_or("");
    if task.is_empty() || task.len() > 64 * 1024 {
        bail!("Enter a task of at most 64 KB.");
    }
    if id.is_empty() || id.len() > 64 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        bail!("Invalid task identifier");
    }
    let chat = match command.get("chat") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|id| valid_chat_id(id))
                .context("Invalid chat identifier")?,
        ),
    };
    Ok((id, task, chat))
}

/// Bounded reads keep malformed local clients from allocating unlimited lines.
fn read_commands(sender: mpsc::Sender<Value>) {
    // Tokio stdin owns a blocking read that cannot be cancelled and can keep
    // runtime shutdown alive forever. A detached OS reader exits with the
    // process and never blocks the async runtime's shutdown.
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut line = Vec::new();
    loop {
        let available = match input.fill_buf() {
            Ok(bytes) if !bytes.is_empty() => bytes,
            _ => break,
        };
        let count = available
            .iter()
            .position(|b| *b == b'\n')
            .map_or(available.len(), |i| i + 1);
        if line.len() + count > MAX_COMMAND_BYTES {
            emit(
                json!({"event":"error","message":"App request exceeded the size limit. Restart Finn."}),
            );
            break;
        }
        line.extend_from_slice(&available[..count]);
        let complete = line.last() == Some(&b'\n');
        input.consume(count);
        if complete {
            let parsed = std::str::from_utf8(&line)
                .ok()
                .and_then(|text| parse_command(text).ok());
            line.clear();
            if let Some(command) = parsed {
                if sender.blocking_send(command).is_err() {
                    break;
                }
            } else {
                emit(json!({"event":"error","message":"Invalid app request. Restart Finn."}));
            }
        }
    }
}

pub async fn run() -> Result<()> {
    ENABLED.store(true, Ordering::Relaxed);
    OUTPUT_FAILED.store(false, Ordering::Relaxed);
    let (sender, mut commands) = mpsc::channel(32);
    std::thread::spawn(move || read_commands(sender));
    let bridge = Arc::new(ConfirmationBridge::default());
    let mut agent: Option<Agent> = None;
    let mut api_key = String::new();
    emit(json!({
        "event":"ready",
        "protocol":6,
        "version":env!("CARGO_PKG_VERSION"),
        "assistant_models":assistant_model_ids(),
        "providers":["openrouter", "local"],
    }));
    while let Some(command) = commands.recv().await {
        match command["command"].as_str().unwrap_or("") {
            "configure" => {
                let provider = command["provider"].as_str().unwrap_or("unknown");
                if matches!(provider, "openrouter" | "local") {
                    emit(json!({"event":"configuration_checking","provider":provider}));
                }
                match desktop_config(&command) {
                    Ok(config) => {
                        tokio::fs::create_dir_all(&config.data_dir).await?;
                        let tools = ToolContext::new(
                            config.home.clone(),
                            config.data_dir.clone(),
                            Confirmer::Desktop(bridge.clone()),
                        );
                        match Agent::new(config.clone(), tools) {
                            Ok(next) => match next.preflight().await {
                                Ok(()) => {
                                    api_key = config.api_key.clone();
                                    agent = Some(next);
                                    let local = config.provider_kind() == ProviderKind::Local;
                                    emit(json!({
                                        "event":"configured",
                                        "provider":if local { "local" } else { "openrouter" },
                                        "model":config.model,
                                        "reasoning":if local { "not_requested" } else { config.reasoning_effort.as_str() },
                                        "privacy":if local { "local_loopback" } else { "strict" },
                                        "tools":true,
                                        "vision":if config.vision_model.is_some() { "declared" } else { "not_declared" },
                                    }));
                                }
                                Err(_) => emit(json!({
                                    "event":"error",
                                    "message":if config.provider_kind() == ProviderKind::Local {
                                        "Finn could not verify this local model. Check that the loopback server is running and supports streamed function tools."
                                    } else {
                                        "Finn could not verify this OpenRouter configuration. Check the key, model access, and connection."
                                    }
                                })),
                            },
                            Err(_) => emit(
                                json!({"event":"error","message":"Cannot initialize the Finn engine. Restart the app."}),
                            ),
                        }
                    }
                    Err(error) => emit(json!({"event":"error","message":error.to_string()})),
                }
            }
            kind @ ("task" | "resume_task") => {
                let (id, text, chat) = match task_request(&command) {
                    Ok(request) => request,
                    Err(error) => {
                        emit(json!({"event":"error","message":error.to_string()}));
                        continue;
                    }
                };
                let Some(engine) = agent.as_mut() else {
                    emit(
                        json!({"event":"error","message":"Connect and verify a model provider in Settings first."}),
                    );
                    continue;
                };
                if kind == "resume_task" {
                    let boundary = command["boundary"].as_str().unwrap_or_default();
                    if let Err(error) = engine
                        .restore_desktop_chat(chat.unwrap_or_default(), boundary, text)
                        .await
                    {
                        emit(
                            json!({"event":"error","message":format!("Could not restore chat: {error}")}),
                        );
                        continue;
                    }
                }
                engine.set_desktop_chat(chat);
                *TASK_ID.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.to_owned());
                begin_receipt();
                emit(json!({"event":"started"}));
                let checkpoint = engine.checkpoint();
                let mut cancelled = false;
                let mut disconnected = false;
                {
                    let future = engine.run_task(text);
                    tokio::pin!(future);
                    loop {
                        tokio::select! {
                            result = &mut future => {
                                match result {
                                    Ok(result) => {
                                        emit_receipt(ReceiptStatus::Completed);
                                        emit(json!({"event":"result", "answer":result.answer, "model":result.model,
                                            "tokens":result.task_usage.total_tokens, "elapsed_ms":result.elapsed_ms,
                                            "tool_calls":result.tool_calls,"tool_errors":result.tool_errors}));
                                    }
                                    // Provider errors can include sensitive request fragments.
                                    // Send a useful, credential-redacted explanation to the app.
                                    Err(error) => {
                                        emit_receipt(ReceiptStatus::Failed);
                                        emit(json!({"event":"failed", "message":redact(&format!("{error:#}"), &api_key)}));
                                    }
                                }
                                break;
                            }
                            incoming = commands.recv() => {
                                let Some(incoming) = incoming else {
                                    cancelled = true;
                                    disconnected = true;
                                    break;
                                };
                                match incoming["command"].as_str().unwrap_or("") {
                                    "cancel" if incoming["id"].as_str() == Some(id) => { cancelled = true; break; }
                                    "confirm" if incoming["task_id"].as_str() == Some(id) => {
                                        let approved = incoming["approved"].as_bool();
                                        if !bridge.resolve(incoming["id"].as_u64().unwrap_or(0), approved) {
                                            emit(json!({"event":"notice","message":"That confirmation is no longer pending."}));
                                        }
                                    }
                                    _ => emit(json!({"event":"notice","message":"Finish or cancel the current task before starting another."})),
                                }
                            }
                        }
                    }
                }
                bridge.clear();
                if cancelled {
                    engine.restore(checkpoint);
                    engine.record_cancellation(text).await;
                    emit_receipt(ReceiptStatus::Cancelled);
                    emit(
                        json!({"event":"cancelled","message":"Task stopped. Completed actions remain in place. Inspect uncertain results before retrying."}),
                    );
                }
                *TASK_ID.lock().unwrap_or_else(|e| e.into_inner()) = None;
                if disconnected {
                    break;
                }
            }
            "reset" => {
                if let Some(engine) = agent.as_mut() {
                    engine.reset();
                }
                *RECEIPT_STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
                emit(json!({"event":"reset"}));
            }
            "shutdown" => break,
            // A click can race the completed task's final event. Old cancellation
            // and confirmation replies must never affect a later conversation.
            "cancel" | "confirm" => {}
            _ => emit(json!({"event":"error","message":"Unknown app command"})),
        }
    }
    bridge.clear();
    Ok(())
}

fn redact(message: &str, key: &str) -> String {
    let mut message = if key.is_empty() {
        message.to_owned()
    } else {
        message.replace(key, "[redacted]")
    };
    // Provider transport never emits Authorization headers, but protect any
    // token-shaped string returned by an upstream error as well.
    while let Some(start) = message.find("sk-or-") {
        let end = message[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '\"' | '\'' | '<' | '>'))
            .map_or(message.len(), |n| start + n);
        message.replace_range(start..end, "[redacted]");
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_model_menu_uses_the_shared_assistant_catalog() {
        let models = assistant_model_ids();
        assert_eq!(models.first().map(String::as_str), Some(DEFAULT_MODEL));
        assert!(models.contains(&"openai/gpt-5.5".to_owned()));
        assert!(!models.iter().any(|model| model.contains("image")));
    }

    #[test]
    fn desktop_requests_enforce_limits_and_model_kind() {
        let chat = "FDA5418C-A94A-4AF0-9937-6295E655D7AE";
        let bound = json!({"command":"task","id":"x","text":"hello","chat":chat});
        assert_eq!(task_request(&bound).unwrap().2, Some(chat));
        assert_eq!(
            task_request(&json!({"id":"x","text":"hello"})).unwrap().2,
            None
        );
        for bad in [json!("../another-chat"), json!(null), json!(42)] {
            assert!(task_request(&json!({"id":"x","text":"hello","chat":bad})).is_err());
        }
        assert!(parse_command("[]").is_err());
        assert!(parse_command(&"x".repeat(MAX_COMMAND_BYTES + 1)).is_err());
        assert!(task_request(&json!({"id":"x","text":""})).is_err());
        assert!(task_request(&json!({"id":"bad/id","text":"hello"})).is_err());
        assert!(
            desktop_config(&json!({"command":"configure","provider":"openrouter","api_key":"test-key","model":"openai/gpt-image-2.5-sunburst","reasoning":"medium"}))
                .is_err()
        );
        assert!(desktop_config(&json!({"command":"configure","provider":"openrouter","api_key":"test-key","model":DEFAULT_MODEL,"reasoning":"unlimited"})).is_err());
        assert!(desktop_config(&json!({"command":"configure","provider":"openrouter","api_key":"","model":DEFAULT_MODEL,"reasoning":"medium"})).is_err());
        assert_eq!(
            desktop_config(&json!({"command":"configure","provider":"openrouter","api_key":"test-key","model":DEFAULT_MODEL,"reasoning":"medium"}))
                .unwrap()
                .privacy_mode,
            crate::config::PrivacyMode::Strict
        );
        let local = desktop_config(&json!({
            "command":"configure",
            "provider":"local",
            "base_url":"http://localhost:11434/v1",
            "model":"qwen3:8b",
            "vision":false
        }))
        .unwrap();
        assert_eq!(local.provider_kind(), ProviderKind::Local);
        assert_eq!(local.base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(local.model, "qwen3:8b");
        assert!(local.api_key.is_empty());
        assert!(local.vision_model.is_none());
        assert!(
            desktop_config(&json!({
                "command":"configure",
                "provider":"local",
                "base_url":"http://192.168.1.8:11434/v1",
                "model":"qwen3:8b",
                "vision":false
            }))
            .is_err()
        );
        assert!(
            desktop_config(&json!({
                "command":"configure",
                "provider":"local",
                "base_url":"http://127.0.0.1:11434/v1",
                "model":"qwen3:8b",
                "vision":false,
                "api_key":"must-not-be-accepted"
            }))
            .is_err()
        );
    }

    #[tokio::test]
    async fn desktop_confirmation_rejects_stale_ids_and_defaults_to_denial() {
        let bridge = Arc::new(ConfirmationBridge::default());
        let (sender, receiver) = oneshot::channel();
        *bridge.pending.lock().unwrap() = Some((4, sender));
        assert!(!bridge.resolve(3, Some(true)));
        assert!(bridge.resolve(4, Some(false)));
        assert_eq!(receiver.await.unwrap(), Confirmation::Declined);
        assert!(!bridge.resolve(4, Some(true)));
        let (sender, receiver) = oneshot::channel();
        *bridge.pending.lock().unwrap() = Some((5, sender));
        bridge.clear();
        assert!(receiver.await.is_err());
    }

    #[test]
    fn desktop_errors_redact_credentials() {
        assert_eq!(
            redact("failed sk-or-secret-value\" details", ""),
            "failed [redacted]\" details"
        );
        assert_eq!(
            redact("error fake-key error", "fake-key"),
            "error [redacted] error"
        );
    }

    #[test]
    fn desktop_outbound_frames_stay_below_the_shared_decoder_limit_after_json_escaping() {
        let ordinary = encode_frame(&json!({"event":"delta","text":"hello"})).unwrap();
        assert!(ordinary.len() <= MAX_OUTBOUND_FRAME_BYTES);

        // NUL uses the worst common serde_json string expansion: `\u0000`.
        // Checking the serialized frame, rather than raw text, prevents an
        // apparently small answer from crossing either client's 4 MiB cap.
        let escaped = "\0".repeat(MAX_OUTBOUND_FRAME_BYTES / 2);
        assert!(encode_frame(&json!({"event":"delta","text":escaped})).is_none());

        let fatal =
            encode_frame(&json!({"event":"fatal","message":OUTBOUND_LIMIT_MESSAGE})).unwrap();
        assert!(fatal.len() < 1024);
        assert!(fatal.len() <= MAX_OUTBOUND_FRAME_BYTES);
    }

    #[test]
    fn public_steps_expose_only_static_labels_and_allowlisted_artifact_paths() {
        let home = Path::new("/Users/finn");
        let arguments = json!({
            "path":"~/Desktop/report.txt",
            "content":"PRIVATE DOCUMENT BODY",
            "url":"https://example.invalid/private-token",
            "overwrite":false,
        })
        .to_string();
        let step = public_step(1, "write_file", &arguments, home);
        let encoded = serde_json::to_string(&step).unwrap();

        assert_eq!(step.kind, StepKind::Write);
        assert_eq!(step.title, "Write a text file");
        assert_eq!(step.status, StepStatus::Running);
        assert_eq!(
            step.artifact.as_ref().unwrap().path,
            "/Users/finn/Desktop/report.txt"
        );
        assert_eq!(
            step.artifact.as_ref().unwrap().name.as_deref(),
            Some("report.txt")
        );
        assert!(!encoded.contains("PRIVATE DOCUMENT BODY"));
        assert!(!encoded.contains("private-token"));
        assert!(!encoded.contains("write_file"));

        let unknown_step = public_step(
            2,
            "attacker_chosen_tool_name",
            r#"{"prompt":"DO NOT EXPOSE"}"#,
            home,
        );
        assert!(unknown_step.mutation);
        let unknown = serde_json::to_string(&unknown_step).unwrap();
        assert!(!unknown.contains("attacker_chosen_tool_name"));
        assert!(!unknown.contains("DO NOT EXPOSE"));
        let mut receipt = ReceiptState {
            steps: vec![unknown_step],
            truncated: false,
        };
        receipt.finalize(ReceiptStatus::Cancelled);
        assert_eq!(receipt.steps[0].status, StepStatus::Uncertain);
    }

    #[test]
    fn public_artifacts_reject_unsafe_paths_and_ambiguous_mail_destinations() {
        let home = Path::new("/Users/finn");
        let too_long = "x".repeat(MAX_ARTIFACT_PATH_BYTES + 1);
        assert!(
            public_artifact(
                "write_file",
                &json!({"path":too_long,"content":"secret","overwrite":false}).to_string(),
                home,
            )
            .is_none()
        );
        assert!(
            public_artifact(
                "write_file",
                &json!({"path":"~/Desktop/bad\nname.txt","content":"secret","overwrite":false})
                    .to_string(),
                home,
            )
            .is_none()
        );
        assert!(
            public_artifact(
                "mail_save_attachment",
                r#"{"path":"~/Downloads/invoice.pdf","overwrite":false}"#,
                home,
            )
            .is_none()
        );
        assert_eq!(
            public_artifact(
                "mail_save_attachment",
                r#"{"path":"~/Downloads/invoice.pdf","overwrite":true}"#,
                home,
            )
            .unwrap()
            .effect,
            ArtifactEffect::Saved
        );
    }

    #[test]
    fn receipts_are_bounded_and_finalize_interrupted_steps_safely() {
        let home = Path::new("/Users/finn");
        let mut receipt = ReceiptState::default();
        let read = receipt
            .start_step(1, "read_file", r#"{"path":"~/Desktop/source.txt"}"#, home)
            .unwrap();
        let write = receipt
            .start_step(
                2,
                "write_file",
                r#"{"path":"~/Desktop/output.txt","content":"private","overwrite":false}"#,
                home,
            )
            .unwrap();
        assert!(!read.mutation);
        assert!(write.mutation);
        for index in 3..=MAX_PUBLIC_STEPS {
            assert!(
                receipt
                    .start_step(index, "system_info", "{}", home)
                    .is_some()
            );
        }
        assert!(
            receipt
                .start_step(MAX_PUBLIC_STEPS + 1, "system_info", "{}", home)
                .is_none()
        );
        assert_eq!(receipt.steps.len(), MAX_PUBLIC_STEPS as usize);
        assert!(receipt.truncated);

        let updates = receipt.finalize(ReceiptStatus::Cancelled);
        assert_eq!(updates.len(), MAX_PUBLIC_STEPS as usize);
        assert_eq!(receipt.steps[0].status, StepStatus::Cancelled);
        assert_eq!(receipt.steps[1].status, StepStatus::Uncertain);
        assert!(
            receipt
                .steps
                .iter()
                .all(|step| step.title.len() <= MAX_STEP_TITLE_BYTES)
        );

        let receipt_frame = encode_frame(&json!({
            "event":"receipt",
            "status":ReceiptStatus::Cancelled,
            "steps":receipt.steps,
            "truncated":receipt.truncated,
        }))
        .unwrap();
        assert!(receipt_frame.len() <= MAX_OUTBOUND_FRAME_BYTES);
    }

    #[test]
    fn receipt_finalization_preserves_terminal_step_results() {
        let mut receipt = ReceiptState::default();
        receipt
            .start_step(1, "read_file", "{}", Path::new("/Users/finn"))
            .unwrap();
        receipt
            .finish_step(1, StepStatus::Denied)
            .expect("running step should become terminal");
        assert!(receipt.finalize(ReceiptStatus::Failed).is_empty());
        assert_eq!(receipt.steps[0].status, StepStatus::Denied);
    }

    #[tokio::test]
    async fn desktop_confirmation_cannot_bypass_authorization_and_preserves_declined_file() {
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().to_owned();
        tokio::fs::create_dir_all(home.join("Desktop"))
            .await
            .unwrap();
        let path = home.join("Desktop/existing.txt");
        tokio::fs::write(&path, "ORIGINAL").await.unwrap();
        let bridge = Arc::new(ConfirmationBridge::default());
        let context = ToolContext::new(
            home.clone(),
            home.join("app-data"),
            Confirmer::Desktop(bridge.clone()),
        );
        let arguments =
            json!({"path":"~/Desktop/existing.txt","content":"CHANGED","overwrite":true})
                .to_string();
        let read_only =
            crate::tools::TaskAuthorization::from_task("Does Desktop/existing.txt exist?");
        let denied = context.execute("write_file", &arguments, read_only).await;
        assert!(denied.starts_with("ERROR:"));
        assert!(bridge.pending.lock().unwrap().is_none());
        let authorized = crate::tools::TaskAuthorization::from_task(
            "Overwrite Desktop/existing.txt with CHANGED.",
        );
        for (answer, expected_message, expected_contents) in [
            (Some(false), "not confirmed: the user declined", "ORIGINAL"),
            (
                None,
                "not confirmed: confirmation was unavailable",
                "ORIGINAL",
            ),
            (Some(true), "existing.txt", "CHANGED"),
        ] {
            let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                let (result, ()) = tokio::join!(
                    context.execute("write_file", &arguments, authorized),
                    async {
                        loop {
                            let id = bridge.pending.lock().unwrap().as_ref().map(|(id, _)| *id);
                            if let Some(id) = id {
                                assert!(bridge.resolve(id, answer));
                                break;
                            }
                            tokio::task::yield_now().await;
                        }
                    }
                );
                result
            })
            .await
            .unwrap();
            assert!(result.contains(expected_message), "{result}");
            assert_eq!(
                tokio::fs::read_to_string(&path).await.unwrap(),
                expected_contents
            );
        }
    }
}

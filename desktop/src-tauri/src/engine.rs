use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io::{Read, Write},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use zeroize::Zeroize;

use crate::credentials;

const OUTPUT_EVENT: &str = "finn://engine-output";
const CLOSED_EVENT: &str = "finn://engine-closed";
const MAX_COMMAND_BYTES: usize = 128 * 1024;
const MAX_TASK_BYTES: usize = 64 * 1024;
const MAX_IDENTIFIER_BYTES: usize = 64;
const OUTPUT_CHUNK_BYTES: usize = 16 * 1024;
const STOP_GRACE: Duration = Duration::from_millis(750);
const ENVIRONMENT_ALLOWLIST: &[&str] = &[
    // Finn's platform adapter resolves user and application-data paths from these values.
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "APPDATA",
    "HOME",
    "XDG_DATA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    // Child tools and the standard library need system, executable, and temporary paths.
    "SYSTEMROOT",
    "WINDIR",
    "PATH",
    "PATHEXT",
    "TEMP",
    "TMP",
    "TMPDIR",
    // Locale and explicit certificate/proxy configuration used by HTTP clients.
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
];

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum FrontendCommand {
    Task {
        id: String,
        text: String,
    },
    Cancel {
        id: String,
    },
    Confirm {
        task_id: String,
        id: u64,
        approved: bool,
    },
    Reset {},
}

impl FrontendCommand {
    fn validate(&self) -> Result<(), String> {
        match self {
            Self::Task { id, text } => {
                validate_identifier(id)?;
                if text.trim().is_empty() || text.len() > MAX_TASK_BYTES {
                    return Err("Enter a task of at most 64 KB.".to_owned());
                }
            }
            Self::Cancel { id } => validate_identifier(id)?,
            Self::Confirm { task_id, id, .. } => {
                validate_identifier(task_id)?;
                if *id == 0 {
                    return Err("Invalid confirmation identifier.".to_owned());
                }
            }
            Self::Reset {} => {}
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct ConfigureOpenRouterCommand<'a> {
    command: &'static str,
    provider: &'static str,
    api_key: &'a str,
    model: &'a str,
    reasoning: &'a str,
}

#[derive(Serialize)]
struct ConfigureLocalCommand<'a> {
    command: &'static str,
    provider: &'static str,
    base_url: &'a str,
    model: &'a str,
    vision: bool,
}

enum ProviderConfiguration {
    OpenRouter {
        model: String,
        reasoning: String,
    },
    Local {
        base_url: String,
        model: String,
        vision: bool,
    },
}

#[derive(Serialize)]
struct ShutdownCommand {
    command: &'static str,
}

#[derive(Clone)]
struct ActiveEngine {
    generation: u64,
    child: Arc<Mutex<Child>>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    stopping: Arc<AtomicBool>,
}

#[derive(Default)]
struct GenerationGate {
    current: Mutex<Option<u64>>,
}

impl GenerationGate {
    fn activate(&self, generation: u64) {
        *lock(&self.current) = Some(generation);
    }

    fn clear_if_current(&self, generation: u64) -> bool {
        let mut current = lock(&self.current);
        if *current != Some(generation) {
            return false;
        }
        *current = None;
        true
    }

    fn dispatch_if_current(&self, generation: u64, dispatch: impl FnOnce()) -> bool {
        let current = lock(&self.current);
        if *current != Some(generation) {
            return false;
        }
        dispatch();
        true
    }
}

struct EngineState {
    lifecycle: Mutex<()>,
    active: Mutex<Option<ActiveEngine>>,
    events: GenerationGate,
    next_generation: AtomicU64,
    pending_openrouter_key: Mutex<Option<String>>,
}

#[derive(Clone)]
pub struct EngineManager {
    inner: Arc<EngineState>,
}

impl Default for EngineManager {
    fn default() -> Self {
        Self {
            inner: Arc::new(EngineState {
                lifecycle: Mutex::new(()),
                active: Mutex::new(None),
                events: GenerationGate::default(),
                next_generation: AtomicU64::new(1),
                pending_openrouter_key: Mutex::new(None),
            }),
        }
    }
}

impl EngineManager {
    pub fn start(&self, app: &AppHandle) -> Result<(), String> {
        let _lifecycle = lock(&self.inner.lifecycle);
        let mut active = lock(&self.inner.active);
        if active.is_some() {
            return Ok(());
        }

        let executable = bundled_engine_path(app)?;
        let mut command = Command::new(executable);
        command
            .arg("--desktop")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env_clear()
            .envs(filtered_environment(std::env::vars_os()))
            .env("NO_COLOR", "1");

        #[cfg(windows)]
        configure_windows_process(&mut command);

        let mut child = command
            .spawn()
            .map_err(|_| "Cannot start the bundled Finn engine.".to_owned())?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Cannot open the Finn engine pipes.".to_owned());
        };

        let generation = self.inner.next_generation.fetch_add(1, Ordering::Relaxed);
        let engine = ActiveEngine {
            generation,
            child: Arc::new(Mutex::new(child)),
            stdin: Arc::new(Mutex::new(Some(stdin))),
            stopping: Arc::new(AtomicBool::new(false)),
        };
        *active = Some(engine.clone());
        self.inner.events.activate(generation);
        drop(active);

        spawn_stdout_reader(app.clone(), self.clone(), generation, stdout);
        spawn_stderr_drain(stderr);
        spawn_monitor(app.clone(), self.clone(), engine);
        Ok(())
    }

    pub fn send(&self, command: &FrontendCommand) -> Result<(), String> {
        command.validate()?;
        let bytes = serde_json::to_vec(command)
            .map_err(|_| "Cannot encode the Finn engine request.".to_owned())?;
        self.write(bytes)
    }

    fn configure(&self, configuration: ProviderConfiguration) -> Result<(), String> {
        if matches!(configuration, ProviderConfiguration::Local { .. }) {
            self.discard_openrouter_key_candidate();
        }
        let mut bytes = encode_configuration(&configuration, || {
            lock(&self.inner.pending_openrouter_key)
                .clone()
                .map_or_else(credentials::load, Ok)
        })?;
        let result = self.write_bytes(&mut bytes);
        bytes.zeroize();
        result
    }

    pub fn stage_openrouter_key(&self, mut key: String) -> Result<(), String> {
        let normalized = credentials::normalize(&mut key)?;
        let mut pending = lock(&self.inner.pending_openrouter_key);
        if let Some(mut previous) = pending.replace(normalized) {
            previous.zeroize();
        }
        Ok(())
    }

    pub fn commit_openrouter_key(&self) -> Result<credentials::CredentialStatus, String> {
        let candidate = lock(&self.inner.pending_openrouter_key).take();
        match candidate {
            Some(candidate) => credentials::save(candidate),
            None => credentials::status(),
        }
    }

    pub fn discard_openrouter_key_candidate(&self) {
        if let Some(mut candidate) = lock(&self.inner.pending_openrouter_key).take() {
            candidate.zeroize();
        }
    }

    pub fn stop(&self, app: Option<&AppHandle>) -> Result<(), String> {
        self.discard_openrouter_key_candidate();
        let _lifecycle = lock(&self.inner.lifecycle);
        let engine = lock(&self.inner.active).take();
        let Some(engine) = engine else {
            return Ok(());
        };
        self.inner.events.clear_if_current(engine.generation);
        engine.stopping.store(true, Ordering::Release);

        let mut first_error = None;
        let mut shutdown = serde_json::to_vec(&ShutdownCommand {
            command: "shutdown",
        })
        .map_err(|_| "Cannot encode the Finn engine shutdown request.".to_owned())?;
        let _ = write_to_stdin(&engine.stdin, &mut shutdown);
        shutdown.zeroize();
        lock(&engine.stdin).take();

        let deadline = Instant::now() + STOP_GRACE;
        loop {
            let exited = match lock(&engine.child).try_wait() {
                Ok(status) => status.is_some(),
                Err(_) => {
                    first_error = Some("Cannot inspect the Finn engine process.".to_owned());
                    false
                }
            };
            if exited || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        let mut child = lock(&engine.child);
        match child.try_wait() {
            Ok(Some(_)) => {}
            Ok(None) => {
                if child.kill().is_err() && first_error.is_none() {
                    first_error = Some("Cannot stop the Finn engine process.".to_owned());
                }
            }
            Err(_) if first_error.is_none() => {
                first_error = Some("Cannot inspect the Finn engine process.".to_owned());
            }
            Err(_) => {}
        }
        let _ = child.wait();
        drop(child);

        if let Some(app) = app {
            emit_closed(app, "engine stopped");
        }
        first_error.map_or(Ok(()), Err)
    }

    pub fn shutdown(&self, app: &AppHandle) {
        let _ = self.stop(Some(app));
    }

    fn write(&self, mut bytes: Vec<u8>) -> Result<(), String> {
        let result = self.write_bytes(&mut bytes);
        bytes.zeroize();
        result
    }

    fn write_bytes(&self, bytes: &mut Vec<u8>) -> Result<(), String> {
        if bytes.len() + 1 > MAX_COMMAND_BYTES {
            return Err("The Finn engine request is too large.".to_owned());
        }
        let engine = lock(&self.inner.active)
            .as_ref()
            .cloned()
            .ok_or_else(|| "Start the Finn engine first.".to_owned())?;
        write_to_stdin(&engine.stdin, bytes)
    }

    fn retire_if_current(&self, generation: u64) -> bool {
        let mut active = lock(&self.inner.active);
        let is_current = active
            .as_ref()
            .is_some_and(|engine| engine.generation == generation);
        if !is_current {
            return false;
        }
        active.take();
        self.inner.events.clear_if_current(generation)
    }

    fn emit_output_if_current(&self, app: &AppHandle, generation: u64, chunk: &[u8]) {
        self.inner.events.dispatch_if_current(generation, || {
            let _ = app.emit(OUTPUT_EVENT, chunk.to_vec());
        });
    }
}

impl Drop for EngineState {
    fn drop(&mut self) {
        if let Some(mut candidate) = self
            .pending_openrouter_key
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            candidate.zeroize();
        }
        let engine = self
            .active
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(engine) = engine {
            engine.stopping.store(true, Ordering::Release);
            lock(&engine.stdin).take();
            let mut child = lock(&engine.child);
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tauri::command]
pub fn start_engine(app: AppHandle, state: tauri::State<'_, EngineManager>) -> Result<(), String> {
    state.start(&app)
}

#[tauri::command]
pub fn send_engine_command(
    command: FrontendCommand,
    state: tauri::State<'_, EngineManager>,
) -> Result<(), String> {
    state.send(&command)
}

#[tauri::command]
pub fn configure_engine(
    provider: String,
    model: String,
    reasoning: Option<String>,
    base_url: Option<String>,
    vision: Option<bool>,
    state: tauri::State<'_, EngineManager>,
) -> Result<(), String> {
    let configuration = match provider.as_str() {
        "openrouter" if base_url.is_none() && vision.is_none() => {
            ProviderConfiguration::OpenRouter {
                model,
                reasoning: reasoning
                    .ok_or_else(|| "Choose a supported reasoning effort.".to_owned())?,
            }
        }
        "local" if reasoning.is_none() => ProviderConfiguration::Local {
            base_url: base_url
                .ok_or_else(|| "Enter a local OpenAI-compatible endpoint.".to_owned())?,
            model,
            vision: vision
                .ok_or_else(|| "Choose whether the local model supports vision.".to_owned())?,
        },
        "openrouter" | "local" => {
            return Err("Finn received mixed provider settings.".to_owned());
        }
        _ => return Err("Choose a supported model provider.".to_owned()),
    };
    state.configure(configuration)
}

#[tauri::command]
pub fn stage_openrouter_key(
    key: String,
    state: tauri::State<'_, EngineManager>,
) -> Result<(), String> {
    state.stage_openrouter_key(key)
}

#[tauri::command]
pub fn commit_openrouter_key(
    state: tauri::State<'_, EngineManager>,
) -> Result<credentials::CredentialStatus, String> {
    state.commit_openrouter_key()
}

#[tauri::command]
pub fn discard_openrouter_key_candidate(state: tauri::State<'_, EngineManager>) {
    state.discard_openrouter_key_candidate();
}

#[tauri::command]
pub fn stop_engine(app: AppHandle, state: tauri::State<'_, EngineManager>) -> Result<(), String> {
    state.stop(Some(&app))
}

fn validate_identifier(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_IDENTIFIER_BYTES
        || !value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
    {
        return Err("Invalid task identifier.".to_owned());
    }
    Ok(())
}

fn validate_openrouter_configuration(model: &str, reasoning: &str) -> Result<(), String> {
    if model.is_empty()
        || model.len() > 200
        || !model.contains('/')
        || model
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err("Choose a valid assistant model.".to_owned());
    }
    if !matches!(reasoning, "low" | "medium" | "high" | "xhigh" | "max") {
        return Err("Choose a supported reasoning effort.".to_owned());
    }
    Ok(())
}

fn validate_local_configuration(base_url: &str, model: &str) -> Result<(), String> {
    if base_url.trim() != base_url
        || base_url.is_empty()
        || base_url.len() > 2048
        || base_url.chars().any(char::is_control)
    {
        return Err("Enter a valid local OpenAI-compatible endpoint.".to_owned());
    }
    if model.trim() != model
        || model.is_empty()
        || model.len() > 200
        || model.chars().any(char::is_control)
    {
        return Err("Enter the local model identifier.".to_owned());
    }
    Ok(())
}

fn encode_configuration(
    configuration: &ProviderConfiguration,
    load_openrouter_key: impl FnOnce() -> Result<String, String>,
) -> Result<Vec<u8>, String> {
    match configuration {
        ProviderConfiguration::OpenRouter { model, reasoning } => {
            validate_openrouter_configuration(model, reasoning)?;
            let mut key = load_openrouter_key()?;
            let result = serde_json::to_vec(&ConfigureOpenRouterCommand {
                command: "configure",
                provider: "openrouter",
                api_key: &key,
                model,
                reasoning,
            })
            .map_err(|_| "Cannot encode the Finn engine configuration.".to_owned());
            key.zeroize();
            result
        }
        ProviderConfiguration::Local {
            base_url,
            model,
            vision,
        } => {
            validate_local_configuration(base_url, model)?;
            serde_json::to_vec(&ConfigureLocalCommand {
                command: "configure",
                provider: "local",
                base_url,
                model,
                vision: *vision,
            })
            .map_err(|_| "Cannot encode the Finn engine configuration.".to_owned())
        }
    }
}

fn write_to_stdin(
    stdin: &Arc<Mutex<Option<ChildStdin>>>,
    bytes: &mut Vec<u8>,
) -> Result<(), String> {
    if bytes.len() + 1 > MAX_COMMAND_BYTES {
        return Err("The Finn engine request is too large.".to_owned());
    }
    bytes.push(b'\n');
    let mut guard = lock(stdin);
    let writer = guard
        .as_mut()
        .ok_or_else(|| "The Finn engine is not accepting commands.".to_owned())?;
    writer
        .write_all(bytes)
        .and_then(|()| writer.flush())
        .map_err(|_| "Cannot send a command to the Finn engine.".to_owned())
}

fn spawn_stdout_reader(
    app: AppHandle,
    manager: EngineManager,
    generation: u64,
    mut stdout: impl Read + Send + 'static,
) {
    thread::spawn(move || {
        let _ = read_fixed_chunks(&mut stdout, |chunk| {
            manager.emit_output_if_current(&app, generation, chunk);
        });
    });
}

fn spawn_stderr_drain(mut stderr: impl Read + Send + 'static) {
    thread::spawn(move || {
        let mut buffer = [0_u8; OUTPUT_CHUNK_BYTES];
        loop {
            match stderr.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => buffer[..count].zeroize(),
            }
        }
        buffer.zeroize();
    });
}

fn spawn_monitor(app: AppHandle, manager: EngineManager, engine: ActiveEngine) {
    thread::spawn(move || {
        let reason = loop {
            match lock(&engine.child).try_wait() {
                Ok(Some(_)) => {
                    break if engine.stopping.load(Ordering::Acquire) {
                        "engine stopped"
                    } else {
                        "engine exited"
                    };
                }
                Ok(None) => thread::sleep(Duration::from_millis(50)),
                Err(_) => break "engine monitoring failed",
            }
        };
        lock(&engine.stdin).take();
        let _lifecycle = lock(&manager.inner.lifecycle);
        if manager.retire_if_current(engine.generation) {
            emit_closed(&app, reason);
        }
    });
}

fn emit_closed(app: &AppHandle, reason: &str) {
    let _ = app.emit(CLOSED_EVENT, serde_json::json!({ "reason": reason }));
}

fn read_fixed_chunks(
    reader: &mut impl Read,
    mut receive: impl FnMut(&[u8]),
) -> std::io::Result<()> {
    let mut buffer = [0_u8; OUTPUT_CHUNK_BYTES];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        receive(&buffer[..count]);
    }
}

fn bundled_engine_path(app: &AppHandle) -> Result<PathBuf, String> {
    let root = app
        .path()
        .resource_dir()
        .map_err(|_| "Cannot locate Finn application resources.".to_owned())?
        .canonicalize()
        .map_err(|_| "Cannot locate Finn application resources.".to_owned())?;
    let name = if cfg!(windows) {
        "finn-engine.exe"
    } else {
        "finn-engine"
    };
    let executable = root
        .join(name)
        .canonicalize()
        .map_err(|_| "The bundled Finn engine is missing.".to_owned())?;
    if executable.parent() != Some(root.as_path()) || !executable.is_file() {
        return Err("The bundled Finn engine path is invalid.".to_owned());
    }
    Ok(executable)
}

fn filtered_environment(
    variables: impl IntoIterator<Item = (OsString, OsString)>,
) -> HashMap<OsString, OsString> {
    variables
        .into_iter()
        .filter_map(|(name, value)| {
            allowed_environment_name(&name).map(|canonical| (OsString::from(canonical), value))
        })
        .collect()
}

fn allowed_environment_name(name: &OsStr) -> Option<&'static str> {
    let candidate = name.to_string_lossy();
    ENVIRONMENT_ALLOWLIST
        .iter()
        .copied()
        .find(|allowed| candidate.eq_ignore_ascii_case(allowed))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(windows)]
fn configure_windows_process(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, sync::mpsc};

    #[test]
    fn environment_filter_keeps_only_explicit_runtime_values() {
        let variables = vec![
            (OsString::from("PATH"), OsString::from("safe")),
            (
                OsString::from("userprofile"),
                OsString::from("C:\\Users\\Finn"),
            ),
            (OsString::from("TEMP"), OsString::from("C:\\Temp")),
            (
                OsString::from("https_proxy"),
                OsString::from("http://proxy.invalid"),
            ),
            (OsString::from("Finn_Debug"), OsString::from("secret")),
            (
                OsString::from("openrouter_api_key"),
                OsString::from("secret"),
            ),
            (
                OsString::from("AWS_SECRET_ACCESS_KEY"),
                OsString::from("secret"),
            ),
            (
                OsString::from("AZURE_CLIENT_SECRET"),
                OsString::from("secret"),
            ),
            (
                OsString::from("GOOGLE_APPLICATION_CREDENTIALS"),
                OsString::from("secret-file"),
            ),
            (OsString::from("UNRELATED_VALUE"), OsString::from("data")),
        ];
        let filtered = filtered_environment(variables);
        assert_eq!(
            filtered.get(OsStr::new("PATH")),
            Some(&OsString::from("safe"))
        );
        assert_eq!(
            filtered.get(OsStr::new("USERPROFILE")),
            Some(&OsString::from("C:\\Users\\Finn"))
        );
        assert_eq!(
            filtered.get(OsStr::new("HTTPS_PROXY")),
            Some(&OsString::from("http://proxy.invalid"))
        );
        assert!(!filtered.contains_key(OsStr::new("Finn_Debug")));
        assert!(!filtered.contains_key(OsStr::new("openrouter_api_key")));
        assert!(!filtered.contains_key(OsStr::new("AWS_SECRET_ACCESS_KEY")));
        assert!(!filtered.contains_key(OsStr::new("AZURE_CLIENT_SECRET")));
        assert!(!filtered.contains_key(OsStr::new("GOOGLE_APPLICATION_CREDENTIALS")));
        assert!(!filtered.contains_key(OsStr::new("UNRELATED_VALUE")));
    }

    #[test]
    fn delayed_old_output_is_rejected_after_restart() {
        let gate = Arc::new(GenerationGate::default());
        gate.activate(7);
        let emitted = Arc::new(Mutex::new(Vec::new()));
        let (release, delayed) = mpsc::channel();
        let delayed_gate = gate.clone();
        let delayed_emitted = emitted.clone();
        let old_reader = thread::spawn(move || {
            delayed.recv().unwrap();
            delayed_gate.dispatch_if_current(7, || {
                lock(&delayed_emitted).push("old-output");
            });
        });

        assert!(gate.clear_if_current(7));
        gate.activate(8);
        release.send(()).unwrap();
        old_reader.join().unwrap();
        assert!(gate.dispatch_if_current(8, || {
            lock(&emitted).push("new-output");
        }));
        assert_eq!(&*lock(&emitted), &["new-output"]);
    }

    #[test]
    fn stale_close_cannot_clear_or_emit_for_a_replacement() {
        let gate = GenerationGate::default();
        let mut closed = Vec::new();
        gate.activate(11);
        assert!(gate.clear_if_current(11));
        gate.activate(12);

        if gate.clear_if_current(11) {
            closed.push(11);
        }
        assert!(gate.dispatch_if_current(12, || {}));
        assert!(closed.is_empty());

        if gate.clear_if_current(12) {
            closed.push(12);
        }
        assert_eq!(closed, vec![12]);
    }

    #[test]
    fn output_is_forwarded_in_fixed_bounded_chunks() {
        let input = vec![7_u8; OUTPUT_CHUNK_BYTES * 2 + 31];
        let mut cursor = Cursor::new(input.clone());
        let mut chunks = Vec::new();
        read_fixed_chunks(&mut cursor, |chunk| chunks.push(chunk.to_vec())).unwrap();
        assert!(chunks.iter().all(|chunk| chunk.len() <= OUTPUT_CHUNK_BYTES));
        assert_eq!(chunks.concat(), input);
    }

    #[test]
    fn frontend_commands_are_typed_and_bounded() {
        let task = FrontendCommand::Task {
            id: "task-1".to_owned(),
            text: "hello".to_owned(),
        };
        assert!(task.validate().is_ok());
        assert!(
            FrontendCommand::Cancel {
                id: "bad/id".to_owned()
            }
            .validate()
            .is_err()
        );
        assert!(
            FrontendCommand::Task {
                id: "task-2".to_owned(),
                text: "x".repeat(MAX_TASK_BYTES + 1),
            }
            .validate()
            .is_err()
        );
        assert!(
            FrontendCommand::Confirm {
                task_id: "task-1".to_owned(),
                id: 0,
                approved: true,
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn configure_values_are_restricted() {
        assert!(validate_openrouter_configuration("provider/model", "medium").is_ok());
        assert!(validate_openrouter_configuration("provider model", "medium").is_err());
        assert!(validate_openrouter_configuration("provider/model", "unlimited").is_err());
        assert!(validate_local_configuration("http://127.0.0.1:11434/v1", "qwen3:8b").is_ok());
        assert!(validate_local_configuration(" http://127.0.0.1:11434/v1", "qwen3:8b").is_err());
        assert!(validate_local_configuration("http://127.0.0.1:11434/v1", " ").is_err());
    }

    #[test]
    fn replacement_credentials_remain_transient_until_explicit_commit() {
        let manager = EngineManager::default();
        assert!(
            manager
                .stage_openrouter_key("  synthetic-key  ".to_owned())
                .is_ok()
        );
        assert_eq!(
            lock(&manager.inner.pending_openrouter_key).as_deref(),
            Some("synthetic-key")
        );
        manager.discard_openrouter_key_candidate();
        assert!(lock(&manager.inner.pending_openrouter_key).is_none());
        assert!(manager.stage_openrouter_key("\n".to_owned()).is_err());
    }

    #[test]
    fn local_configuration_is_keyless_and_never_loads_openrouter_credentials() {
        let configuration = ProviderConfiguration::Local {
            base_url: "http://127.0.0.1:11434/v1".to_owned(),
            model: "qwen3:8b".to_owned(),
            vision: true,
        };
        let bytes = encode_configuration(&configuration, || {
            panic!("local configuration must not load the OpenRouter key")
        })
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["provider"], "local");
        assert_eq!(value["base_url"], "http://127.0.0.1:11434/v1");
        assert_eq!(value["model"], "qwen3:8b");
        assert_eq!(value["vision"], true);
        assert!(value.get("api_key").is_none());
        assert!(value.get("reasoning").is_none());
    }

    #[test]
    fn openrouter_configuration_loads_and_embeds_only_its_saved_key() {
        let configuration = ProviderConfiguration::OpenRouter {
            model: "provider/model".to_owned(),
            reasoning: "high".to_owned(),
        };
        let mut bytes =
            encode_configuration(&configuration, || Ok("synthetic-key".to_owned())).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["provider"], "openrouter");
        assert_eq!(value["api_key"], "synthetic-key");
        assert!(value.get("base_url").is_none());
        bytes.zeroize();
    }

    #[test]
    fn deserialization_rejects_unregistered_or_extra_commands() {
        assert!(serde_json::from_str::<FrontendCommand>(r#"{"command":"shutdown"}"#).is_err());
        assert!(
            serde_json::from_str::<FrontendCommand>(
                r#"{"command":"reset","api_key":"must-not-be-accepted"}"#
            )
            .is_err()
        );
    }
}

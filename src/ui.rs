use std::env;
use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{Duration, sleep};

use crate::agent::{TaskResult, Usage};
use crate::config::{Config, ModelOption, PrivacyMode, ProviderKind};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const CYAN: &str = "\x1b[36m";
const GREEN: &str = "\x1b[32m";
const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";
const BLUE: &str = "\x1b[38;5;39m";
const YELLOW: &str = "\x1b[38;5;179m";
const RED: &str = "\x1b[38;5;203m";
const GREY: &str = "\x1b[38;5;245m";

const RULE_WIDTH: usize = 64;

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Eq, PartialEq)]
pub struct ProviderPresentation {
    pub service: &'static str,
    pub reasoning: String,
    pub privacy: String,
}

pub fn provider_presentation(
    provider: ProviderKind,
    reasoning: &str,
    privacy_mode: PrivacyMode,
) -> ProviderPresentation {
    match provider {
        ProviderKind::OpenRouter => ProviderPresentation {
            service: "OpenRouter",
            reasoning: reasoning.to_owned(),
            privacy: privacy_mode.label().to_owned(),
        },
        ProviderKind::Local => ProviderPresentation {
            service: "local OpenAI-compatible",
            reasoning: "not requested".to_owned(),
            privacy: "loopback endpoint; server behavior not verified by Finn".to_owned(),
        },
    }
}

/// Animated single-line activity indicator shown while Finn waits on the model
/// or runs a tool. Renders to stdout only when stdout is a terminal; otherwise
/// it is inert so piped/redirected output stays clean.
pub struct Spinner {
    label: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
    suppressed: Arc<AtomicBool>,
    /// Set by the animation task once it has cleared its line in response to
    /// `suppressed`, and cleared again on `resume`. A streaming sink waits for
    /// this before writing so the animation cannot overwrite the answer's first
    /// bytes (the classic "the first characters are cut off" race).
    quiesced: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

impl Spinner {
    /// Starts a spinner with an initial `label`. On a non-terminal stdout the
    /// spinner does nothing, so callers can use it unconditionally.
    pub fn start(label: impl Into<String>) -> Self {
        let label = Arc::new(Mutex::new(label.into()));
        if crate::desktop::enabled()
            && let Ok(text) = label.try_lock()
        {
            crate::desktop::emit(serde_json::json!({"event":"activity","text":*text}));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let suppressed = Arc::new(AtomicBool::new(false));
        let quiesced = Arc::new(AtomicBool::new(false));
        if !io::stdout().is_terminal() || !color_enabled() {
            // No animation runs, so a sink never has to wait for the line to be
            // clear: mark it quiesced up front.
            quiesced.store(true, Ordering::Relaxed);
            return Self {
                label,
                stop,
                suppressed,
                quiesced,
                task: None,
            };
        }
        let task_label = Arc::clone(&label);
        let task_stop = Arc::clone(&stop);
        let task_suppressed = Arc::clone(&suppressed);
        let task_quiesced = Arc::clone(&quiesced);
        let task = tokio::spawn(async move {
            let started = Instant::now();
            let mut frame = 0_usize;
            let mut cleared = false;
            while !task_stop.load(Ordering::Relaxed) {
                // When suppressed (e.g. the answer is streaming), clear the line
                // once and stop drawing, but keep the task alive so stop() joins.
                if task_suppressed.load(Ordering::Relaxed) {
                    if !cleared {
                        let mut out = io::stdout().lock();
                        let _ = write!(out, "\r\x1b[2K");
                        let _ = out.flush();
                        cleared = true;
                    }
                    // Announce that the line is clear and we are done drawing so
                    // a waiting streaming sink can safely take over the line.
                    task_quiesced.store(true, Ordering::Release);
                    sleep(Duration::from_millis(50)).await;
                    continue;
                }
                cleared = false;
                task_quiesced.store(false, Ordering::Relaxed);
                let text = task_label.lock().await.clone();
                let glyph = SPINNER_FRAMES[frame % SPINNER_FRAMES.len()];
                let elapsed = started.elapsed().as_secs_f64();
                {
                    let mut out = io::stdout().lock();
                    let _ = write!(
                        out,
                        "\r\x1b[2K{BLUE}{glyph}{RESET} {text} {DIM}{elapsed:.1}s{RESET}"
                    );
                    let _ = out.flush();
                }
                frame += 1;
                sleep(Duration::from_millis(90)).await;
            }
        });
        Self {
            label,
            stop,
            suppressed,
            quiesced,
            task: Some(task),
        }
    }

    /// Returns the flag the animation checks to suppress drawing. Flipping it to
    /// `true` lets a synchronous streaming sink take over the line safely. After
    /// setting it, callers must call [`wait_until_quiet`] before writing so the
    /// animation cannot overwrite the first bytes they emit.
    pub fn suppressor(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.suppressed)
    }

    /// The acknowledgement flag the animation sets once it has cleared its line
    /// and stopped drawing in response to suppression. See [`wait_until_quiet`].
    pub fn quiesced_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.quiesced)
    }

    /// Re-enables animation after a suppressed stretch.
    pub fn resume(&self) {
        self.quiesced.store(false, Ordering::Relaxed);
        self.suppressed.store(false, Ordering::Relaxed);
    }

    /// Replaces the activity label shown next to the spinner.
    pub async fn set_label(&self, label: impl Into<String>) {
        let text = label.into();
        crate::desktop::emit_if_enabled(serde_json::json!({"event":"activity","text":text}));
        *self.label.lock().await = text;
    }

    /// Clears the current spinner line so the caller can print a durable line
    /// without the animation overwriting it. The animation, if running, redraws
    /// on its next frame below the printed output.
    pub async fn pause_line(&self) {
        if self.task.is_some() {
            let mut out = io::stdout().lock();
            let _ = write!(out, "\r\x1b[2K");
            let _ = out.flush();
        }
    }

    /// Suppresses animation while an interactive terminal prompt owns stdout.
    /// Unlike [`pause_line`], this waits for the animation task to acknowledge
    /// suppression so it cannot immediately redraw over the prompt.
    pub async fn pause_for_prompt(&self) {
        self.suppressed.store(true, Ordering::Release);
        if self.task.is_none() {
            return;
        }
        for _ in 0..40 {
            if self.quiesced.load(Ordering::Acquire) {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    }

    /// Stops the animation and clears the spinner line.
    pub async fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            let _ = task.await;
            let mut out = io::stdout().lock();
            let _ = write!(out, "\r\x1b[2K");
            let _ = out.flush();
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        // If the owning task is cancelled (e.g. Ctrl-C) without calling stop(),
        // signal the animation to end and clear the line so the terminal is not
        // left with a dangling spinner or a background task still drawing.
        self.stop.store(true, Ordering::Relaxed);
        if self.task.is_some() {
            let mut out = io::stdout().lock();
            let _ = write!(out, "\r\x1b[2K");
            let _ = out.flush();
        }
    }
}

/// Blocks until the spinner animation has acknowledged suppression by clearing
/// its line, so a synchronous streaming sink can write without the animation
/// overwriting the first bytes of the answer. `quiesced` is the flag from
/// [`Spinner::quiesced_flag`]. The wait is bounded so a missing or already
/// stopped animation can never hang the caller.
pub fn wait_until_quiet(quiesced: &AtomicBool) {
    // The animation polls suppression every ~50ms; a handful of short spins
    // comfortably covers one poll interval without a hard dependency on timing.
    for _ in 0..400 {
        if quiesced.load(Ordering::Acquire) {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub struct CommandSpec {
    pub name: &'static str,
    pub description: &'static str,
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "/commands",
        description: "Show the command list",
    },
    CommandSpec {
        name: "/help",
        description: "Show help",
    },
    CommandSpec {
        name: "/model",
        description: "Select the active model",
    },
    CommandSpec {
        name: "/models",
        description: "Select the active model",
    },
    CommandSpec {
        name: "/clear",
        description: "Start a fresh conversation",
    },
    CommandSpec {
        name: "/exit",
        description: "Leave Finn",
    },
    CommandSpec {
        name: "/quit",
        description: "Leave Finn",
    },
];

pub fn render_startup(config: &Config, tool_count: usize) {
    let provider = provider_presentation(
        config.provider_kind(),
        &config.reasoning_effort,
        config.privacy_mode,
    );
    // Each content line is a (plain, colored) pair. The plain text is measured
    // to size the box so nothing overflows the border; the colored text is what
    // gets printed.
    let mut lines: Vec<(String, String)> = vec![
        (
            format!("Finn v{VERSION}  ·  natural-language desktop assistant"),
            format!(
                "{} {}",
                style("Finn", &format!("{BOLD}{BLUE}")),
                style(
                    &format!("v{VERSION}  ·  natural-language desktop assistant"),
                    DIM
                )
            ),
        ),
        (
            format!(
                "model {}  reasoning {}  privacy {}  tools {}  api {}",
                config.model, provider.reasoning, provider.privacy, tool_count, provider.service
            ),
            format!(
                "{}  {}  {}  {}  {}",
                field("model", &config.model),
                field("reasoning", &provider.reasoning),
                field("privacy", &provider.privacy),
                field("tools", &tool_count.to_string()),
                field("api", provider.service)
            ),
        ),
    ];
    if let Some(vision_model) = &config.vision_model {
        lines.push((
            format!("vision route {vision_model}"),
            field("vision route", vision_model),
        ));
    }

    // Inner width = widest plain line, with two spaces of padding on each side.
    let inner = lines
        .iter()
        .map(|(plain, _)| plain.chars().count())
        .max()
        .unwrap_or(0)
        + 4;

    println!("{}", style(&format!("╭{}╮", "─".repeat(inner)), BLUE));
    for (plain, colored) in &lines {
        let pad = inner.saturating_sub(plain.chars().count() + 2);
        println!(
            "{}  {}{}{}",
            style("│", BLUE),
            colored,
            " ".repeat(pad),
            style("│", BLUE)
        );
    }
    println!("{}", style(&format!("╰{}╯", "─".repeat(inner)), BLUE));
    println!(
        "{}",
        style(
            "Tell Finn what to do. Questions stay read-only; tasks run immediately.",
            DIM
        )
    );
    println!(
        "{}",
        style(
            "Type / then Tab for commands  ·  /clear to reset  ·  end a line with \\ for multi-line.",
            DIM
        )
    );
    println!(
        "{}",
        style(
            "Ctrl-C cancels a running task  ·  Ctrl-C at the prompt exits.",
            DIM
        )
    );
    println!();
}

pub fn render_commands() {
    println!("{}", style("Commands", &format!("{BOLD}{BLUE}")));
    for command in COMMANDS {
        println!(
            "  {}  {}",
            style(&format!("{:<10}", command.name), CYAN),
            style(command.description, DIM)
        );
    }
    println!();
    println!(
        "{}",
        style(
            "Everything else is a natural-language task. Paste or drag an image path to send it.",
            DIM
        )
    );
    println!();
}

pub fn render_models(active_model: &str, models: &[ModelOption], provider: ProviderKind) {
    println!("{}", style("Available models", &format!("{BOLD}{BLUE}")));
    for (index, model) in models.iter().enumerate() {
        let is_active = model.id == active_model;
        let marker = if is_active {
            style("●", GREEN)
        } else {
            style("·", DIM)
        };
        let id = if is_active {
            style(&model.id, BOLD)
        } else {
            model.id.clone()
        };
        println!(
            "  {} {:>2}. {}  {}",
            marker,
            index + 1,
            id,
            style(&format!("[{}]", model.kind.label()), DIM)
        );
    }
    println!();
    let guidance = if provider == ProviderKind::Local {
        "Local mode is pinned to FINN_MODEL. Update it and restart Finn to switch models."
    } else {
        "Enter a number or an exact custom model ID. Press Enter to cancel."
    };
    println!("{}", style(guidance, DIM));
}

pub fn resolve_model_selection(
    input: &str,
    models: &[ModelOption],
) -> Result<Option<ModelOption>, String> {
    let selection = input.trim();
    if selection.is_empty() {
        return Ok(None);
    }
    if let Ok(index) = selection.parse::<usize>() {
        return models
            .get(index.wrapping_sub(1))
            .map(|model| Some(model.clone()))
            .ok_or_else(|| format!("Model selection must be between 1 and {}.", models.len()));
    }
    Ok(Some(ModelOption {
        id: selection.to_owned(),
        kind: crate::config::model_kind_for_id(selection),
    }))
}

const REASONING_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub fn render_reasoning_options(current: &str) {
    println!("Reasoning effort (current: {current})");
    for (index, effort) in REASONING_EFFORTS.iter().enumerate() {
        println!("  {}. {effort}", index + 1);
    }
    println!("Enter a number or effort name. Press Enter to keep {current}.");
    println!("Higher effort can take longer. OpenRouter maps levels to model support.");
}

pub fn resolve_reasoning_selection(input: &str, current: &str) -> Result<String, String> {
    let selection = input.trim().to_ascii_lowercase();
    if selection.is_empty() {
        return Ok(current.to_owned());
    }
    if let Ok(index) = selection.parse::<usize>() {
        return REASONING_EFFORTS
            .get(index.wrapping_sub(1))
            .map(|effort| (*effort).to_owned())
            .ok_or_else(|| "Choose a reasoning number from 1 to 5.".to_owned());
    }
    if REASONING_EFFORTS.contains(&selection.as_str()) {
        return Ok(selection);
    }
    Err("Choose low, medium, high, xhigh, or max.".to_owned())
}

pub fn clear_screen() {
    print!("\x1b[2J\x1b[H");
    let _ = io::stdout().flush();
}

/// Builds the plain prompt passed to rustyline. It must not contain ANSI or
/// other control bytes: rustyline calculates wrapping and cursor positions
/// from this exact string, especially after SIGWINCH terminal resizes.
pub fn prompt(label: &str) -> String {
    format!("{label} › ")
}

/// Applies prompt color through rustyline's Highlighter API. The highlighted
/// form has the same visible width as [`prompt`], which keeps redraws correct.
pub fn highlight_prompt(prompt: &str) -> String {
    style(prompt, CYAN)
}

pub fn render_tool_call(index: u64, name: &str, status: &str) {
    let (glyph, glyph_color) = match status {
        "complete" => ("✔", GREEN),
        "denied" => ("⊘", YELLOW),
        _ => ("✗", RED),
    };
    println!(
        "  {} {} {}{}",
        style(glyph, glyph_color),
        style(&tool_label(name), BOLD),
        style(&format!("#{index}"), DIM),
        if status == "complete" {
            String::new()
        } else {
            style(&format!("  {status}"), glyph_color)
        }
    );
}

pub fn render_tool_error(detail: &str) {
    println!("    {}", style(&compact_tool_error(detail), DIM));
}

fn compact_tool_error(detail: &str) -> String {
    const MAX_CHARS: usize = 240;
    let normalized = detail
        .strip_prefix("ERROR:")
        .unwrap_or(detail)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = normalized.chars();
    let shortened = chars.by_ref().take(MAX_CHARS).collect::<String>();
    if chars.next().is_some() {
        format!("{shortened}…")
    } else {
        shortened
    }
}

/// The header line printed above Finn's answer, e.g. `● Finn`.
pub fn answer_header() -> String {
    format!(
        "{} {}",
        style("●", GREEN),
        style("Finn", &format!("{BOLD}{GREEN}"))
    )
}

pub fn render_task_result(result: &TaskResult, reasoning: &str) {
    if result.tool_errors > 0 {
        println!(
            "\nTask ended with {} failed or denied tool call(s). Check the results before relying on the answer; a later retry may have recovered an earlier failure.",
            result.tool_errors
        );
    }
    // When the answer was streamed live, its body and header are already on
    // screen; only add spacing and the summary. Otherwise print the header and
    // the markdown-rendered answer here.
    if result.answer_streamed {
        println!();
    } else {
        println!();
        println!("{}", answer_header());
        println!(
            "{}",
            crate::markdown::render(&result.answer, color_enabled())
        );
        println!();
    }

    let rule = "─".repeat(RULE_WIDTH);
    println!("{}", style(&rule, GREY));
    println!(
        "  {}   {}   {}   {}",
        field("turn", &result.turn.to_string()),
        field("model", &result.model),
        field("reasoning", reasoning),
        field("tools", &result.tool_calls.to_string())
    );
    println!(
        "  {}   {}   {}",
        field("tokens", &format_usage(result.task_usage)),
        field("session", &format_number(result.session_usage.total_tokens)),
        field("rounds", &result.api_rounds.to_string())
    );
    let mut extras = vec![field("elapsed", &format_duration(result.elapsed_ms))];
    if result.task_usage.cached_input_tokens > 0 {
        extras.push(field(
            "cached",
            &format_number(result.task_usage.cached_input_tokens),
        ));
    }
    if result.task_usage.reasoning_tokens > 0 {
        extras.push(field(
            "reasoning tokens",
            &format_number(result.task_usage.reasoning_tokens),
        ));
    }
    if result.task_usage.web_search_requests > 0 || result.task_usage.web_fetch_requests > 0 {
        extras.push(field(
            "web",
            &format!(
                "{} search + {} fetch",
                format_number(result.task_usage.web_search_requests),
                format_number(result.task_usage.web_fetch_requests)
            ),
        ));
    } else if result.task_usage.web_grounded_responses > 0 {
        extras.push(field("web", "used"));
    }
    if !result.response_id.is_empty() {
        extras.push(field("response", &short_id(&result.response_id)));
    }
    println!("  {}", extras.join("   "));
    println!("{}", style(&rule, GREY));
    println!();
}

fn format_usage(usage: Usage) -> String {
    format!(
        "{} in + {} out = {}",
        format_number(usage.input_tokens),
        format_number(usage.output_tokens),
        format_number(usage.total_tokens)
    )
}

fn field(name: &str, value: &str) -> String {
    format!("{} {}", style(name, GREY), style(value, BOLD))
}

pub fn tool_label(name: &str) -> String {
    name.replace('_', " ")
}

fn short_id(value: &str) -> String {
    const MAX: usize = 28;
    if value.len() <= MAX {
        value.to_owned()
    } else {
        format!("{}...", &value[..MAX])
    }
}

fn format_number(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, character) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            result.push(',');
        }
        result.push(character);
    }
    result
}

fn format_duration(milliseconds: u128) -> String {
    if milliseconds < 1_000 {
        format!("{milliseconds}ms")
    } else {
        format!("{:.2}s", milliseconds as f64 / 1_000.0)
    }
}

fn style(value: &str, code: &str) -> String {
    if color_enabled() {
        format!("{code}{value}{RESET}")
    } else {
        value.to_owned()
    }
}

fn color_enabled() -> bool {
    env::var_os("NO_COLOR").is_none() && env::var("TERM").is_ok_and(|term| term != "dumb")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn spinner_lifecycle_is_safe_without_a_terminal() {
        // In the test harness stdout is not a terminal, so the spinner is
        // inert. Starting, relabeling, pausing, and stopping must not panic and
        // must leave no background task running.
        let spinner = Spinner::start("Thinking");
        spinner.set_label("Running path status").await;
        spinner.pause_line().await;
        spinner.pause_for_prompt().await;
        assert!(spinner.suppressed.load(Ordering::Acquire));
        spinner.resume();
        assert!(!spinner.suppressed.load(Ordering::Acquire));
        spinner.stop().await;
    }

    #[tokio::test]
    async fn inert_spinner_reports_quiesced_so_sinks_never_block() {
        // Without a terminal there is no animation to overwrite streamed output,
        // so a waiting sink must observe the line as already quiet and not spin
        // for the full timeout.
        let spinner = Spinner::start("Thinking");
        assert!(spinner.quiesced_flag().load(Ordering::Acquire));
        let started = Instant::now();
        wait_until_quiet(&spinner.quiesced_flag());
        assert!(started.elapsed() < Duration::from_millis(50));
        spinner.stop().await;
    }

    #[test]
    fn wait_until_quiet_returns_once_the_flag_is_set() {
        let flag = AtomicBool::new(false);
        // A brief spin then set from another thread mirrors the animation task
        // acknowledging suppression while the sink waits.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(5));
                flag.store(true, Ordering::Release);
            });
            wait_until_quiet(&flag);
        });
        assert!(flag.load(Ordering::Acquire));
    }

    #[test]
    fn formats_token_counts() {
        assert_eq!(format_number(0), "0");
        assert_eq!(format_number(999), "999");
        assert_eq!(format_number(1_234), "1,234");
        assert_eq!(format_number(1_234_567), "1,234,567");
    }

    #[test]
    fn formats_elapsed_duration() {
        assert_eq!(format_duration(845), "845ms");
        assert_eq!(format_duration(1_234), "1.23s");
    }

    #[test]
    fn formats_usage_summary() {
        let usage = Usage {
            input_tokens: 1_200,
            output_tokens: 300,
            total_tokens: 1_500,
            ..Usage::default()
        };
        assert_eq!(format_usage(usage), "1,200 in + 300 out = 1,500");
    }

    #[test]
    fn provider_presentation_does_not_claim_cloud_controls_for_local_mode() {
        assert_eq!(
            provider_presentation(ProviderKind::Local, "max", PrivacyMode::Strict),
            ProviderPresentation {
                service: "local OpenAI-compatible",
                reasoning: "not requested".to_owned(),
                privacy: "loopback endpoint; server behavior not verified by Finn".to_owned(),
            }
        );
        assert_eq!(
            provider_presentation(ProviderKind::OpenRouter, "high", PrivacyMode::Strict),
            ProviderPresentation {
                service: "OpenRouter",
                reasoning: "high".to_owned(),
                privacy: "strict".to_owned(),
            }
        );
    }

    #[test]
    fn compacts_tool_errors_for_terminal_display() {
        assert_eq!(
            compact_tool_error("ERROR: MAIL_TIMEOUT:\n Apple Mail stalled"),
            "MAIL_TIMEOUT: Apple Mail stalled"
        );
        assert!(compact_tool_error(&"x".repeat(300)).ends_with('…'));
    }

    #[test]
    fn readline_prompt_is_plain_and_highlighting_preserves_visible_text() {
        let prompt = prompt("finn");
        assert_eq!(prompt, "finn › ");
        assert!(!prompt.chars().any(char::is_control));
        assert!(!prompt.contains('\x1b'));

        let highlighted = highlight_prompt(&prompt);
        assert!(highlighted.contains(&prompt));
    }

    #[test]
    fn resolves_menu_and_custom_model_selections() {
        let models = [
            ModelOption {
                id: "model-a".to_owned(),
                kind: crate::config::ModelKind::Assistant,
            },
            ModelOption {
                id: "model-b".to_owned(),
                kind: crate::config::ModelKind::ImageGeneration,
            },
        ];
        assert_eq!(
            resolve_model_selection("2", &models).unwrap(),
            Some(models[1].clone())
        );
        assert_eq!(
            resolve_model_selection("provider/custom", &models).unwrap(),
            Some(ModelOption {
                id: "provider/custom".to_owned(),
                kind: crate::config::ModelKind::Assistant,
            })
        );
        assert_eq!(resolve_model_selection("", &models).unwrap(), None);
        assert!(resolve_model_selection("3", &models).is_err());
    }
}

#[cfg(test)]
mod reasoning_tests {
    use super::*;

    #[test]
    fn reasoning_selection_accepts_names_numbers_and_current_setting() {
        assert_eq!(resolve_reasoning_selection("3", "medium").unwrap(), "high");
        assert_eq!(
            resolve_reasoning_selection(" HIGH ", "low").unwrap(),
            "high"
        );
        assert_eq!(resolve_reasoning_selection("", "max").unwrap(), "max");
        for input in ["0", "6", "-1", "unknown"] {
            assert!(resolve_reasoning_selection(input, "medium").is_err());
        }
    }
}

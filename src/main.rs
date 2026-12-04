mod agent;
mod catalog;
mod config;
mod desktop;
#[cfg(test)]
mod evals;
mod input;
#[cfg(test)]
mod live_evals;
mod local_resume;
mod markdown;
mod orchestrator;
mod platform;
mod play_translation;
mod prompt;
mod provider;
mod tools;
mod ui;

use std::env;

use agent::Agent;
use anyhow::Result;
use config::{Config, ProviderKind};
use prompt::{SlashHelper, normalize_multiline};
use rustyline::config::BellStyle;
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::{CompletionType, Config as ReadlineConfig, Editor};
use tools::ToolContext;

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "translate-play") {
        return play_translation::run(&args[1..]);
    }
    if args.as_slice() == ["--desktop"] {
        return desktop::run().await;
    }
    if args.first().is_some_and(|arg| arg == "--check") {
        let check = config::validate_for_check()?;
        let provider =
            ui::provider_presentation(check.provider, &check.reasoning_effort, check.privacy_mode);
        let key_status = match (check.provider, check.credential_configured) {
            (_, true) => "set",
            (ProviderKind::OpenRouter, false) => "missing",
            (ProviderKind::Local, false) => "not required for validated loopback endpoints",
        };
        println!("Finn check:");
        println!("version: {}", env!("CARGO_PKG_VERSION"));
        println!("platform: {}", platform::name());
        println!(
            "apple_mail: {}",
            if cfg!(target_os = "macos") {
                "available"
            } else {
                "unavailable on this platform"
            }
        );
        println!("provider: {}", check.provider.label());
        println!("model: {}", check.model);
        println!("reasoning: {}", provider.reasoning);
        println!("privacy: {}", provider.privacy);
        println!("tools: {}", tools::definitions().len());
        println!("shell: unavailable (use dedicated tools or Codex delegation)");
        println!(
            "web: {}",
            if check.provider == ProviderKind::Local {
                "unavailable (requires OpenRouter server tools)"
            } else {
                "available on explicit requests"
            }
        );
        match check.provider {
            ProviderKind::OpenRouter => println!("OPENROUTER_API_KEY: {key_status}"),
            ProviderKind::Local => println!("provider credential: {key_status}"),
        }
        return Ok(());
    }

    let mut config = Config::load()?;
    tokio::fs::create_dir_all(&config.data_dir).await?;

    // One-shot and image tasks have no interactive terminal to answer a
    // confirmation, so high-impact actions auto-deny there. The interactive
    // REPL prompts the user instead.
    let confirmer = if args.is_empty() {
        tools::Confirmer::interactive()
    } else {
        tools::Confirmer::auto_deny()
    };
    let context = ToolContext::new(config.home.clone(), config.data_dir.clone(), confirmer);
    let mut agent = Agent::new(config.clone(), context)?;

    if !args.is_empty() {
        let task = args.join(" ");
        let result = if let Some(path) = input::pasted_image_path(&task).await {
            let data_url = input::image_data_url(&path, &config.home).await?;
            let log_task = format!("[image: {}]", path.display());
            agent
                .run_image_task(
                    "Analyze this image. Describe what you see and respond helpfully.",
                    &data_url,
                    &log_task,
                )
                .await?
        } else {
            agent.run_task(&task).await?
        };
        let provider = ui::provider_presentation(
            config.provider_kind(),
            &config.reasoning_effort,
            config.privacy_mode,
        );
        ui::render_task_result(&result, &provider.reasoning);
        return Ok(());
    }

    ui::clear_screen();
    ui::render_startup(&config, tools::definitions().len());
    let readline_config = ReadlineConfig::builder()
        .completion_type(CompletionType::List)
        .completion_show_all_if_ambiguous(true)
        .bell_style(BellStyle::None)
        .build();
    let mut editor = Editor::<SlashHelper, DefaultHistory>::with_config(readline_config)?;
    editor.set_helper(Some(SlashHelper));

    loop {
        let line = match editor.readline(&ui::prompt("finn")) {
            Ok(line) => line,
            Err(ReadlineError::Interrupted | ReadlineError::Eof) => break,
            Err(error) => return Err(error.into()),
        };
        // Join backslash line-continuations; fenced/plain multi-line text is
        // preserved so scripts and code blocks paste cleanly.
        let joined = normalize_multiline(&line);
        let task = joined.trim();
        if task.is_empty() {
            continue;
        }
        if let Some(path) = input::pasted_image_path(task).await {
            let data_url = match input::image_data_url(&path, &config.home).await {
                Ok(data_url) => data_url,
                Err(error) => {
                    eprintln!("Cannot load image: {error:#}");
                    continue;
                }
            };
            let prompt = "Analyze this image. Describe what you see and respond helpfully.";
            let log_task = format!("[image: {}]", path.display());
            match agent.run_image_task(prompt, &data_url, &log_task).await {
                Ok(result) => {
                    let provider = ui::provider_presentation(
                        config.provider_kind(),
                        &config.reasoning_effort,
                        config.privacy_mode,
                    );
                    ui::render_task_result(&result, &provider.reasoning);
                }
                Err(error) => eprintln!("Image task failed: {error:#}"),
            }
            continue;
        }
        if task.starts_with('/') {
            match task.to_ascii_lowercase().as_str() {
                "/commands" | "/help" => ui::render_commands(),
                "/clear" | "/reset" | "/new" => {
                    let discarded = agent.reset();
                    ui::clear_screen();
                    ui::render_startup(&config, tools::definitions().len());
                    if discarded == 0 {
                        println!("Started a fresh conversation.");
                    } else {
                        println!("Cleared {discarded} turn(s); started a fresh conversation.");
                    }
                }
                "/model" | "/models" => {
                    println!("Loading available models...");
                    let catalog = catalog::discover(&config).await;
                    for warning in &catalog.warnings {
                        eprintln!("Model catalog warning: {warning}");
                    }
                    ui::render_models(&config.model, &catalog.models, config.provider_kind());
                    if config.provider_kind() == ProviderKind::Local {
                        continue;
                    }
                    let selection = match editor.readline(&ui::prompt("model")) {
                        Ok(selection) => selection,
                        Err(ReadlineError::Interrupted | ReadlineError::Eof) => continue,
                        Err(error) => return Err(error.into()),
                    };
                    match ui::resolve_model_selection(&selection, &catalog.models) {
                        Ok(Some(model)) => {
                            let mut selected_config = config.switched(&model);
                            if model.kind == config::ModelKind::Assistant {
                                ui::render_reasoning_options(&config.reasoning_effort);
                                let effort = loop {
                                    match editor.readline(&ui::prompt("reasoning")) {
                                        Ok(input) => match ui::resolve_reasoning_selection(
                                            &input,
                                            &config.reasoning_effort,
                                        ) {
                                            Ok(effort) => break Some(effort),
                                            Err(error) => eprintln!("{error}"),
                                        },
                                        Err(ReadlineError::Interrupted | ReadlineError::Eof) => {
                                            break None;
                                        }
                                        Err(error) => return Err(error.into()),
                                    }
                                };
                                let Some(effort) = effort else {
                                    println!("Model selection cancelled.");
                                    continue;
                                };
                                selected_config.reasoning_effort = effort;
                            }

                            let preserved_turns = agent.switch_model(selected_config.clone());
                            config = selected_config;
                            println!("Active model: {}", config.model);
                            if config.provider_kind() == ProviderKind::OpenRouter
                                && config.model_kind == config::ModelKind::Assistant
                            {
                                println!("Reasoning effort: {}", config.reasoning_effort);
                            }
                            if preserved_turns == 0 {
                                println!("Starting a fresh conversation on the new model.");
                            } else {
                                println!(
                                    "Replayed {preserved_turns} text turn(s) onto the new model. Tool results and image inputs from the previous model are not carried over."
                                );
                            }
                        }
                        Ok(None) => {}
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "/exit" | "/quit" => break,
                _ => eprintln!("Unknown command: {task}. Type /commands for a list."),
            }
            continue;
        }
        if matches!(task.to_ascii_lowercase().as_str(), "exit" | "quit") {
            break;
        }
        editor.add_history_entry(task)?;

        // Run the task but let Ctrl-C cancel it mid-flight. On cancellation we
        // restore the pre-task snapshot so the session stays consistent, then
        // return to the prompt instead of exiting.
        let checkpoint = agent.checkpoint();
        tokio::select! {
            outcome = agent.run_task(task) => match outcome {
                Ok(result) => {
                    let provider = ui::provider_presentation(
                        config.provider_kind(),
                        &config.reasoning_effort,
                        config.privacy_mode,
                    );
                    ui::render_task_result(&result, &provider.reasoning);
                }
                Err(error) => eprintln!("Task failed: {error:#}"),
            },
            _ = tokio::signal::ctrl_c() => {
                agent.restore(checkpoint);
                agent.record_cancellation(task).await;
                println!("\nCancelled. Returned to the prompt; the conversation is unchanged.");
                let recovery = agent.recovery_summary();
                if !recovery.is_empty() { println!("{recovery}"); }
            }
        }
    }

    Ok(())
}

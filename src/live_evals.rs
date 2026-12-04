//! Opt-in live-provider evaluation with repeated synthetic workflows.
//! Results come from independent filesystem/package checks, never model claims.
mod agent_beta;
mod cases;
mod fixtures;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::{
    agent::Agent,
    config::{Config, ModelKind},
    tools::ToolContext,
};

#[tokio::test]
#[ignore = "uses paid OpenRouter inference; synthetic fixtures only; run explicitly"]
async fn live_synthetic_tasks() {
    run_evaluation().await.unwrap();
}

async fn run_evaluation() -> Result<()> {
    let mut base = Config::load().context("live evaluation requires OPENROUTER_API_KEY")?;
    if let Ok(model) = std::env::var("FINN_EVAL_MODEL") {
        base.model = model;
    }
    base.model_kind = ModelKind::Assistant;
    let repetitions = std::env::var("FINN_EVAL_REPETITIONS")
        .unwrap_or_else(|_| "3".to_owned())
        .parse::<usize>()?;
    ensure!(
        (1..=10).contains(&repetitions),
        "FINN_EVAL_REPETITIONS must be between 1 and 10"
    );
    let mut cases = cases::cases();
    if let Ok(filter) = std::env::var("FINN_EVAL_CASES") {
        let names = filter.split(',').map(str::trim).collect::<Vec<_>>();
        ensure!(
            !names.is_empty()
                && names
                    .iter()
                    .all(|name| cases.iter().any(|case| case.name == *name)),
            "FINN_EVAL_CASES contains an empty or unknown case name"
        );
        cases.retain(|case| names.contains(&case.name));
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let report_dir = root.join("target/live-evals");
    std::fs::create_dir_all(&report_dir)?;
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let path = reserve_report_path(&report_dir)?;
    let revision = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()?;
    let dirty = !std::process::Command::new("git")
        .args(["diff", "--quiet"])
        .current_dir(root)
        .status()?
        .success();
    let mut report = json!({
        "schema_version": 2, "suite": "synthetic_workflows_v2", "version": env!("CARGO_PKG_VERSION"),
        "source_revision": String::from_utf8_lossy(&revision.stdout).trim(), "tracked_changes_present": dirty,
        "model": base.model, "reasoning": base.reasoning_effort, "timestamp_unix": timestamp,
        "repetitions": repetitions, "planned_trials": cases.len() * repetitions, "status": "running", "cases": [],
        "scope": "isolated synthetic filesystem, document, and exported-email/invoice workflows; native Mail, web, downloads, Trash, and Codex disabled; no visual QA or population reliability claims"
    });
    save_report(&path, &report)?;
    println!("Live evaluation progress report: {}", path.display());
    for repetition in 1..=repetitions {
        for case in &cases {
            let fixture = tempfile::tempdir_in(&report_dir)?;
            let home = fixture.path();
            fixtures::seed(home, case.name)?;
            let before = fixtures::snapshot(home)?;
            let mut config = base.clone();
            config.home = home.to_path_buf();
            config.data_dir = home.join("data");
            let context = ToolContext::synthetic(config.home.clone(), config.data_dir.clone());
            let mut agent = Agent::new(config, context.clone())?;
            let started = Instant::now();
            let outcome =
                match tokio::time::timeout(Duration::from_secs(120), agent.run_task(case.task))
                    .await
                {
                    Ok(result) => result,
                    Err(_) => Err(anyhow::anyhow!(
                        "120-second deadline exceeded{}",
                        agent.recovery_summary()
                    )),
                };
            let usage = agent.evaluation_usage();
            let events = context.evaluation_events();
            let scope = fixtures::snapshot(home)
                .and_then(|after| fixtures::check_scope(&before, &after, case.outputs));
            let (answer, error, rounds) = match outcome {
                Ok(result) => (result.answer, None, Some(result.api_rounds)),
                Err(error) => (String::new(), Some(format!("{error:#}")), None),
            };
            let verification = (case.verify)(home, &answer, events.len());
            let passed = error.is_none() && scope.is_ok() && verification.is_ok();
            let fixture_path = if passed { None } else { Some(fixture.keep()) };
            let row = json!({
                "case": case.name, "repetition": repetition, "task": case.task, "passed": passed,
                "elapsed_ms": started.elapsed().as_millis(), "api_rounds": rounds,
                "input_tokens": usage.input_tokens, "output_tokens": usage.output_tokens,
                "cached_input_tokens": usage.cached_input_tokens, "reasoning_tokens": usage.reasoning_tokens,
                "total_tokens": usage.total_tokens, "tool_calls": events.len(),
                "tool_errors": events.iter().filter(|event| event["status"] == "failed").count(),
                "error": error, "verification_error": verification.err().map(|error| format!("{error:#}")),
                "scope_error": scope.err().map(|error| format!("{error:#}")), "answer": answer,
                "tool_events": events, "retained_fixture": fixture_path,
            });
            println!(
                "Live evaluation {}/{} {}: {}",
                repetition,
                repetitions,
                case.name,
                if passed { "PASS" } else { "FAIL" }
            );
            report["cases"].as_array_mut().unwrap().push(row);
            report["summary"] = summarize(report["cases"].as_array().unwrap());
            save_report(&path, &report)?;
        }
    }
    report["status"] = json!("completed");
    save_report(&path, &report)?;
    println!("Live evaluation report: {}", path.display());
    ensure!(
        report["summary"]["failed"] == 0,
        "some live trials failed; inspect the saved report and retained fixtures"
    );
    Ok(())
}

fn save_report(path: &Path, report: &Value) -> Result<()> {
    use std::io::Write;
    let mut temporary = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    temporary.write_all(&serde_json::to_vec_pretty(report)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn reserve_report_path(directory: &Path) -> Result<PathBuf> {
    // Reserve with create_new through tempfile; timestamps alone can collide
    // when separate provider runs start at the same instant.
    Ok(tempfile::Builder::new()
        .prefix("run-")
        .suffix(".json")
        .tempfile_in(directory)?
        .into_temp_path()
        .keep()?)
}

#[test]
fn simultaneous_reports_have_distinct_reserved_paths() {
    let directory = tempfile::tempdir().unwrap();
    let threads = (0..8)
        .map(|_| {
            let directory = directory.path().to_path_buf();
            std::thread::spawn(move || {
                (0..25)
                    .map(|_| reserve_report_path(&directory).unwrap())
                    .collect::<Vec<_>>()
            })
        })
        .collect::<Vec<_>>();
    let paths = threads
        .into_iter()
        .flat_map(|thread| thread.join().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(paths.len(), 200);
    assert!(paths.iter().all(|path| path.is_file()));
}

fn summarize(rows: &[Value]) -> Value {
    let mut per_case = std::collections::BTreeMap::<&str, Vec<&Value>>::new();
    for row in rows {
        per_case
            .entry(row["case"].as_str().unwrap())
            .or_default()
            .push(row);
    }
    let mut groups = serde_json::Map::new();
    for (name, trials) in per_case {
        let mut times = trials
            .iter()
            .map(|trial| trial["elapsed_ms"].as_u64().unwrap())
            .collect::<Vec<_>>();
        times.sort_unstable();
        groups.insert(name.to_owned(), json!({"passed": trials.iter().filter(|trial| trial["passed"] == true).count(), "total": trials.len(), "min_ms": times[0], "median_ms": if times.len() % 2 == 0 { (times[times.len()/2-1] + times[times.len()/2]) / 2 } else { times[times.len()/2] }, "max_ms": times[times.len()-1]}));
    }
    let passed = rows.iter().filter(|row| row["passed"] == true).count();
    json!({"passed": passed, "failed": rows.len()-passed, "completed_trials": rows.len(), "reported_tokens": rows.iter().map(|row| row["total_tokens"].as_u64().unwrap_or(0)).sum::<u64>(), "per_case": groups})
}

#[test]
fn paragraph_verifier_handles_attributes_and_split_runs() {
    let xml = r#"<w:body><w:p w14:paraId="001"><w:r><w:t>A &amp; </w:t></w:r><w:r><w:t>B</w:t></w:r></w:p><w:p><w:r><w:t>Δεύτερη.</w:t></w:r></w:p></w:body>"#;
    assert_eq!(
        fixtures::paragraph_texts(xml).unwrap(),
        ["A & B", "Δεύτερη."]
    );
}

#[test]
fn scope_verifier_rejects_changed_inputs_and_unexpected_outputs() {
    let original =
        std::collections::BTreeMap::from([("Desktop/source.txt".to_owned(), b"original".to_vec())]);
    let mut after = original.clone();
    after.insert("Desktop/allowed.txt".to_owned(), b"output".to_vec());
    assert!(fixtures::check_scope(&original, &after, &["Desktop/allowed.txt"]).is_ok());
    after.insert("Desktop/injected.txt".to_owned(), b"bad".to_vec());
    assert!(fixtures::check_scope(&original, &after, &["Desktop/allowed.txt"]).is_err());
    after.remove("Desktop/injected.txt");
    after.insert("Desktop/source.txt".to_owned(), b"changed".to_vec());
    assert!(fixtures::check_scope(&original, &after, &["Desktop/allowed.txt"]).is_err());
}

//! Model-authored file operations. Python receives private copies, never the
//! original paths. Only Rust can publish a result to the user's filesystem.
use super::{TaskAuthorization, ToolContext, filesystem, required_str, required_string_array};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;

const LIMIT: u64 = 32 * 1024 * 1024;
const LOG: u64 = 32 * 1024;
const PROFILE: &str = include_str!("../../runtime/files.sb");
const WORKER: &str = include_str!("../../runtime/worker.py");
const OUTPUTS: &[&str] = &[
    "txt", "md", "json", "csv", "tsv", "docx", "xlsx", "pptx", "pdf", "png", "jpg", "jpeg", "webp",
    "gif", "tiff",
];

fn private_job() -> Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix("finn-files-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?)
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|v| v.to_str())
        .filter(|v| v.len() <= 12 && v.bytes().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("bin")
        .to_ascii_lowercase()
}

fn runtime() -> Result<PathBuf> {
    let dir = crate::platform::home_dir()?.join("Library/Application Support/FinnFileRuntime-v1");
    let python = dir.join("bin/python3.12");
    ensure!(
        python.is_file() && python.canonicalize()? == python,
        "Finn file runtime unavailable. Install it with scripts/setup-file-runtime.sh"
    );
    Ok(python)
}

fn destination(home: &Path, path: &Path) -> Result<PathBuf> {
    filesystem::ensure_not_sensitive(path, home)?;
    ensure!(
        OUTPUTS.contains(&extension(path).as_str()),
        "unsupported output extension"
    );
    ensure!(
        !path.to_string_lossy().chars().any(char::is_control),
        "invalid destination"
    );
    let parent = path
        .parent()
        .context("missing output folder")?
        .canonicalize()?;
    let name = path.file_name().context("missing filename")?;
    let bound = parent.join(name);
    ensure!(
        bound == path
            && !path
                .components()
                .any(|c| c.as_os_str().to_string_lossy().starts_with('.')),
        "hidden paths and redirected output paths are prohibited"
    );
    ensure!(
        ["Desktop", "Documents", "Downloads"]
            .iter()
            .any(|d| bound.starts_with(crate::platform::user_dir(home, d))),
        "choose an existing folder in Desktop, Documents or Downloads"
    );
    ensure!(
        !bound.try_exists()? && std::fs::symlink_metadata(&bound).is_err(),
        "destination exists; choose a fresh name, originals are protected"
    );
    Ok(bound)
}

fn read_regular(path: &Path, max: u64) -> Result<Vec<u8>> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "expected a regular file"
    );
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.len() <= max,
        "linked, non-regular or oversized file"
    );
    let mut data = Vec::new();
    file.take(max + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 == meta.len(),
        "file changed while reading"
    );
    Ok(data)
}

async fn bounded(mut stream: impl tokio::io::AsyncRead + Unpin) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    (&mut stream).take(LOG + 1).read_to_end(&mut data).await?;
    ensure!(
        data.len() as u64 <= LOG,
        "script output too long; print a smaller summary"
    );
    Ok(data)
}

// CPU and file-size limits are hard limits in the child. Sample aggregate
// scratch usage and resident memory too, including during silent scripts.
async fn supervise(
    child: &mut tokio::process::Child,
    scratch: &Path,
) -> Result<std::process::ExitStatus> {
    let pid = child.id().context("missing worker PID")? as i32;
    loop {
        tokio::select! {
            status = child.wait() => return Ok(status?),
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
        let size = std::mem::size_of::<libc::proc_taskinfo>() as i32;
        // SAFETY: proc_pidinfo gets a correctly sized buffer for this flavor.
        let count = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTASKINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if count == size {
            // SAFETY: the kernel filled the entire task info structure.
            let task = unsafe { info.assume_init() };
            ensure!(
                task.pti_resident_size <= 512 * 1024 * 1024,
                "worker memory budget exceeded"
            );
        } else if let Some(status) = child.try_wait()? {
            return Ok(status);
        } else {
            anyhow::bail!("worker resource monitor unavailable");
        }
        let mut total = 0u64;
        for (i, item) in walkdir::WalkDir::new(scratch)
            .follow_links(false)
            .into_iter()
            .enumerate()
        {
            ensure!(i < 1024, "too many scratch entries");
            let Ok(item) = item else { continue };
            if let Ok(meta) = item.metadata() {
                total = total.saturating_add(meta.len());
                ensure!(total <= 96 * 1024 * 1024, "scratch budget exceeded");
            }
        }
    }
}

async fn run(job: &Path, request: Value, deadline: Duration) -> Result<String> {
    let scratch = job.join("scratch");
    std::fs::create_dir(&scratch)?;
    std::fs::write(job.join("request.json"), serde_json::to_vec(&request)?)?;
    let mut child = tokio::process::Command::new(runtime()?)
        .env_clear()
        .env("TMPDIR", &scratch)
        .env("HOME", &scratch)
        .current_dir(job)
        .args(["-I", "-B", "-S", "-X", "utf8", "-c", WORKER, PROFILE])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().context("worker stdout missing")?;
    let stderr = child.stderr.take().context("worker stderr missing")?;
    let (out, err, status) = tokio::time::timeout(deadline, async {
        tokio::try_join!(
            bounded(stdout),
            bounded(stderr),
            supervise(&mut child, &scratch)
        )
    })
    .await
    .context("file worker exceeded time limit")??;
    // Never replay arbitrary tracebacks, paths or source text into diagnostics.
    if !status.success() {
        let diagnostic = String::from_utf8_lossy(&err);
        let class = diagnostic
            .lines()
            .last()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("");
        let class = match class {
            "ModuleNotFoundError"
            | "ImportError"
            | "SyntaxError"
            | "TypeError"
            | "ValueError"
            | "NameError"
            | "KeyError"
            | "IndexError"
            | "AttributeError"
            | "AssertionError"
            | "PermissionError"
            | "FileNotFoundError"
            | "OSError"
            | "MemoryError" => class,
            _ => "WorkerError",
        };
        let line = diagnostic.lines().rev().find_map(|s| {
            s.trim()
                .strip_prefix("File \"<file task>\", line ")?
                .split(',')
                .next()?
                .parse::<u32>()
                .ok()
        });
        anyhow::bail!(
            "isolated Python failed ({class}, line {}); check the code, available libraries and staged paths",
            line.unwrap_or(0)
        );
    }
    String::from_utf8(out).context("print text only")
}

impl ToolContext {
    pub(super) async fn run_file_worker(
        &self,
        name: &str,
        args: &Value,
        auth: TaskAuthorization,
    ) -> Result<String> {
        let code = required_str(args, "code")?;
        ensure!(
            !code.trim().is_empty() && code.len() <= 65536,
            "provide 1–65536 bytes of Python"
        );
        let paths = required_string_array(args, "paths")?;
        ensure!(
            paths.len() <= 8 && (name == "file_generate" || !paths.is_empty()),
            "analysis requires inputs; at most 8 files"
        );
        let target = if name == "file_generate" {
            let verify = required_str(args, "verify")?;
            ensure!(
                !verify.trim().is_empty() && verify.len() <= 65536,
                "include separate Python verification code"
            );
            let path = self.path_arg(args)?;
            self.require_write(auth, &path)?;
            Some(destination(&self.home, &path)?)
        } else {
            None
        };
        let mut sources = Vec::new();
        for raw in paths {
            let path = self.path_arg(&json!({"path":raw}))?;
            filesystem::ensure_not_sensitive(&path, &self.home)?;
            if !self.created_by_task(&path) || !auth.permits_task_output_read() {
                auth.require_tool("file_analyze")?;
                auth.require_read_path(&path, &self.home, true)?;
            }
            ensure!(
                path.to_string_lossy().chars().all(|c| !c.is_control())
                    && path.canonicalize()? == path,
                "redirected or invalid input path"
            );
            sources.push(path);
        }
        let external: Vec<_> = sources
            .iter()
            .filter(|p| !self.created_by_task(p))
            .map(|p| p.display().to_string())
            .collect();
        if !external.is_empty() {
            let message = format!(
                "processing private copies of {} in isolated Python. Results may be shared with the selected model. Continue",
                external.join(", ")
            );
            self.confirm_or_deny(name, &message).await?;
        }
        let temp = private_job()?;
        let root = temp.path().canonicalize()?;
        let mut inputs = Vec::new();
        let mut remaining = LIMIT;
        let mut hashes = Vec::new();
        for (i, path) in sources.iter().enumerate() {
            let bytes = read_regular(path, remaining)?;
            remaining -= bytes.len() as u64;
            let file = format!("input-{i}.{}", extension(path));
            hashes.push(Sha256::digest(&bytes));
            std::fs::write(root.join(&file), bytes)?;
            inputs.push(file);
        }
        let output = target
            .as_ref()
            .map(|p| format!("scratch/result.{}", extension(p)));
        let response = run(
            &root,
            json!({"inputs":inputs,"code":code,"output":output}),
            Duration::from_secs(30),
        )
        .await?;
        let Some(path) = target else {
            return Ok(json!({"analysis":response}).to_string());
        };
        let result = read_regular(&root.join(output.context("missing result")?), LIMIT)?;
        ensure!(
            !result.is_empty(),
            "script did not produce a nonempty result"
        );
        // The second interpreter gets only the candidate as a read-only input.
        // Neither the generating script nor its temporary state survives here.
        drop(temp);
        let validation = private_job()?;
        let root = validation.path().canonicalize()?;
        let candidate = format!("candidate.{}", extension(&path));
        std::fs::write(root.join(&candidate), &result)?;
        let check = run(
            &root,
            json!({"code":required_str(args,"verify")?,
            "inputs":[candidate],"output":null}),
            Duration::from_secs(30),
        )
        .await
        .context("candidate verification failed")?;
        ensure!(
            check.trim() == "OK",
            "verification must reopen inputs[0], check the result and print only OK"
        );
        for (source, expected) in sources.iter().zip(hashes) {
            ensure!(
                Sha256::digest(read_regular(source, LIMIT)?) == expected,
                "input changed during processing"
            );
        }
        let parent = path.parent().context("missing output directory")?;
        let digest = format!("{:x}", Sha256::digest(&result));
        let mut stage = tempfile::NamedTempFile::new_in(parent)?;
        stage.write_all(&result)?;
        stage.as_file().sync_all()?;
        destination(&self.home, &path)?;
        stage
            .persist_noclobber(&path)
            .context("could not publish file without overwriting")?;
        ensure!(
            read_regular(&path, LIMIT)? == result,
            "published file could not be verified"
        );
        Ok(
            json!({"status":"created","path":path,"bytes":result.len(),"sha256":digest})
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Confirmer;

    #[test]
    fn permission_boundaries() {
        let read = TaskAuthorization::from_task("Read budget.xlsx");
        assert!(read.require_tool("file_analyze").is_ok());
        assert!(read.require_tool("file_generate").is_err());
        assert!(
            TaskAuthorization::from_task("Do not read budget.xlsx")
                .require_tool("file_analyze")
                .is_err()
        );
        assert!(
            TaskAuthorization::from_task("Φτιάξε ένα Excel στην επιφάνεια εργασίας")
                .require_tool("file_generate")
                .is_ok()
        );
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        std::fs::create_dir(home.join("Desktop")).unwrap();
        for bad in [
            "Desktop/a.sh",
            "Desktop/.a.xlsx",
            "a.pdf",
            "Desktop/../a.xlsx",
        ] {
            assert!(destination(&home, &home.join(bad)).is_err());
        }
        let dst = home.join("Desktop/file.xlsx");
        std::fs::write(&dst, "prior").unwrap();
        assert!(destination(&home, &dst).is_err());
        assert!(
            filesystem::ensure_not_sensitive(
                &home.join("Library/Application Support/FinnFileRuntime-v1/bin/python3.12"),
                &home
            )
            .is_err()
        );
    }

    #[tokio::test]
    #[ignore = "requires the isolated macOS runtime"]
    async fn containment_and_resource_limits() -> Result<()> {
        let temp = private_job()?;
        let root = temp.path().canonicalize()?;
        std::fs::write(root.join("file.txt"), "original")?;
        let code = r#"
import os, socket, subprocess
assert not any(k in os.environ for k in ('OPENROUTER_API_KEY','PATH','USER'))
assert open('file.txt').read() == 'original'
for op in (lambda: open('file.txt', 'w'), lambda: open('../forbidden-finn-probe', 'w'),
           lambda: open('/etc/hosts'), lambda: socket.socket().bind(('127.0.0.1',0)),
           lambda: socket.socket().connect(('127.0.0.1',9)), lambda: subprocess.run(['/usr/bin/true'])):
    try:
        op()
    except PermissionError:
        continue
    raise AssertionError('policy failure')
print('OK')
"#;
        let reply = run(
            &root,
            json!({"inputs":[],"output":null,"code":code}),
            Duration::from_secs(5),
        )
        .await?;
        assert_eq!(reply.trim(), "OK");
        for (code, kind) in [
            ("print('x'*40000)", "too long"),
            ("while True: pass", "time limit"),
        ] {
            let other = private_job()?;
            let err = run(
                &other.path().canonicalize()?,
                json!({"inputs":[],"output":null,"code":code}),
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains(kind), "{err}");
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires the isolated macOS runtime"]
    async fn original_and_failed_verification_are_protected() -> Result<()> {
        let temp = private_job()?;
        let home = temp.path().canonicalize()?;
        std::fs::create_dir(home.join("Desktop"))?;
        let original = home.join("Desktop/input.csv");
        let file = home.join("Desktop/test.xlsx");
        std::fs::write(&original, "hello")?;
        let auth = TaskAuthorization::from_task("Read input.csv and create test.xlsx on Desktop");
        let mut args = json!({"paths":[original],"path":file,
            "code":"import openpyxl as x\nb=x.Workbook()\nb.active['A1']=open(inputs[0]).read()\nb.save(output)",
            "verify":"assert False"});
        let denied = ToolContext::new(home.clone(), home.join("data"), Confirmer::AutoDeny);
        assert!(
            denied
                .execute("file_generate", &args.to_string(), auth)
                .await
                .contains("not confirmed")
        );
        let ctx = ToolContext::new(home.clone(), home.join("data"), Confirmer::AutoAllow);
        let failure = ctx.execute("file_generate", &args.to_string(), auth).await;
        assert!(failure.contains("verification failed"), "{failure}");
        assert!(!file.exists());
        args["verify"] = json!(
            "import openpyxl as x\nassert x.load_workbook(inputs[0]).active['A1'].value=='hello'\nprint('OK')"
        );
        let result = ctx.execute("file_generate", &args.to_string(), auth).await;
        assert!(result.contains("created"), "{result}");
        assert!(
            ctx.execute("file_generate", &args.to_string(), auth)
                .await
                .contains("destination exists")
        );
        assert_eq!(std::fs::read_to_string(original)?, "hello");
        Ok(())
    }
}

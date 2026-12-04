//! Start the standalone skill before loading any chat provider.
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

fn runner(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let bundled = dir.join("../Resources/play_translation/run.py");
    if bundled.is_file() {
        return Some(bundled);
    }
    // Cargo development binaries live inside the checkout's target tree.
    if let Some(target) = dir
        .ancestors()
        .find(|p| p.file_name().is_some_and(|s| s == "target"))
        && let Some(root) = target.parent()
    {
        let local = root.join("scripts/play_translation/run.py");
        if local.is_file() {
            return Some(local);
        }
    }
    let installed =
        PathBuf::from("/Applications/Finn.app/Contents/Resources/play_translation/run.py");
    installed.is_file().then_some(installed)
}

pub(crate) fn run(args: &[String]) -> Result<()> {
    if !cfg!(target_os = "macos") {
        bail!("The play translation skill currently ships with Finn for macOS.");
    }
    let script = runner(&std::env::current_exe()?).context(
        "Install the current Finn.app in /Applications to use its play translation skill.",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Replace the CLI process so its exit status and interrupt handling
        // are exactly those of the standalone workflow.
        let error = std::process::Command::new("/usr/bin/python3")
            .args(["-E", "-s", "-B", "-u"])
            .arg(script)
            .args(args)
            .exec();
        Err(error).context("Could not start Python 3 for play translation")
    }
    #[cfg(not(unix))]
    {
        let _ = (args, script);
        bail!("The play translation skill requires macOS.")
    }
}

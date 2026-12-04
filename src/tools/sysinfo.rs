//! Read-only system information gathered through fixed operating-system APIs.
//! macOS and Linux use fixed system interfaces with hardcoded arguments;
//! Windows uses Win32 APIs directly. No command or path comes from model input.

#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::process::Stdio;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::Duration;

use anyhow::{Result, bail};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use tokio::process::Command;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use tokio::time::timeout;

#[cfg(any(target_os = "macos", target_os = "linux"))]
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);

/// Sections the model may request. `all` returns everything.
const SECTIONS: &[&str] = &["all", "os", "cpu", "memory", "disk"];

pub async fn report(section: &str) -> Result<String> {
    if !SECTIONS.contains(&section) {
        bail!(
            "unsupported section '{section}'; expected one of: {}",
            SECTIONS.join(", ")
        );
    }
    #[cfg(target_os = "macos")]
    return report_macos(section).await;
    #[cfg(target_os = "windows")]
    return Ok(report_windows(section));
    #[cfg(target_os = "linux")]
    return report_linux(section).await;
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    bail!("system_info is unavailable on this platform.");
}

#[cfg(target_os = "macos")]
async fn report_macos(section: &str) -> Result<String> {
    let want = |name: &str| section == "all" || section == name;
    let mut out = String::new();

    if want("os") {
        let product = run("/usr/bin/sw_vers", &["-productName"]).await;
        let version = run("/usr/bin/sw_vers", &["-productVersion"]).await;
        let build = run("/usr/bin/sw_vers", &["-buildVersion"]).await;
        let arch = run("/usr/bin/uname", &["-m"]).await;
        let uptime = run("/usr/bin/uptime", &[]).await;
        out.push_str("[os]\n");
        out.push_str(&format!("name: {product} {version} ({build})\n"));
        out.push_str(&format!("architecture: {arch}\n"));
        out.push_str(&format!("uptime: {uptime}\n\n"));
    }

    if want("cpu") {
        let brand = run("/usr/sbin/sysctl", &["-n", "machdep.cpu.brand_string"]).await;
        let physical = run("/usr/sbin/sysctl", &["-n", "hw.physicalcpu"]).await;
        let logical = run("/usr/sbin/sysctl", &["-n", "hw.logicalcpu"]).await;
        out.push_str("[cpu]\n");
        out.push_str(&format!("model: {brand}\n"));
        out.push_str(&format!("physical_cores: {physical}\n"));
        out.push_str(&format!("logical_cores: {logical}\n\n"));
    }

    if want("memory") {
        let bytes_text = run("/usr/sbin/sysctl", &["-n", "hw.memsize"]).await;
        out.push_str("[memory]\n");
        match bytes_text.trim().parse::<u64>() {
            Ok(bytes) => out.push_str(&format!(
                "total: {} ({bytes} bytes)\n\n",
                human_bytes(bytes)
            )),
            Err(_) => out.push_str(&format!("total_raw: {bytes_text}\n\n")),
        }
    }

    if want("disk") {
        // `df -k /` reports the root APFS container in 1024-byte blocks.
        // Parsing the fixed columns avoids relying on locale-specific human
        // formatting.
        let df = run("/bin/df", &["-k", "/"]).await;
        out.push_str("[disk]\n");
        out.push_str(&format!("{}\n", format_disk(&df)));
    }

    Ok(out.trim_end().to_owned())
}

#[cfg(target_os = "linux")]
async fn report_linux(section: &str) -> Result<String> {
    let want = |name: &str| section == "all" || section == name;
    let mut out = String::new();

    if want("os") {
        let release = tokio::fs::read_to_string("/etc/os-release")
            .await
            .unwrap_or_default();
        let product = release
            .lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .unwrap_or("Linux")
            .trim_matches('"');
        let kernel = run("/usr/bin/uname", &["-r"]).await;
        let uptime = run("/usr/bin/uptime", &[]).await;
        out.push_str(&format!(
            "[os]\nname: {product}\nkernel: {kernel}\narchitecture: {}\nuptime: {uptime}\n\n",
            std::env::consts::ARCH
        ));
    }
    if want("cpu") {
        let cpu = tokio::fs::read_to_string("/proc/cpuinfo").await?;
        let model = cpu
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| matches!(key.trim(), "model name" | "Hardware"))
            .map(|(_, value)| value.trim())
            .unwrap_or(std::env::consts::ARCH);
        let logical = cpu
            .lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(key, _)| key.trim() == "processor")
            .count();
        out.push_str(&format!(
            "[cpu]\nmodel: {model}\nlogical_cores: {logical}\n\n"
        ));
    }
    if want("memory") {
        let memory = tokio::fs::read_to_string("/proc/meminfo").await?;
        out.push_str("[memory]\n");
        for (field, label) in [("MemTotal", "total"), ("MemAvailable", "available")] {
            if let Some(bytes) = memory_bytes(&memory, field) {
                out.push_str(&format!(
                    "{label}: {} ({bytes} bytes)\n",
                    human_bytes(bytes)
                ));
            }
        }
        out.push('\n');
    }
    if want("disk") {
        let df = run("/bin/df", &["-Pk", "/"]).await;
        out.push_str(&format!("[disk]\n{}\n", format_disk_for(&df, false)));
    }
    Ok(out.trim_end().to_owned())
}

#[cfg(any(test, target_os = "linux"))]
fn memory_bytes(text: &str, field: &str) -> Option<u64> {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| *key == field)?
        .1
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

#[cfg(any(test, target_os = "windows"))]
#[derive(Debug, Default)]
struct WindowsSnapshot {
    version: Option<(u32, u32, u32)>,
    architecture: Option<String>,
    uptime_millis: Option<u64>,
    cpu_model: Option<String>,
    physical_cores: Option<usize>,
    logical_cores: Option<u32>,
    memory: Option<(u64, u64)>,
    disk: Option<(String, u64, u64, u64)>,
}

#[cfg(target_os = "windows")]
fn report_windows(section: &str) -> String {
    format_windows_report(section, &windows_snapshot())
}

#[cfg(any(test, target_os = "windows"))]
fn format_windows_report(section: &str, snapshot: &WindowsSnapshot) -> String {
    let want = |name: &str| section == "all" || section == name;
    let mut out = String::new();
    if want("os") {
        out.push_str("[os]\nname: Windows\n");
        if let Some((major, minor, build)) = snapshot.version {
            out.push_str(&format!("version: {major}.{minor}\nbuild: {build}\n"));
        } else {
            out.push_str("version: unavailable\nbuild: unavailable\n");
        }
        out.push_str(&format!(
            "architecture: {}\nuptime: {}\n\n",
            snapshot.architecture.as_deref().unwrap_or("unavailable"),
            snapshot
                .uptime_millis
                .map(format_uptime)
                .unwrap_or_else(|| "unavailable".to_owned())
        ));
    }
    if want("cpu") {
        out.push_str(&format!(
            "[cpu]\nmodel: {}\nphysical_cores: {}\nlogical_cores: {}\n\n",
            snapshot.cpu_model.as_deref().unwrap_or("unavailable"),
            snapshot
                .physical_cores
                .map_or_else(|| "unavailable".to_owned(), |value| value.to_string()),
            snapshot
                .logical_cores
                .map_or_else(|| "unavailable".to_owned(), |value| value.to_string())
        ));
    }
    if want("memory") {
        out.push_str("[memory]\n");
        if let Some((total, available)) = snapshot.memory {
            out.push_str(&format!(
                "total: {} ({total} bytes)\navailable: {} ({available} bytes)\n\n",
                human_bytes(total),
                human_bytes(available)
            ));
        } else {
            out.push_str("total: unavailable\navailable: unavailable\n\n");
        }
    }
    if want("disk") {
        out.push_str("[disk]\n");
        if let Some((volume, total, free, available)) = &snapshot.disk {
            let used = total.saturating_sub(*free);
            let capacity = if *total == 0 {
                0
            } else {
                ((u128::from(used) * 100).div_ceil(u128::from(*total))) as u64
            };
            out.push_str(&format!(
                "volume: {volume}\ntotal: {}\nused: {}\navailable: {}\ncapacity: {capacity}%\n",
                human_bytes(*total),
                human_bytes(used),
                human_bytes(*available)
            ));
        } else {
            out.push_str("volume: unavailable\n");
        }
    }
    out.trim_end().to_owned()
}

#[cfg(any(test, target_os = "windows"))]
fn format_uptime(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    let seconds = seconds % 60;
    format!("{days}d {hours}h {minutes}m {seconds}s")
}

#[cfg(target_os = "windows")]
fn windows_snapshot() -> WindowsSnapshot {
    let (architecture, logical_cores) = windows_cpu_layout();
    WindowsSnapshot {
        version: windows_version(),
        architecture,
        uptime_millis: Some(unsafe {
            windows_sys::Win32::System::SystemInformation::GetTickCount64()
        }),
        cpu_model: windows_cpu_model(),
        physical_cores: windows_physical_core_count(),
        logical_cores,
        memory: windows_memory(),
        disk: windows_disk(),
    }
}

#[cfg(target_os = "windows")]
fn windows_version() -> Option<(u32, u32, u32)> {
    use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
    use windows_sys::Win32::System::SystemInformation::OSVERSIONINFOW;

    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: u32::try_from(std::mem::size_of::<OSVERSIONINFOW>()).ok()?,
        ..OSVERSIONINFOW::default()
    };
    let status = unsafe { RtlGetVersion(&mut version) };
    (status >= 0).then_some((
        version.dwMajorVersion,
        version.dwMinorVersion,
        version.dwBuildNumber,
    ))
}

#[cfg(target_os = "windows")]
fn windows_cpu_layout() -> (Option<String>, Option<u32>) {
    use windows_sys::Win32::System::SystemInformation::{GetNativeSystemInfo, SYSTEM_INFO};

    let mut information = SYSTEM_INFO::default();
    unsafe {
        GetNativeSystemInfo(&mut information);
    }
    let architecture = unsafe { information.Anonymous.Anonymous.wProcessorArchitecture };
    let architecture = match architecture {
        0 => "x86",
        9 => "x86_64",
        12 => "arm64",
        _ => "unknown",
    };
    (
        Some(architecture.to_owned()),
        (information.dwNumberOfProcessors > 0).then_some(information.dwNumberOfProcessors),
    )
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn windows_cpu_model() -> Option<String> {
    use std::arch::x86_64::__cpuid;

    let maximum = __cpuid(0x8000_0000).eax;
    if maximum < 0x8000_0004 {
        return None;
    }
    let mut bytes = Vec::with_capacity(48);
    for leaf in 0x8000_0002..=0x8000_0004 {
        let registers = __cpuid(leaf);
        for value in [registers.eax, registers.ebx, registers.ecx, registers.edx] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    let model = String::from_utf8_lossy(&bytes)
        .trim_matches(['\0', ' '])
        .to_owned();
    (!model.is_empty()).then_some(model)
}

#[cfg(all(target_os = "windows", not(target_arch = "x86_64")))]
fn windows_cpu_model() -> Option<String> {
    None
}

#[cfg(target_os = "windows")]
fn windows_physical_core_count() -> Option<usize> {
    use windows_sys::Win32::System::SystemInformation::{
        GetLogicalProcessorInformation, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
    };

    let entry_size = std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
    let mut byte_count = 0_u32;
    unsafe {
        GetLogicalProcessorInformation(std::ptr::null_mut(), &mut byte_count);
    }
    let byte_count = usize::try_from(byte_count).ok()?;
    if byte_count == 0 || byte_count > 16 * 1024 * 1024 || byte_count % entry_size != 0 {
        return None;
    }
    let mut entries =
        vec![SYSTEM_LOGICAL_PROCESSOR_INFORMATION::default(); byte_count / entry_size];
    let mut returned_bytes = u32::try_from(byte_count).ok()?;
    let succeeded =
        unsafe { GetLogicalProcessorInformation(entries.as_mut_ptr(), &mut returned_bytes) } != 0;
    let returned_bytes = usize::try_from(returned_bytes).ok()?;
    if !succeeded || returned_bytes > byte_count || returned_bytes % entry_size != 0 {
        return None;
    }
    entries.truncate(returned_bytes / entry_size);
    let cores = entries
        .iter()
        .filter(|entry| entry.Relationship == RelationProcessorCore)
        .count();
    (cores > 0).then_some(cores)
}

#[cfg(target_os = "windows")]
fn windows_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut memory = MEMORYSTATUSEX {
        dwLength: u32::try_from(std::mem::size_of::<MEMORYSTATUSEX>()).ok()?,
        ..MEMORYSTATUSEX::default()
    };
    (unsafe { GlobalMemoryStatusEx(&mut memory) } != 0)
        .then_some((memory.ullTotalPhys, memory.ullAvailPhys))
}

#[cfg(target_os = "windows")]
fn windows_disk() -> Option<(String, u64, u64, u64)> {
    use std::iter;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let home = crate::platform::home_dir().ok()?;
    let volume = home.ancestors().last()?.to_path_buf();
    let wide = volume
        .as_os_str()
        .encode_wide()
        .chain(iter::once(0))
        .collect::<Vec<_>>();
    let mut available = 0_u64;
    let mut total = 0_u64;
    let mut total_free = 0_u64;
    let succeeded =
        unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut total_free) }
            != 0;
    succeeded.then_some((
        volume.display().to_string(),
        total,
        total_free,
        available.min(total_free),
    ))
}

#[cfg(any(test, target_os = "macos"))]
fn format_disk(df_output: &str) -> String {
    format_disk_for(df_output, true)
}

#[cfg(any(test, target_os = "macos", target_os = "linux"))]
fn format_disk_for(df_output: &str, apfs: bool) -> String {
    let Some(data) = df_output.lines().nth(1) else {
        return format!("raw: {df_output}");
    };
    let fields: Vec<&str> = data.split_whitespace().collect();
    // filesystem, 1024-blocks, used, available, capacity, ... mounted-on
    if fields.len() >= 5 {
        let kib = |value: &str| {
            value
                .parse::<u64>()
                .ok()
                .and_then(|blocks| blocks.checked_mul(1024))
        };
        let total = kib(fields[1]);
        let available = kib(fields[3]);
        let mut lines = Vec::new();
        if let Some(total) = total {
            lines.push(format!("volume: / total: {}", human_bytes(total)));
        }
        // On macOS, `/` is a sealed APFS system volume. Its `df` Used column
        // only describes that volume (mostly the OS), while total and
        // available reflect the shared APFS container. Derive occupied space
        // from the container-wide values so Data, VM, snapshots, and the
        // other volumes are included.
        let used = if apfs {
            total
                .zip(available)
                .map(|(total, available)| total.saturating_sub(available))
        } else {
            kib(fields[2])
        };
        if let Some(used) = used {
            lines.push(format!("used: {}", human_bytes(used)));
        }
        if let Some(available) = available {
            lines.push(format!("available: {}", human_bytes(available)));
        }
        if !apfs {
            lines.push(format!("capacity: {}", fields[4]));
        } else if let (Some(used), Some(total)) = (used, total) {
            let percent = if total == 0 {
                0
            } else {
                ((u128::from(used) * 100).div_ceil(u128::from(total))) as u64
            };
            lines.push(format!("capacity: {percent}%"));
        } else {
            lines.push(format!("capacity: {}", fields[4]));
        }
        return lines.join("\n");
    }
    format!("raw: {df_output}")
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn run(program: &str, args: &[&str]) -> String {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = match timeout(COMMAND_TIMEOUT, command.output()).await {
        Ok(Ok(output)) if output.status.success() => output,
        _ => return "unavailable".to_owned(),
    };
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() {
        "unavailable".to_owned()
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_human_readable_bytes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1024), "1.0 KB");
        assert_eq!(human_bytes(17_179_869_184), "16.0 GB");
    }

    #[test]
    fn parses_df_columns() {
        let df = "Filesystem 1024-blocks      Used Available Capacity  iused ifree %iused  Mounted on\n/dev/disk3s1s1 971350180 20000000 900000000    3%    500 4000000    0%   /";
        let formatted = format_disk(df);
        assert!(formatted.contains("volume: / total: 926.4 GB"));
        assert!(formatted.contains("used: 68.0 GB"));
        assert!(formatted.contains("available: 858.3 GB"));
        assert!(formatted.contains("capacity: 8%"));
    }

    #[test]
    fn derives_apfs_container_usage_instead_of_root_volume_usage() {
        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk3s5s1 239362496 12150368 77294952 14% /";
        let formatted = format_disk(df);

        assert!(formatted.contains("used: 154.6 GB"));
        assert!(formatted.contains("capacity: 68%"));
        assert!(!formatted.contains("used: 11.6 GB"));
    }

    #[test]
    fn falls_back_when_df_is_unexpected() {
        assert!(format_disk("garbage").contains("raw:"));
    }

    #[test]
    fn linux_disk_uses_reported_used_blocks() {
        let report = format_disk_for(
            "Filesystem 1024-blocks Used Available Capacity Mounted\n/dev/sda 1000 200 750 22% /",
            false,
        );
        assert!(report.contains("used: 200.0 KB"));
        assert!(report.contains("capacity: 22%"));
        assert_eq!(
            memory_bytes("MemTotal: 1024 kB\nMemAvailable: 512 kB", "MemTotal"),
            Some(1_048_576)
        );
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn gathers_linux_system_report() {
        let report = report("all").await.unwrap();
        for section in ["[os]", "kernel:", "[cpu]", "[memory]", "[disk]"] {
            assert!(report.contains(section), "{report}");
        }
    }

    #[test]
    fn formats_bounded_windows_snapshot_sections() {
        let snapshot = WindowsSnapshot {
            version: Some((10, 0, 26_100)),
            architecture: Some("x86_64".to_owned()),
            uptime_millis: Some(93_784_000),
            cpu_model: Some("Example CPU".to_owned()),
            physical_cores: Some(8),
            logical_cores: Some(16),
            memory: Some((16 * 1024_u64.pow(3), 6 * 1024_u64.pow(3))),
            disk: Some((
                r"C:\".to_owned(),
                512 * 1024_u64.pow(3),
                128 * 1024_u64.pow(3),
                120 * 1024_u64.pow(3),
            )),
        };
        let report = format_windows_report("all", &snapshot);
        assert!(report.contains("name: Windows"));
        assert!(report.contains("version: 10.0"));
        assert!(report.contains("build: 26100"));
        assert!(report.contains("uptime: 1d 2h 3m 4s"));
        assert!(report.contains("model: Example CPU"));
        assert!(report.contains("physical_cores: 8"));
        assert!(report.contains("logical_cores: 16"));
        assert!(report.contains("total: 16.0 GB"));
        assert!(report.contains("volume: C:\\"));
        assert!(report.contains("used: 384.0 GB"));
        assert!(report.contains("available: 120.0 GB"));
        assert!(report.contains("capacity: 75%"));

        let cpu = format_windows_report("cpu", &snapshot);
        assert!(cpu.starts_with("[cpu]"));
        assert!(!cpu.contains("[os]"));
        assert!(!cpu.contains("[memory]"));
    }

    #[test]
    fn windows_snapshot_formats_unavailable_api_results_explicitly() {
        let report = format_windows_report("all", &WindowsSnapshot::default());
        assert!(report.contains("version: unavailable"));
        assert!(report.contains("physical_cores: unavailable"));
        assert!(report.contains("total: unavailable"));
        assert!(report.contains("volume: unavailable"));
    }

    #[tokio::test]
    async fn rejects_unknown_section() {
        assert!(report("network").await.is_err());
    }

    #[tokio::test]
    #[cfg(target_os = "macos")]
    async fn gathers_a_report_on_macos() {
        let report = report("all").await.unwrap();
        assert!(report.contains("[os]"));
        assert!(report.contains("[cpu]"));
        assert!(report.contains("[memory]"));
        assert!(report.contains("[disk]"));
    }

    #[tokio::test]
    #[cfg(target_os = "windows")]
    async fn gathers_a_report_on_windows_without_command_execution() {
        let report = report("all").await.unwrap();
        assert!(report.contains("name: Windows"));
        assert!(report.contains("[cpu]"));
        assert!(report.contains("[memory]"));
        assert!(report.contains("[disk]"));
    }
}

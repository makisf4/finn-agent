use serde::Serialize;
use zeroize::Zeroize;

const TARGET_NAME: &str = "org.finnagent.desktop/OpenRouter";
#[cfg(not(any(windows, target_os = "linux")))]
const UNSUPPORTED: &str = "Windows Credential Manager is unavailable on this operating system.";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialStatus {
    pub has_saved_key: bool,
}

pub fn status() -> Result<CredentialStatus, String> {
    platform::contains(TARGET_NAME).map(|has_saved_key| CredentialStatus { has_saved_key })
}

pub fn save(mut key: String) -> Result<CredentialStatus, String> {
    let mut normalized = normalize(&mut key)?;
    let result = platform::write(TARGET_NAME, normalized.as_bytes()).map(|()| CredentialStatus {
        has_saved_key: true,
    });
    normalized.zeroize();
    result
}

pub(crate) fn normalize(key: &mut String) -> Result<String, String> {
    let normalized = key.trim().to_owned();
    key.zeroize();
    if normalized.is_empty()
        || normalized.len() > platform::MAX_SECRET_BYTES
        || normalized.chars().any(char::is_control)
    {
        let mut normalized = normalized;
        normalized.zeroize();
        return Err("Enter a valid OpenRouter API key.".to_owned());
    }
    Ok(normalized)
}

pub fn delete() -> Result<CredentialStatus, String> {
    platform::delete(TARGET_NAME)?;
    Ok(CredentialStatus {
        has_saved_key: false,
    })
}

/// This stays private to the Rust backend so a saved key is never returned to JavaScript.
pub(crate) fn load() -> Result<String, String> {
    let bytes = platform::read(TARGET_NAME)?
        .ok_or_else(|| "Save an OpenRouter API key in Settings first.".to_owned())?;
    match String::from_utf8(bytes) {
        Ok(key) => Ok(key),
        Err(error) => {
            let mut bytes = error.into_bytes();
            bytes.zeroize();
            Err("The saved OpenRouter credential is invalid. Save it again.".to_owned())
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::{
        ffi::c_void,
        ptr,
        sync::atomic::{Ordering, compiler_fence},
    };

    use windows::{
        Win32::{
            Foundation::ERROR_NOT_FOUND,
            Security::Credentials::{
                CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
                CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
            },
        },
        core::{HRESULT, PCWSTR, PWSTR},
    };

    pub const MAX_SECRET_BYTES: usize = CRED_MAX_CREDENTIAL_BLOB_SIZE as usize;

    struct CredentialPointer(*mut CREDENTIALW);

    impl Drop for CredentialPointer {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: CredReadW returned a valid CREDENTIALW allocation. Only a non-null blob
                // within Credential Manager's documented size bound is written, then the original
                // allocation is released exactly once with CredFree.
                unsafe {
                    let credential = &mut *self.0;
                    let size = credential.CredentialBlobSize as usize;
                    if !credential.CredentialBlob.is_null() && size <= MAX_SECRET_BYTES {
                        secure_zero(credential.CredentialBlob, size);
                    }
                    CredFree(self.0.cast::<c_void>());
                }
            }
        }
    }

    unsafe fn secure_zero(pointer: *mut u8, length: usize) {
        for offset in 0..length {
            // SAFETY: the caller guarantees `pointer` references `length` writable bytes. Volatile
            // writes prevent the compiler from removing the credential wipe as a dead store.
            unsafe { ptr::write_volatile(pointer.add(offset), 0) };
        }
        compiler_fence(Ordering::SeqCst);
    }

    pub fn contains(target: &str) -> Result<bool, String> {
        read_pointer(target)
            .map(|credential| credential.is_some())
            .map_err(|_| "Cannot access Windows Credential Manager.".to_owned())
    }

    pub fn read(target: &str) -> Result<Option<Vec<u8>>, String> {
        let credential = read_pointer(target)
            .map_err(|_| "Cannot read the saved OpenRouter credential.".to_owned())?;
        let Some(credential) = credential else {
            return Ok(None);
        };
        // SAFETY: the pointer remains owned by `credential` for this entire copy and Windows
        // guarantees CredentialBlob has CredentialBlobSize readable bytes.
        let record = unsafe { &*credential.0 };
        if record.CredentialBlobSize == 0 {
            return Ok(Some(Vec::new()));
        }
        if record.CredentialBlob.is_null() || record.CredentialBlobSize as usize > MAX_SECRET_BYTES
        {
            return Err("The saved OpenRouter credential is invalid. Save it again.".to_owned());
        }
        // SAFETY: size and non-null pointer were checked above.
        Ok(Some(unsafe {
            std::slice::from_raw_parts(record.CredentialBlob, record.CredentialBlobSize as usize)
                .to_vec()
        }))
    }

    pub fn write(target: &str, secret: &[u8]) -> Result<(), String> {
        if secret.is_empty() || secret.len() > MAX_SECRET_BYTES {
            return Err("Enter a valid OpenRouter API key.".to_owned());
        }

        let mut target = wide(target);
        let mut username = wide("Finn");
        let mut blob = secret.to_vec();
        let record = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR::from_raw(target.as_mut_ptr()),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: PWSTR::from_raw(username.as_mut_ptr()),
            ..Default::default()
        };

        // SAFETY: all pointers in `record` remain valid for the duration of CredWriteW, which
        // copies the supplied credential data before returning.
        let result = unsafe { CredWriteW(&record, 0) }.map_err(|_| {
            "Cannot save the OpenRouter key in Windows Credential Manager.".to_owned()
        });
        use zeroize::Zeroize;
        blob.zeroize();
        result
    }

    pub fn delete(target: &str) -> Result<(), String> {
        let target = wide(target);
        // SAFETY: target is a valid, NUL-terminated UTF-16 string for the duration of the call.
        match unsafe { CredDeleteW(PCWSTR::from_raw(target.as_ptr()), CRED_TYPE_GENERIC, None) } {
            Ok(()) => Ok(()),
            Err(error) if is_not_found(&error) => Ok(()),
            Err(_) => {
                Err("Cannot delete the OpenRouter key from Windows Credential Manager.".to_owned())
            }
        }
    }

    fn read_pointer(target: &str) -> windows::core::Result<Option<CredentialPointer>> {
        let target = wide(target);
        let mut pointer = ptr::null_mut();
        // SAFETY: target is NUL-terminated and `pointer` is a valid out parameter. A successful
        // allocation is wrapped immediately so CredFree always releases it.
        match unsafe {
            CredReadW(
                PCWSTR::from_raw(target.as_ptr()),
                CRED_TYPE_GENERIC,
                None,
                &mut pointer,
            )
        } {
            Ok(()) => Ok(Some(CredentialPointer(pointer))),
            Err(error) if is_not_found(&error) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn is_not_found(error: &windows::core::Error) -> bool {
        error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0)
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::{SystemTime, UNIX_EPOCH};

        struct DeleteOnDrop(String);

        impl Drop for DeleteOnDrop {
            fn drop(&mut self) {
                let _ = delete(&self.0);
            }
        }

        #[test]
        fn credential_manager_roundtrip_uses_a_unique_synthetic_target() {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let target = format!("org.finnagent.desktop/test/{}/{nonce}", std::process::id());
            let _cleanup = DeleteOnDrop(target.clone());

            assert!(!contains(&target).unwrap());
            write(&target, b"synthetic-first").unwrap();
            assert_eq!(read(&target).unwrap().unwrap(), b"synthetic-first");
            write(&target, b"synthetic-updated").unwrap();
            assert_eq!(read(&target).unwrap().unwrap(), b"synthetic-updated");
            delete(&target).unwrap();
            assert!(!contains(&target).unwrap());
        }

        #[test]
        fn secure_zero_overwrites_the_entire_validated_blob() {
            let mut secret = b"synthetic-secret".to_vec();
            // SAFETY: `secret` owns exactly `secret.len()` writable initialized bytes.
            unsafe { secure_zero(secret.as_mut_ptr(), secret.len()) };
            assert!(secret.iter().all(|byte| *byte == 0));
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::io::{Read, Write};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    use zeroize::Zeroize;

    const SECRET_TOOL: &str = "/usr/bin/secret-tool";
    const APPLICATION: &str = "org.finnagent.desktop";
    const SERVICE: &str = "OpenRouter";
    const SECRET_TOOL_TIMEOUT: Duration = Duration::from_secs(10);
    const POLL_INTERVAL: Duration = Duration::from_millis(20);
    const MAX_DIAGNOSTIC_BYTES: usize = 8 * 1024;
    pub const MAX_SECRET_BYTES: usize = 2560;

    #[derive(Debug)]
    struct CommandOutput {
        status: ExitStatus,
        stdout: Vec<u8>,
    }

    pub fn contains(target: &str) -> Result<bool, String> {
        let mut value = read(target)?;
        let present = value.is_some();
        if let Some(secret) = &mut value {
            secret.zeroize();
        }
        Ok(present)
    }

    pub fn read(target: &str) -> Result<Option<Vec<u8>>, String> {
        let child = command()
            .args([
                "lookup",
                "application",
                APPLICATION,
                "service",
                SERVICE,
                "target",
                target,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| {
                "Cannot read the saved OpenRouter credential from Linux Secret Service.".to_owned()
            })?;
        let mut output = wait_with_timeout(child)?;
        if !output.status.success() {
            output.stdout.zeroize();
            if output.status.code() == Some(1) {
                return Ok(None);
            }
            return Err(
                "Cannot read the saved OpenRouter credential from Linux Secret Service.".to_owned(),
            );
        }
        while output
            .stdout
            .last()
            .is_some_and(|byte| matches!(*byte, b'\n' | b'\r'))
        {
            output.stdout.pop();
        }
        if output.stdout.is_empty() || output.stdout.len() > MAX_SECRET_BYTES {
            output.stdout.zeroize();
            return Err("The saved OpenRouter credential is invalid. Save it again.".to_owned());
        }
        Ok(Some(output.stdout))
    }

    pub fn write(target: &str, secret: &[u8]) -> Result<(), String> {
        if secret.is_empty() || secret.len() > MAX_SECRET_BYTES {
            return Err("Enter a valid OpenRouter API key.".to_owned());
        }
        let mut child = command()
            .args([
                "store",
                "--label=Finn OpenRouter API key",
                "application",
                APPLICATION,
                "service",
                SERVICE,
                "target",
                target,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "Cannot open Linux Secret Service.".to_owned())?;
        let write_result = child
            .stdin
            .take()
            .ok_or_else(|| "Cannot open Linux Secret Service input.".to_owned())?
            .write_all(secret);
        if write_result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Cannot send the OpenRouter key to Linux Secret Service.".to_owned());
        }
        let output = wait_with_timeout(child)?;
        if output.status.success() {
            Ok(())
        } else {
            Err("Cannot save the OpenRouter key in Linux Secret Service.".to_owned())
        }
    }

    pub fn delete(target: &str) -> Result<(), String> {
        let child = command()
            .args([
                "clear",
                "application",
                APPLICATION,
                "service",
                SERVICE,
                "target",
                target,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| "Cannot open Linux Secret Service.".to_owned())?;
        let output = wait_with_timeout(child)?;
        if output.status.success() || output.status.code() == Some(1) {
            Ok(())
        } else {
            Err("Cannot delete the OpenRouter key from Linux Secret Service.".to_owned())
        }
    }

    fn command() -> Command {
        Command::new(SECRET_TOOL)
    }

    fn wait_with_timeout(mut child: Child) -> Result<CommandOutput, String> {
        wait_with_deadline(&mut child, SECRET_TOOL_TIMEOUT)
    }

    fn wait_with_deadline(child: &mut Child, timeout: Duration) -> Result<CommandOutput, String> {
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdout_reader = thread::spawn(move || {
            stdout
                .map(|pipe| read_limited(pipe, MAX_SECRET_BYTES + 1))
                .transpose()
        });
        let stderr_reader = thread::spawn(move || {
            stderr
                .map(|pipe| read_limited(pipe, MAX_DIAGNOSTIC_BYTES))
                .transpose()
        });
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    discard_reader(stdout_reader);
                    discard_reader(stderr_reader);
                    return Err(
                        "Linux Secret Service did not respond in time. Unlock the keyring and try again."
                            .to_owned(),
                    );
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    discard_reader(stdout_reader);
                    discard_reader(stderr_reader);
                    return Err("Cannot wait for Linux Secret Service.".to_owned());
                }
            }
        };
        let mut stdout = match join_reader(stdout_reader) {
            Ok(stdout) => stdout,
            Err(error) => {
                discard_reader(stderr_reader);
                return Err(error);
            }
        };
        let mut stderr = match join_reader(stderr_reader) {
            Ok(stderr) => stderr,
            Err(error) => {
                stdout.zeroize();
                return Err(error);
            }
        };
        stderr.zeroize();
        Ok(CommandOutput { status, stdout })
    }

    fn join_reader(
        reader: thread::JoinHandle<std::io::Result<Option<Vec<u8>>>>,
    ) -> Result<Vec<u8>, String> {
        reader
            .join()
            .map_err(|_| "Linux Secret Service output reader stopped unexpectedly.".to_owned())?
            .map_err(|_| "Cannot read Linux Secret Service output.".to_owned())
            .map(Option::unwrap_or_default)
    }

    fn discard_reader(reader: thread::JoinHandle<std::io::Result<Option<Vec<u8>>>>) {
        if let Ok(Ok(Some(mut output))) = reader.join() {
            output.zeroize();
        }
    }

    fn read_limited(mut input: impl Read, limit: usize) -> std::io::Result<Vec<u8>> {
        let mut output = Vec::new();
        input
            .by_ref()
            .take(limit.saturating_add(1) as u64)
            .read_to_end(&mut output)?;
        Ok(output)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::process::Stdio;
        use std::time::{SystemTime, UNIX_EPOCH};

        #[test]
        fn credential_command_timeout_is_bounded() {
            let mut child = Command::new("/bin/sleep");
            child
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let started = Instant::now();
            let mut child = child.spawn().unwrap();
            let error = wait_with_deadline(&mut child, Duration::from_millis(50)).unwrap_err();
            assert!(error.contains("did not respond in time"));
            assert!(started.elapsed() < Duration::from_secs(2));
        }

        #[test]
        #[ignore = "writes one synthetic entry to the desktop Secret Service"]
        fn secret_service_roundtrip_uses_a_unique_synthetic_target() {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let target = format!("org.finnagent.desktop/test/{}/{nonce}", std::process::id());
            assert!(!contains(&target).unwrap());
            write(&target, b"synthetic-secret").unwrap();
            let mut value = read(&target).unwrap().unwrap();
            assert_eq!(value, b"synthetic-secret");
            value.zeroize();
            delete(&target).unwrap();
            assert!(!contains(&target).unwrap());
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
    pub const MAX_SECRET_BYTES: usize = 2560;

    pub fn contains(_: &str) -> Result<bool, String> {
        Err(super::UNSUPPORTED.to_owned())
    }

    pub fn read(_: &str) -> Result<Option<Vec<u8>>, String> {
        Err(super::UNSUPPORTED.to_owned())
    }

    pub fn write(_: &str, _: &[u8]) -> Result<(), String> {
        Err(super::UNSUPPORTED.to_owned())
    }

    pub fn delete(_: &str) -> Result<(), String> {
        Err(super::UNSUPPORTED.to_owned())
    }
}

#[cfg(all(test, not(any(windows, target_os = "linux"))))]
mod tests {
    use super::*;

    #[test]
    fn credentials_are_explicitly_unsupported_off_windows() {
        assert_eq!(status().unwrap_err(), UNSUPPORTED);
        assert_eq!(save("synthetic-key".to_owned()).unwrap_err(), UNSUPPORTED);
        assert_eq!(delete().unwrap_err(), UNSUPPORTED);
        assert_eq!(load().unwrap_err(), UNSUPPORTED);
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn status_serializes_without_credential_material() {
        let value = serde_json::to_value(CredentialStatus {
            has_saved_key: true,
        })
        .unwrap();
        assert_eq!(value, serde_json::json!({ "hasSavedKey": true }));
    }
}

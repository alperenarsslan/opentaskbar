use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Idle,
    Downloading,
    Verifying,
    AwaitingShutdown,
    Installing,
    VerifyingStartup,
    Completed,
    Failed,
    RollingBack,
    RolledBack,
}

impl Phase {
    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "Idle" => Self::Idle,
            "Downloading" => Self::Downloading,
            "Verifying" => Self::Verifying,
            "AwaitingShutdown" => Self::AwaitingShutdown,
            "Installing" => Self::Installing,
            "VerifyingStartup" => Self::VerifyingStartup,
            "Completed" => Self::Completed,
            "Failed" => Self::Failed,
            "RollingBack" => Self::RollingBack,
            "RolledBack" => Self::RolledBack,
            _ => return None,
        })
    }

    pub(super) fn terminal(self) -> bool {
        matches!(
            self,
            Self::Idle | Self::Completed | Self::Failed | Self::RolledBack
        )
    }

    fn name(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Downloading => "Downloading",
            Self::Verifying => "Verifying",
            Self::AwaitingShutdown => "AwaitingShutdown",
            Self::Installing => "Installing",
            Self::VerifyingStartup => "VerifyingStartup",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
            Self::RollingBack => "RollingBack",
            Self::RolledBack => "RolledBack",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Transaction {
    pub phase: Phase,
    pub id: String,
    pub current: String,
    pub target: String,
    pub result: String,
    pub error: String,
    pub backup_pid: u32,
    pub sha256: String,
    pub previous_sha256: String,
}

fn field<'a>(line: Option<&'a str>, name: &str) -> Option<&'a str> {
    line?.strip_prefix(name).filter(|value| !value.is_empty())
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn version(value: &str) -> bool {
    value.len() <= 80
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-+".contains(&byte))
}

fn parse(data: &str) -> Option<Transaction> {
    let mut lines = data.lines();
    let phase = Phase::parse(field(lines.next(), "phase=")?)?;
    let id = field(lines.next(), "id=")?;
    let current = field(lines.next(), "current=")?;
    let target = field(lines.next(), "target=")?;
    let result = field(lines.next(), "result=")?;
    let error = field(lines.next(), "error=")?;
    let backup_pid = field(lines.next(), "backup_pid=")?.parse::<u32>().ok()?;
    let sha256 = field(lines.next(), "sha256=")?;
    let previous_sha256 = field(lines.next(), "previous_sha256=")?;
    if lines.next().is_some()
        || !hex(id, 32)
        || !hex(sha256, 64)
        || !hex(previous_sha256, 64)
        || !version(current)
        || !version(target)
        || backup_pid == 0
        || !matches!(result, "pending" | "success" | "failure")
        || !matches!(
            error,
            "none"
                | "startup_failed"
                | "shutdown_failed"
                | "installation_failed"
                | "download_failed"
                | "verification_failed"
        )
    {
        return None;
    }
    Some(Transaction {
        phase,
        id: id.into(),
        current: current.into(),
        target: target.into(),
        result: result.into(),
        error: error.into(),
        backup_pid,
        sha256: sha256.into(),
        previous_sha256: previous_sha256.into(),
    })
}

pub(super) fn path(target: &Path) -> PathBuf {
    let mut path = target.as_os_str().to_os_string();
    path.push(".update-state");
    path.into()
}

pub(super) fn read(target: &Path) -> io::Result<Option<Transaction>> {
    let file = match std::fs::File::open(path(target)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut data = String::new();
    file.take(1025).read_to_string(&mut data)?;
    if data.len() > 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "update record exceeds size limit",
        ));
    }
    parse(&data)
        .map(Some)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid update record"))
}

/// Use the same exclusive, delete-on-close lock as the native updater.
pub(super) fn lock(target: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;
    let mut path = target.as_os_str().to_os_string();
    path.push(".update-lock");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(PathBuf::from(path))
}

pub(super) fn executable_digest(target: &Path) -> io::Result<String> {
    let file = std::fs::File::open(target)?;
    let mut input = file.take(128 * 1024 * 1024 + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        size += count as u64;
        if size > 128 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "executable exceeds size limit",
            ));
        }
        hash.update(&buffer[..count]);
    }
    Ok(hex_digest(&hash.finalize()))
}

pub(super) fn hex_digest(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    let hex = b"0123456789abcdef";
    for &byte in bytes {
        encoded.push(char::from(hex[usize::from(byte >> 4)]));
        encoded.push(char::from(hex[usize::from(byte & 15)]));
    }
    encoded
}

/// Publish a terminal record while holding the update lock.
pub(super) fn finish(
    target: &Path,
    record: &Transaction,
    phase: Phase,
    result: &str,
    error: &str,
) -> io::Result<()> {
    if !phase.terminal() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected terminal update phase",
        ));
    }
    let mut next = record.clone();
    next.phase = phase;
    next.result = result.into();
    next.error = error.into();
    persist(target, &next)
}

/// Atomically publish a record, including pre-installation phases.
pub(super) fn persist(target: &Path, record: &Transaction) -> io::Result<()> {
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let path = path(target);
    let data = format!(
        "phase={}\nid={}\ncurrent={}\ntarget={}\nresult={}\nerror={}\nbackup_pid={}\nsha256={}\nprevious_sha256={}\n",
        record.phase.name(),
        record.id,
        record.current,
        record.target,
        record.result,
        record.error,
        record.backup_pid,
        record.sha256,
        record.previous_sha256
    );
    let mut opened = None;
    for attempt in 0..8 {
        let mut temporary = path.as_os_str().to_os_string();
        temporary.push(format!(
            ".{}.{}.{}.tmp",
            record.id,
            std::process::id(),
            attempt
        ));
        let temporary = PathBuf::from(temporary);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => {
                opened = Some((temporary, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    let (temporary, mut file) = opened.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "update record temporary files are occupied",
        )
    })?;
    let written = file
        .write_all(data.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let outcome = written.and_then(|()| {
        let from: Vec<u16> = temporary.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: Both paths are NUL-terminated and remain live during the call.
        if unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    });
    if outcome.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(phase: &str) -> String {
        format!(
            "phase={phase}\nid=0123456789abcdef0123456789abcdef\ncurrent=1.0.0\ntarget=1.1.0\nresult=pending\nerror=none\nbackup_pid=42\nsha256={}\nprevious_sha256={}\n",
            "a".repeat(64),
            "b".repeat(64)
        )
    }

    #[test]
    fn recognizes_phases_and_rejects_corrupt_records() {
        assert!(
            !parse(&record("Installing"))
                .expect("valid record")
                .phase
                .terminal()
        );
        assert!(
            parse(&record("RolledBack"))
                .expect("valid record")
                .phase
                .terminal()
        );
        assert!(parse(&record("Unknown")).is_none());
        assert!(parse(&record("Installing").replace("backup_pid=42", "backup_pid=0")).is_none());
        assert!(parse(&record("Installing").replace("current=1.0.0", "current=../file")).is_none());
        assert!(parse(&record("Installing").replace("sha256=", "invalid=")).is_none());
        assert!(parse(&record("Installing").replace("previous_sha256=", "invalid=")).is_none());
    }

    #[test]
    fn record_publication_and_exclusive_lock() -> io::Result<()> {
        let directory = std::env::temp_dir().join(format!(
            "opentaskbar-transaction-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_nanos()
        ));
        std::fs::create_dir(&directory)?;
        let target = directory.join("app.exe");
        let record =
            parse(&record("Installing")).ok_or_else(|| io::Error::other("invalid fixture"))?;
        persist(&target, &record)?;
        assert!(std::fs::read(path(&target))?.starts_with(b"phase=Installing\n"));
        assert_eq!(read(&target)?, Some(record.clone()));
        let held = lock(&target)?;
        assert!(lock(&target).is_err());
        finish(
            &target,
            &record,
            Phase::RolledBack,
            "failure",
            "installation_failed",
        )?;
        assert_eq!(
            read(&target)?.map(|entry| entry.phase),
            Some(Phase::RolledBack)
        );
        drop(held);
        std::fs::remove_file(path(&target))?;
        std::fs::remove_dir(directory)
    }
}

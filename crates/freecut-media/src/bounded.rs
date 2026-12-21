//! Explicit output, lifetime and cancellation bounds for local media helpers.
use std::io::{Read, Take};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::{Error, Result, probe::hide_console};

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Message("Отменено".into()))
    } else {
        Ok(())
    }
}

pub(crate) fn capture(
    command: &mut Command,
    limit: usize,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    Ok(capture_logs(command, limit, timeout, cancel)?.0)
}

pub(crate) fn capture_logs(
    command: &mut Command,
    limit: usize,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<(Vec<u8>, Vec<u8>)> {
    check_cancel(cancel)?;
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    hide_console(command);
    let mut child = command.spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Parse("Нет stdout".into()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::Parse("Нет stderr".into()))?;
    let trim = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let stdout = scope.spawn(|| -> std::io::Result<Vec<u8>> {
            let mut out = Vec::new();
            stdout
                .by_ref()
                .take(limit as u64 + 1)
                .read_to_end(&mut out)?;
            if out.len() > limit {
                trim.store(true, Ordering::Release);
                // Keep draining until the owner kills the process to avoid waiting on a full pipe.
                std::io::copy(&mut stdout, &mut std::io::sink())?;
            }
            Ok(out)
        });
        let stderr = scope.spawn(|| -> std::io::Result<Vec<u8>> {
            let mut log = Vec::new();
            let mut bounded: Take<_> = stderr.by_ref().take(8192);
            bounded.read_to_end(&mut log)?;
            std::io::copy(&mut stderr, &mut std::io::sink())?;
            Ok(log)
        });
        let until = Instant::now() + timeout;
        let status = loop {
            let reason = if cancel.load(Ordering::Relaxed) {
                Some("Отменено")
            } else if trim.load(Ordering::Acquire) || Instant::now() >= until {
                Some("Превышен лимит времени или объёма анализа")
            } else {
                None
            };
            if let Some(reason) = reason {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Message(reason.into()));
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(Duration::from_millis(3)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.into());
                }
            }
        };
        let output = stdout
            .join()
            .map_err(|_| Error::Parse("Чтение stdout прервано".into()))??;
        let log = stderr.join().unwrap_or_else(|_| Ok(Vec::new()))?;
        if !status.success() || output.len() > limit {
            return Err(Error::Parse(format!(
                "{status}: {}",
                String::from_utf8_lossy(&log).trim()
            )));
        }
        Ok((output, log))
    })
}

use anyhow::{Context, Result, ensure};
use std::{
    os::unix::process::CommandExt,
    process::Command,
    thread,
    time::{Duration, Instant},
};

pub const PREVIEW: Duration = Duration::from_secs(60);

pub fn run_low_priority(cmd: &mut Command, limit: Duration) -> Result<()> {
    run_inner(cmd, limit, true)
}

/// Runs a short, low-priority command and returns its stdout. The command is killed after `limit`.
pub fn run_capture(cmd: &mut Command, limit: Duration) -> Result<Vec<u8>> {
    use std::{io::Read, process::Stdio};
    let program = cmd.get_program().to_owned();
    unsafe {
        cmd.pre_exec(|| {
            libc::setpriority(libc::PRIO_PROCESS, 0, 15);
            Ok(())
        });
    }
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .with_context(|| format!("Start {}", program.to_string_lossy()))?;
    let stdout = child.stdout.take().context("Capture command output")?;
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(4 << 20).read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            let out = reader.join().unwrap_or_default();
            ensure!(
                status.success(),
                "{} exited with {status}",
                program.to_string_lossy()
            );
            return Ok(out);
        }
        if deadline.saturating_duration_since(Instant::now()).is_zero() {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            child.wait()?;
            let _ = reader.join();
            anyhow::bail!(
                "{} timed out after {} seconds",
                program.to_string_lossy(),
                limit.as_secs()
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn run_inner(cmd: &mut Command, limit: Duration, low_priority: bool) -> Result<()> {
    let program = cmd.get_program().to_owned();
    if low_priority {
        unsafe {
            cmd.pre_exec(|| {
                libc::setpriority(libc::PRIO_PROCESS, 0, 15);
                Ok(())
            });
        }
    }
    let mut child = cmd
        .process_group(0)
        .spawn()
        .with_context(|| format!("Start {}", program.to_string_lossy()))?;
    let deadline = Instant::now() + limit;
    let mut poll = Duration::from_millis(25);
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "{} exited with {status}",
                program.to_string_lossy()
            );
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            // The child leads its own group. Stop its decoder processes before reaping it.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            child.wait()?;
            anyhow::bail!(
                "{} timed out after {} seconds",
                program.to_string_lossy(),
                limit.as_secs()
            );
        }
        thread::sleep(poll.min(remaining));
        poll = (poll * 2).min(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slow_tool_releases_worker() {
        let start = Instant::now();
        assert!(
            run_inner(
                Command::new("sleep").arg("10"),
                Duration::from_millis(50),
                false
            )
            .unwrap_err()
            .to_string()
            .contains("timed out")
        );
        assert!(start.elapsed() < Duration::from_secs(3));
        run_inner(&mut Command::new("true"), Duration::from_secs(1), false).unwrap();
    }

    #[test]
    fn capture_returns_stdout_and_times_out() {
        let out = run_capture(Command::new("echo").arg("hi"), Duration::from_secs(2)).unwrap();
        assert_eq!(out, b"hi\n");
        assert!(
            run_capture(Command::new("sleep").arg("10"), Duration::from_millis(50))
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
    }
}

use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Seek},
    os::unix::process::CommandExt,
    process::Command,
    thread,
    time::{Duration, Instant},
};

pub const PROBE: Duration = Duration::from_secs(120);
pub const PREVIEW: Duration = Duration::from_secs(60);
pub const SUBTITLES: Duration = Duration::from_secs(900);

pub fn run_low_priority(cmd: &mut Command, limit: Duration) -> Result<()> {
    run_inner(cmd, limit, true)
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

pub fn probe_low_priority(cmd: &mut Command) -> Result<serde_json::Value> {
    probe_with_limit_inner(cmd, PROBE, true)
}

pub fn probe_with_limit(cmd: &mut Command, limit: Duration) -> Result<serde_json::Value> {
    probe_with_limit_inner(cmd, limit, false)
}

fn probe_with_limit_inner(
    cmd: &mut Command,
    limit: Duration,
    low_priority: bool,
) -> Result<serde_json::Value> {
    let mut output = tempfile::tempfile()?;
    run_inner(cmd.stdout(output.try_clone()?), limit, low_priority)?;
    let size = output.metadata()?.len();
    ensure!(size <= 4 * 1024 * 1024, "FFprobe output exceeds 4 MiB");
    output.rewind()?;
    Ok(serde_json::from_reader(output.take(size))?)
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
        run_low_priority(&mut Command::new("true"), Duration::from_secs(1)).unwrap();
    }
}

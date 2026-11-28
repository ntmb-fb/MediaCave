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

pub fn run(cmd: &mut Command, limit: Duration) -> Result<()> {
    let program = cmd.get_program().to_owned();
    let mut child = cmd
        .process_group(0)
        .spawn()
        .with_context(|| format!("Start {}", program.to_string_lossy()))?;
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "{} exited with {status}",
                program.to_string_lossy()
            );
            return Ok(());
        }
        if Instant::now() >= deadline {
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
        thread::sleep(Duration::from_millis(25));
    }
}
pub fn probe(cmd: &mut Command) -> Result<serde_json::Value> {
    probe_with_limit(cmd, PROBE)
}

pub fn probe_with_limit(cmd: &mut Command, limit: Duration) -> Result<serde_json::Value> {
    let mut output = tempfile::tempfile()?;
    run(cmd.stdout(output.try_clone()?), limit)?;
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
            run(Command::new("sleep").arg("10"), Duration::from_millis(50))
                .unwrap_err()
                .to_string()
                .contains("timed out")
        );
        assert!(start.elapsed() < Duration::from_secs(3));
        run(&mut Command::new("true"), Duration::from_secs(1)).unwrap();
    }
}

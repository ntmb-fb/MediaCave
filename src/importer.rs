use anyhow::{Context, Result};
use axum::http::StatusCode;
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

pub fn resolve(root: &Path, relative: &Path) -> Result<PathBuf, StatusCode> {
    let root = root.canonicalize().map_err(|_| StatusCode::NOT_FOUND)?;
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|_| StatusCode::NOT_FOUND)?;
    if relative.is_absolute() || !path.starts_with(&root) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(path)
}

pub fn start(root: &Path, db: &Path, captions: &Path, manual: &str, kind: &str) -> Result<()> {
    anyhow::ensure!(
        root.is_dir(),
        "Media share is unavailable: {}",
        root.display()
    );
    std::fs::create_dir_all(captions)?;
    let mut cmd = Command::new("python3");
    cmd.args(["-I", "-u", "-c", include_str!("import_films.py")])
        .arg(root)
        .arg(db)
        .arg(captions)
        .arg(kind)
        .stdin(Stdio::piped());
    let mut child = cmd
        .spawn()
        .context("Start film import worker with python3")?;
    let manual = manual.to_owned();
    thread::spawn(move || {
        loop {
            let mut input_pipe = child.stdin.take();
            if let Some(input) = input_pipe.as_mut() {
                let _ = writeln!(input, "{manual}");
            }
            eprintln!("Film import worker exited: {:?}", child.wait());
            loop {
                thread::sleep(Duration::from_secs(60));
                match cmd.spawn() {
                    Ok(next) => {
                        child = next;
                        break;
                    }
                    Err(error) => eprintln!("Restart film import worker: {error}"),
                }
            }
        }
    });
    Ok(())
}

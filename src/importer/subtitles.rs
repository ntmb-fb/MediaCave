use super::{ext, stem};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;
const LIMIT: u64 = 2 * 1024 * 1024;
#[derive(Clone)]
pub struct Sidecar {
    pub key: String,
    pub label: String,
    pub path: PathBuf,
}
fn lang(name: &str) -> Option<(&'static str, &'static str)> {
    match name.to_lowercase().split(['-', '_']).next()? {
        "da" | "dan" | "danish" | "dansk" => Some(("da", "Dansk")),
        "en" | "eng" | "english" => Some(("en", "English")),
        "vi" | "vie" | "vietnamese" => Some(("vi", "Tiếng Việt")),
        _ => None,
    }
}
fn key((code, label): (&str, &str), title: &str, forced: bool, sdh: bool) -> (String, String) {
    let title = title.to_lowercase();
    let words: Vec<_> = title
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .collect();
    if forced || words.contains(&"forced") {
        (format!("{code}-x-forced"), format!("{label} (forced)"))
    } else if sdh || words.iter().any(|w| matches!(*w, "hi" | "cc" | "sdh")) {
        (format!("{code}-x-sdh"), format!("{label} (SDH)"))
    } else {
        (code.into(), label.into())
    }
}
fn read(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "Subtitle exceeds size limit");
    if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        ensure!(bytes.len() % 2 == 0, "Incomplete UTF-16 subtitle");
        let little = bytes[0] == 0xff;
        let units = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|w| {
                if little {
                    u16::from_le_bytes([w[0], w[1]])
                } else {
                    u16::from_be_bytes([w[0], w[1]])
                }
            })
            .collect::<Vec<_>>();
        return Ok(String::from_utf16(&units)?);
    }
    if let Ok(s) = std::str::from_utf8(&bytes) {
        return Ok(s.trim_start_matches('\u{feff}').into());
    }
    ensure!(
        !bytes
            .iter()
            .any(|b| matches!(b, 0x81 | 0x8d | 0x8f | 0x90 | 0x9d)),
        "Invalid Windows-1252 subtitle"
    );
    Ok(encoding_rs::WINDOWS_1252.decode(&bytes).0.into_owned())
}
fn detect(path: &Path) -> Option<(&'static str, &'static str)> {
    let text = read(path).ok()?.to_lowercase();
    let words: HashSet<_> = text.split(|c: char| !c.is_alphabetic()).collect();
    let mut matches = [
        (
            "da",
            "ikke jeg hvad hvorfor hvordan måske noget også eller skal hvor mig dig",
        ),
        (
            "en",
            "the what why with you your should because this that would have",
        ),
        (
            "vi",
            "không tôi người được những chưa chuyện phải chúng một anh của",
        ),
    ]
    .into_iter()
    .filter(|(_, s)| s.split_whitespace().filter(|w| words.contains(w)).count() >= 5);
    let (code, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    lang(code)
}
pub fn sidecars(video: &Path, files: &[PathBuf], single: bool, series: bool) -> Vec<Sidecar> {
    let stem_name = stem(video).to_lowercase();
    let mut result = Vec::new();
    for path in files {
        if !matches!(ext(path).as_str(), "srt" | "vtt") {
            continue;
        }
        let name = stem(path).to_lowercase();
        let pair = if series && name == stem_name {
            detect(path).map(|l| key(l, "", false, false))
        } else {
            let suffix = if let Some(s) = name.strip_prefix(&format!("{stem_name}.")) {
                s
            } else if single
                && matches!(
                    name.split('.').next().unwrap_or(""),
                    "da" | "dan"
                        | "danish"
                        | "dansk"
                        | "en"
                        | "eng"
                        | "english"
                        | "vi"
                        | "vie"
                        | "vietnamese"
                )
            {
                &name
            } else {
                continue;
            };
            let first = suffix.split('.').next().unwrap_or("");
            if let Some(short) = first
                .strip_suffix("sdh")
                .filter(|x| matches!(*x, "da" | "en" | "vi"))
            {
                lang(short).map(|l| key(l, suffix, false, true))
            } else {
                lang(first).map(|l| key(l, suffix, false, false))
            }
        };
        if let Some((key, label)) = pair
            && !result.iter().any(|s: &Sidecar| s.key == key)
        {
            result.push(Sidecar {
                key,
                label,
                path: path.clone(),
            });
        }
    }
    result
}

fn probe(video: &Path) -> Result<Value> {
    crate::media_command::probe_low_priority(Command::new("ffprobe").args(["-v","error","-select_streams","s","-show_entries","stream=index,codec_name:stream_tags=language,title:stream_disposition=forced,hearing_impaired","-of","json"]).arg(video).stdin(Stdio::null()))
}
fn copy_sidecars(external: &[Sidecar], temp: &Path) -> Result<BTreeMap<String, (String, String)>> {
    let mut selected = BTreeMap::new();
    for sub in external {
        if let Ok(text) = read(&sub.path)
            && text.contains("-->")
        {
            let name = format!("{}.{}", sub.key, ext(&sub.path));
            fs::write(temp.join(&name), text)?;
            selected.insert(sub.key.clone(), (sub.label.clone(), name));
        }
    }
    Ok(selected)
}

fn publish_tracks(
    selected: BTreeMap<String, (String, String)>,
    temp: &Path,
    cache: &Path,
    id: &str,
) -> Result<Value> {
    let folder = format!("{id}-{}", Uuid::new_v4().simple());
    let mut result = json!({});
    for (k, (label, name)) in selected {
        let path = temp.join(&name);
        if usable_track(&path) {
            result[k] = json!({"label":label,"file":format!("{folder}/{name}")});
        }
    }
    if result != json!({}) {
        fs::rename(temp, cache.join(folder))?;
    }
    Ok(result)
}

pub fn prepare_sidecars(external: &[Sidecar], cache: &Path, id: &str) -> Result<Value> {
    if external.is_empty() {
        return Ok(json!({}));
    }
    let temp = tempfile::tempdir_in(cache)?;
    let selected = copy_sidecars(external, temp.path())?;
    publish_tracks(selected, temp.path(), cache, id)
}

pub fn prepare(
    video: &Path,
    external: &[Sidecar],
    cache: &Path,
    id: &str,
) -> Result<(Value, bool)> {
    let temp = tempfile::tempdir_in(cache)?;
    let mut selected = copy_sidecars(external, temp.path())?;
    let info = probe(video)?;
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-nostdin",
        "-hide_banner",
        "-loglevel",
        "error",
        "-threads",
        "1",
        "-vn",
        "-an",
        "-dn",
        "-i",
    ])
    .arg(video);
    let mut extract = false;
    for s in info["streams"].as_array().into_iter().flatten() {
        if !matches!(
            s["codec_name"].as_str(),
            Some("subrip" | "webvtt" | "ass" | "ssa" | "mov_text" | "text")
        ) {
            continue;
        }
        let Some(l) = s["tags"]["language"].as_str().and_then(lang) else {
            continue;
        };
        let (k, label) = key(
            l,
            s["tags"]["title"].as_str().unwrap_or(""),
            s["disposition"]["forced"] == 1,
            s["disposition"]["hearing_impaired"] == 1,
        );
        if selected.contains_key(&k) {
            continue;
        }
        let name = format!("{k}.vtt");
        let index = s["index"]
            .as_u64()
            .context("Missing subtitle stream index")?;
        cmd.args([
            "-map",
            &format!("0:{index}"),
            "-c:s",
            "webvtt",
            "-f",
            "webvtt",
        ])
        .arg(temp.path().join(&name));
        selected.insert(k, (label, name));
        extract = true;
    }
    if extract {
        crate::media_command::run_low_priority(&mut cmd, crate::media_command::SUBTITLES)?;
    }
    let result = publish_tracks(selected, temp.path(), cache, id)?;
    Ok((result, extract))
}

fn usable_track(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= LIMIT)
        && fs::read_to_string(path).is_ok_and(|s| s.contains("-->"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_publish_readable_timed_tracks() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes, expected) in [
            (
                "en.vtt",
                b"WEBVTT\n\n00:00.000 --> 00:02.000\nHello".as_slice(),
                true,
            ),
            ("vi.vtt", b"WEBVTT\n\n00:00.000 --> 00:02.000\n\xff", false),
            ("da.vtt", b"WEBVTT\n", false),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, bytes).unwrap();
            assert_eq!(usable_track(&path), expected);
        }
    }
}

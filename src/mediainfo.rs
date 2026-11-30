use std::{path::Path, time::Duration};

use anyhow::{Context, Result};
use rusqlite::Connection;
use serde_json::{Value, json};

const PROBE_LIMIT: Duration = Duration::from_secs(20);

pub(crate) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS media_probe (
            movie_id TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime INTEGER NOT NULL, info TEXT NOT NULL
         );",
    )
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn fps(rate: &str) -> Option<f64> {
    let (n, d) = rate.split_once('/')?;
    let (n, d): (f64, f64) = (n.parse().ok()?, d.parse().ok()?);
    (d > 0.0 && n > 0.0).then(|| (n / d * 1000.0).round() / 1000.0)
}

fn bit_depth(stream: &Value) -> u64 {
    if let Some(bits) = num(&stream["bits_per_raw_sample"]).filter(|b| *b > 0.0) {
        return bits as u64;
    }
    let fmt = stream["pix_fmt"].as_str().unwrap_or_default();
    if fmt.contains("12") {
        12
    } else if fmt.contains("10") {
        10
    } else {
        8
    }
}

fn layout(stream: &Value) -> Value {
    if let Some(l) = stream["channel_layout"].as_str().filter(|l| !l.is_empty()) {
        return json!(l.split('(').next().unwrap_or(l));
    }
    match stream["channels"].as_u64() {
        Some(1) => json!("mono"),
        Some(2) => json!("stereo"),
        Some(n) => json!(format!("{n} ch")),
        None => Value::Null,
    }
}

fn flag(stream: &Value, name: &str) -> bool {
    stream["disposition"][name].as_i64() == Some(1)
}

fn tag(stream: &Value, name: &str) -> Value {
    stream["tags"]
        .as_object()
        .and_then(|t| t.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)))
        .map(|(_, v)| v.clone())
        .unwrap_or(Value::Null)
}

pub(crate) fn summarize(raw: &Value) -> Value {
    let streams = raw["streams"].as_array().cloned().unwrap_or_default();
    let mut video = Value::Null;
    let mut audio = Vec::new();
    let mut subtitles = Vec::new();
    for s in &streams {
        match s["codec_type"].as_str() {
            Some("video") if video.is_null() && !flag(s, "attached_pic") => {
                let transfer = s["color_transfer"].as_str().unwrap_or_default();
                video = json!({
                    "codec": s["codec_name"],
                    "profile": s["profile"],
                    "width": s["width"],
                    "height": s["height"],
                    "fps": s["avg_frame_rate"].as_str().and_then(fps),
                    "pix_fmt": s["pix_fmt"],
                    "bit_depth": bit_depth(s),
                    "hdr": matches!(transfer, "smpte2084" | "arib-std-b67"),
                });
            }
            Some("audio") => audio.push(json!({
                "index": s["index"],
                "codec": s["codec_name"],
                "profile": s["profile"],
                "channels": s["channels"],
                "layout": layout(s),
                "sample_rate": num(&s["sample_rate"]),
                "bit_rate": num(&s["bit_rate"]),
                "language": tag(s, "language"),
                "title": tag(s, "title"),
                "default": flag(s, "default"),
            })),
            Some("subtitle") => subtitles.push(json!({
                "index": s["index"],
                "codec": s["codec_name"],
                "language": tag(s, "language"),
                "title": tag(s, "title"),
                "default": flag(s, "default"),
                "forced": flag(s, "forced"),
            })),
            _ => {}
        }
    }
    json!({
        "container": raw["format"]["format_name"],
        "duration_seconds": num(&raw["format"]["duration"]),
        "bit_rate": num(&raw["format"]["bit_rate"]),
        "video": video,
        "audio": audio,
        "subtitles": subtitles,
    })
}

pub(crate) fn probe(path: &Path) -> Result<Value> {
    let out = crate::media_command::run_capture(
        std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-probesize",
                "5000000",
                "-analyzeduration",
                "5000000",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
            ])
            .arg(path),
        PROBE_LIMIT,
    )?;
    let raw: Value = serde_json::from_slice(&out).context("Read ffprobe output")?;
    Ok(summarize(&raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_ffprobe_streams() {
        let raw = json!({
            "format": {"format_name": "matroska,webm", "duration": "5400.5", "bit_rate": "8000000"},
            "streams": [
                {"index": 0, "codec_type": "video", "codec_name": "hevc", "profile": "Main 10",
                 "width": 3840, "height": 2160, "avg_frame_rate": "24000/1001", "pix_fmt": "yuv420p10le",
                 "color_transfer": "smpte2084", "disposition": {"default": 1, "attached_pic": 0}},
                {"index": 1, "codec_type": "audio", "codec_name": "ac3", "channels": 6,
                 "channel_layout": "5.1(side)", "sample_rate": "48000", "bit_rate": "448000",
                 "tags": {"language": "eng", "title": "Dolby Digital"}, "disposition": {"default": 1}},
                {"index": 2, "codec_type": "audio", "codec_name": "dts", "channels": 2,
                 "tags": {"LANGUAGE": "dan"}, "disposition": {"default": 0}},
                {"index": 3, "codec_type": "subtitle", "codec_name": "subrip",
                 "tags": {"language": "eng"}, "disposition": {"default": 1, "forced": 0}},
                {"index": 4, "codec_type": "subtitle", "codec_name": "hdmv_pgs_subtitle",
                 "tags": {"language": "vie"}, "disposition": {"forced": 1}}
            ]
        });
        let info = summarize(&raw);
        assert_eq!(info["container"], "matroska,webm");
        assert_eq!(info["duration_seconds"], 5400.5);
        assert_eq!(info["video"]["width"], 3840);
        assert_eq!(info["video"]["height"], 2160);
        assert_eq!(info["video"]["fps"], 23.976);
        assert_eq!(info["video"]["bit_depth"], 10);
        assert_eq!(info["video"]["hdr"], true);
        assert_eq!(info["audio"].as_array().unwrap().len(), 2);
        assert_eq!(info["audio"][0]["layout"], "5.1");
        assert_eq!(info["audio"][0]["default"], true);
        assert_eq!(info["audio"][1]["layout"], "stereo");
        assert_eq!(info["audio"][1]["language"], "dan");
        assert_eq!(info["subtitles"][0]["codec"], "subrip");
        assert_eq!(info["subtitles"][1]["forced"], true);
    }
}

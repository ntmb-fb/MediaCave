use anyhow::{Result, bail, ensure};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub select_all: bool,
    pub rules: BTreeMap<String, bool>,
    pub regex: String,
}

impl Policy {
    fn default_for(source: &str) -> Self {
        let mut rules = BTreeMap::new();
        if source == "photo" {
            for (path, value) in [
                ("Astro/*", false),
                ("Astro/Stacked", true),
                ("AstroInbox", false),
                ("PhotoInbox", false),
            ] {
                rules.insert(path.into(), value);
            }
        }
        Self {
            select_all: true,
            rules,
            regex: String::new(),
        }
    }
    pub fn compile(self) -> Result<Selection> {
        ensure!(
            self.rules.len() <= 10000
                && self
                    .rules
                    .keys()
                    .all(|p| valid(p.strip_suffix("/*").unwrap_or(p))),
            "Use relative folder paths."
        );
        ensure!(
            self.regex.chars().count() <= 256,
            "Use at most 256 characters in the regex."
        );
        let pattern = Regex::new(&self.regex)?;
        Ok(Selection {
            policy: self,
            pattern,
        })
    }
}
pub struct Selection {
    policy: Policy,
    pattern: Regex,
}

fn valid(path: &str) -> bool {
    !path.contains('\0')
        && path.len() <= 4096
        && path
            .split('/')
            .all(|p| !p.is_empty() && !p.starts_with(['.', '@', '#']))
}
impl Selection {
    fn selected(&self, path: &str) -> bool {
        let mut selected = self.policy.select_all;
        let mut parent = String::new();
        for name in path.split('/').filter(|s| !s.is_empty()) {
            if !parent.is_empty() {
                if let Some(value) = self.policy.rules.get(&format!("{parent}/*")) {
                    selected = *value;
                }
                parent.push('/');
            }
            parent.push_str(name);
            if let Some(value) = self.policy.rules.get(&parent) {
                selected = *value;
            }
        }
        selected
    }
    pub fn descend(&self, path: &str) -> bool {
        self.selected(path)
            || self
                .policy
                .rules
                .range(format!("{path}/")..)
                .take_while(|(p, _)| p.starts_with(&format!("{path}/")))
                .any(|(_, v)| *v)
    }
    pub fn includes(&self, path: &str) -> bool {
        self.selected(path)
            && self
                .pattern
                .is_match(if path.is_empty() { "." } else { path })
    }
}
pub fn saved(db: &Connection, source: &str) -> Result<(i64, Policy)> {
    let row = db
        .query_row(
            "SELECT revision,policy FROM folder_settings WHERE source=?",
            [source],
            |r| Ok((r.get(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?;
    match row {
        Some((revision, data)) => Ok((revision, serde_json::from_str(&data)?)),
        None => Ok((0, Policy::default_for(source))),
    }
}
pub fn revision(db: &Connection, source: &str) -> Result<i64> {
    Ok(db.query_row(
        "SELECT COALESCE((SELECT revision FROM folder_settings WHERE source=?),0)",
        [source],
        |r| r.get(0),
    )?)
}
pub fn skip_dir(name: &str, video: bool) -> bool {
    name.starts_with(['.', '@', '#'])
        || (video
            && matches!(
                name.to_ascii_lowercase().as_str(),
                "extras" | "featurettes" | "trailers" | "samples" | "subs" | "subtitles" | "bdmv"
            ))
}

pub fn execute(
    db: &mut Connection,
    roots: &BTreeMap<String, PathBuf>,
    method: &str,
    args: &Value,
) -> Result<Value> {
    if method == "get_library_settings" {
        let mut sources = Vec::new();
        for (source, label) in [
            ("film", "Movies"),
            ("series", "TV shows"),
            ("photo", "Photos"),
            ("home", "HomeVideos"),
            ("misc", "Misc"),
        ] {
            if let Some(mount) = roots.get(source) {
                let (rev, policy) = saved(db, source)?;
                sources.push(json!({"source":source,"label":label,"mount":mount,"revision":rev,"policy":policy}));
            }
        }
        return Ok(json!({"sources":sources}));
    }
    let source = args["source"].as_str().unwrap_or_default();
    let root = roots
        .get(source)
        .ok_or_else(|| anyhow::anyhow!("Choose a mounted library source."))?;
    if method == "set_library_folders" {
        let policy: Policy = serde_json::from_value(args["policy"].clone())?;
        policy.clone().compile()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (mut rev, cur) = saved(&tx, source)?;
        let expected = args["revision"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("Supply a nonnegative integer revision."))?;
        if rev as u64 != expected {
            return Ok(json!({"conflict":true,"error":"Settings changed. Reload before saving."}));
        }
        if cur != policy {
            rev += 1;
            tx.execute("INSERT INTO folder_settings(source,revision,policy) VALUES(?,?,?) ON CONFLICT(source) DO UPDATE SET revision=excluded.revision,policy=excluded.policy",params![source,rev,serde_json::to_string(&policy)?])?;
        }
        tx.commit()?;
        return Ok(json!({"source":source,"revision":rev,"policy":policy}));
    }
    ensure!(method == "browse_library_folders", "Unknown operation.");
    let path = args
        .get("path")
        .filter(|p| !p.is_null())
        .map(|p| p.as_str().unwrap_or(".."))
        .unwrap_or("");
    ensure!(
        path.is_empty() || valid(path),
        "Use a relative folder path."
    );
    let root = root.canonicalize()?;
    let directory = root.join(Path::new(path));
    if directory.canonicalize()? != directory {
        bail!("Folder unavailable.");
    }
    let policy = if let Some(p) = args.get("policy") {
        serde_json::from_value(p.clone())?
    } else {
        saved(db, source)?.1
    };
    let selection = policy.compile()?;
    let mut entries = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !entry.file_type()?.is_dir() || skip_dir(&name, matches!(source, "film" | "series")) {
            continue;
        }
        let relative = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}/{name}")
        };
        let prefix = format!("{relative}/");
        entries.push(json!({"name":name,"path":relative,"selected":selection.selected(&relative),"inherited":selection.policy.rules.get(&format!("{path}/*")).copied().unwrap_or_else(||selection.selected(path)),"mixed":selection.policy.rules.iter().any(|(s,v)|s.starts_with(&prefix) && *v!=selection.selected(&relative)),"matches":selection.pattern.is_match(&relative)}));
    }
    entries.sort_by_cached_key(|item| item["name"].as_str().unwrap_or_default().to_lowercase());
    Ok(json!({"folders":entries}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_default_keeps_stacked_and_parent_files() {
        let selection = Policy::default_for("photo").compile().unwrap();
        for path in ["", "Astro", "Astro/Stacked", "Astro/Stacked/New"] {
            assert!(selection.includes(path), "{path}");
        }
        for path in [
            "Astro/Raw",
            "Astro/Raw/Night",
            "PhotoInbox/New",
            "AstroInbox",
        ] {
            assert!(!selection.descend(path), "{path}");
        }
    }
    #[test]
    fn regex_applies_to_selected_directories_independently_of_traversal() {
        let mut policy = Policy::default_for("film");
        policy.select_all = false;
        policy.rules.insert("Family/Trips".to_owned(), true);
        policy.regex = r"(^|/)2026(/|$)".to_owned();
        let s = policy.compile().unwrap();
        assert!(s.descend("Family"));
        assert!(!s.includes("Family/Trips"));
        assert!(s.includes("Family/Trips/2026/April"));
        assert!(!s.includes("Other/2026"));
    }
}

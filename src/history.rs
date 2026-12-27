//! What each rule found over time and what was deleted, kept in
//! ~/Library/Application Support/Cransweep/history.json.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// One measurement: when, and how many bytes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub at: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RuleHistory {
    /// The size the rule found at each scan, at most one per half hour.
    pub scans: Vec<Sample>,
    /// What each delete of the rule freed.
    pub nukes: Vec<Sample>,
    /// The size the rule found right after each delete: the base the size
    /// grows back from.
    #[serde(default)]
    pub left: Vec<Sample>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct History {
    pub rules: BTreeMap<String, RuleHistory>,
    pub freed_total: u64,
    /// Whether the deletes count the bytes that the disk got back. Version
    /// 0.2.2 and older counted the blocks that APFS clones share once for
    /// each clone.
    #[serde(default)]
    pub real_bytes: bool,
    /// The seconds after which things count as old, when the person moved the
    /// slider. Without it each rule has its own limit.
    #[serde(default)]
    pub old_after: Option<u64>,
}

const KEPT_SCANS: usize = 120;
const SAMPLE_GAP: u64 = 30 * 60;

impl History {
    // $CRANSWEEP_HISTORY names another file, for the robot tests.
    fn file() -> PathBuf {
        match std::env::var_os("CRANSWEEP_HISTORY") {
            Some(file) => PathBuf::from(file),
            None => {
                crate::fsutil::home().join("Library/Application Support/Cransweep/history.json")
            }
        }
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::file())
            .ok()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .unwrap_or_default()
            .corrected()
    }

    // The copies of a browser share nearly all their blocks, so an old count
    // of their deletes says terabytes. It goes, as the real one is not known.
    fn corrected(mut self) -> Self {
        if !self.real_bytes {
            if let Some(clones) = self.rules.get_mut("browser-clones") {
                let wrong: u64 = clones.nukes.iter().map(|sample| sample.bytes).sum();
                self.freed_total = self.freed_total.saturating_sub(wrong);
                clones.nukes.clear();
                clones.left.clear();
            }
            self.real_bytes = true;
        }
        self
    }

    pub fn save(&self) {
        let file = Self::file();
        if let Some(dir) = file.parent()
            && let Err(error) = fs::create_dir_all(dir)
        {
            log::warn!("cransweep: can't make {}: {error}", dir.display());
            return;
        }
        match serde_json::to_string_pretty(self) {
            Ok(text) => {
                if let Err(error) = fs::write(&file, text) {
                    log::warn!("cransweep: can't write {}: {error}", file.display());
                }
            }
            Err(error) => log::warn!("cransweep: can't encode the history: {error}"),
        }
    }

    pub fn record_scan(&mut self, rule: &str, bytes: u64, at: u64) {
        let scans = &mut self.rules.entry(rule.to_owned()).or_default().scans;
        match scans.last_mut() {
            Some(last) if at.saturating_sub(last.at) < SAMPLE_GAP => *last = Sample { at, bytes },
            _ => scans.push(Sample { at, bytes }),
        }
        if scans.len() > KEPT_SCANS {
            let extra = scans.len() - KEPT_SCANS;
            scans.drain(..extra);
        }
    }

    pub fn record_nuke(&mut self, rule: &str, freed: u64, left: u64, at: u64) {
        let history = self.rules.entry(rule.to_owned()).or_default();
        history.nukes.push(Sample { at, bytes: freed });
        history.left.push(Sample { at, bytes: left });
        self.freed_total += freed;
        self.record_scan(rule, left, at);
    }

    pub fn rule(&self, rule: &str) -> Option<&RuleHistory> {
        self.rules.get(rule)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_scans_replace_the_last_sample() {
        let mut history = History::default();
        history.record_scan("builds", 10, 1_000);
        history.record_scan("builds", 20, 1_100);
        history.record_scan("builds", 30, 1_000 + SAMPLE_GAP + 200);
        let scans = &history.rule("builds").unwrap().scans;
        assert_eq!(scans.len(), 2);
        assert_eq!(scans[0].bytes, 20);
        assert_eq!(scans[1].bytes, 30);
    }

    #[test]
    fn an_old_count_of_shared_blocks_goes() {
        let old = r#"{
            "rules": {
                "browser-clones": {
                    "scans": [{ "at": 1, "bytes": 0 }],
                    "nukes": [{ "at": 1, "bytes": 4128346304512 }],
                    "left": [{ "at": 1, "bytes": 0 }]
                },
                "builds": { "scans": [], "nukes": [{ "at": 1, "bytes": 7 }] }
            },
            "freed_total": 4128346304519
        }"#;
        let mut history = serde_json::from_str::<History>(old).unwrap().corrected();
        assert_eq!(history.freed_total, 7);
        assert!(history.rule("browser-clones").unwrap().nukes.is_empty());
        history.record_nuke("browser-clones", 5, 0, 2);
        assert_eq!(history.corrected().freed_total, 12);
    }

    #[test]
    fn nukes_add_to_the_total() {
        let mut history = History::default();
        history.record_nuke("ci", 5, 3, 1);
        history.record_nuke("ci", 7, 1, 2);
        assert_eq!(history.freed_total, 12);
        let ci = history.rule("ci").unwrap();
        assert_eq!(ci.nukes.len(), 2);
        assert_eq!(ci.left.last().unwrap().bytes, 1);
        assert_eq!(ci.scans.last().unwrap().bytes, 1);
    }
}

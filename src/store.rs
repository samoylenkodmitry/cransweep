//! The state the window shows, and the scans and deletes that change it.
//! Scans and deletes run on threads of their own and post into a state flow.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::SystemTime;

use coroflow::{MutableStateFlow, StateFlow};

use crate::fsutil::{self, Disk};
use crate::history::History;
use crate::model::Item;
use crate::nuke;
use crate::rules::{self, Env, RULES, Rule};

/// What one rule found in the last scan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub items: Vec<Item>,
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppState {
    pub found: BTreeMap<&'static str, Found>,
    pub scanning: bool,
    /// Items the person unticked. Every other free item is ticked.
    pub unticked: BTreeSet<String>,
    pub nuking: Option<&'static str>,
    pub message: Option<String>,
    pub disk: Disk,
    pub history: History,
    pub scanned_at: Option<SystemTime>,
}

impl AppState {
    fn new() -> Self {
        Self {
            found: BTreeMap::new(),
            scanning: false,
            unticked: BTreeSet::new(),
            nuking: None,
            message: None,
            disk: fsutil::disk(),
            history: History::load(),
            scanned_at: None,
        }
    }

    /// The items of `rule` that a delete of the rule would delete.
    pub fn chosen(&self, rule: &str) -> Vec<&Item> {
        self.found
            .get(rule)
            .map(|found| {
                found
                    .items
                    .iter()
                    .filter(|item| item.busy.is_none() && !self.unticked.contains(&item.id))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn chosen_bytes(&self, rule: &str) -> u64 {
        self.chosen(rule).iter().map(|item| item.bytes).sum()
    }

    /// All a delete of every rule would free.
    pub fn reclaimable(&self) -> u64 {
        RULES.iter().map(|rule| self.chosen_bytes(rule.id)).sum()
    }

    pub fn rule_bytes(&self, rule: &str) -> u64 {
        self.found
            .get(rule)
            .map(|found| found.items.iter().map(|item| item.bytes).sum())
            .unwrap_or_default()
    }
}

pub struct Store {
    state: MutableStateFlow<AppState>,
}

impl Store {
    pub fn new() -> Self {
        Self {
            state: MutableStateFlow::new(AppState::new()),
        }
    }

    pub fn state(&self) -> StateFlow<AppState> {
        self.state.as_state_flow()
    }

    pub fn toggle(&self, id: &str) {
        self.state.update(|state| {
            let mut next = state.clone();
            if !next.unticked.remove(id) {
                next.unticked.insert(id.to_owned());
            }
            next
        });
    }

    /// Ticks or unticks every free item of `rule`.
    pub fn tick_all(&self, rule: &str, ticked: bool) {
        self.state.update(|state| {
            let mut next = state.clone();
            if let Some(found) = state.found.get(rule) {
                for item in &found.items {
                    if ticked {
                        next.unticked.remove(&item.id);
                    } else {
                        next.unticked.insert(item.id.clone());
                    }
                }
            }
            next
        });
    }

    pub fn dismiss_message(&self) {
        self.state.update(|state| AppState {
            message: None,
            ..state.clone()
        });
    }

    /// Scans every rule. Each rule posts its result as soon as it is done.
    pub fn scan(self: &Arc<Self>) {
        let mut started = false;
        self.state.update(|state| {
            if state.scanning || state.nuking.is_some() {
                started = false;
                return state.clone();
            }
            started = true;
            let mut next = state.clone();
            next.scanning = true;
            for found in next.found.values_mut() {
                found.done = false;
            }
            next
        });
        if !started {
            return;
        }
        let store = Arc::clone(self);
        std::thread::spawn(move || {
            let env = Env::read();
            std::thread::scope(|scope| {
                for rule in RULES {
                    let store = &store;
                    let env = &env;
                    scope.spawn(move || store.post(rule, scan_rule(rule, env)));
                }
            });
            store.state.update(|state| {
                let mut next = state.clone();
                next.scanning = false;
                next.scanned_at = Some(SystemTime::now());
                next.disk = fsutil::disk();
                next.history.save();
                next
            });
        });
    }

    fn post(&self, rule: &'static Rule, items: Vec<Item>) {
        let at = fsutil::unix(SystemTime::now());
        self.state.update(|state| {
            let mut next = state.clone();
            let bytes = items.iter().map(|item| item.bytes).sum();
            next.history.record_scan(rule.id, bytes, at);
            next.found.insert(
                rule.id,
                Found {
                    items: items.clone(),
                    done: true,
                },
            );
            next
        });
    }

    /// Deletes the ticked free items of `rule`, then scans the rule again.
    /// The rule is scanned once more just before the delete, and an item
    /// that came into use since the window showed it stays.
    pub fn nuke(self: &Arc<Self>, rule_id: &'static str) {
        let Some(rule) = rules::rule(rule_id) else {
            return;
        };
        let mut ids: Vec<String> = Vec::new();
        self.state.update(|state| {
            if state.nuking.is_some() || state.scanning {
                ids.clear();
                return state.clone();
            }
            ids = state
                .chosen(rule_id)
                .into_iter()
                .map(|item| item.id.clone())
                .collect();
            let mut next = state.clone();
            if !ids.is_empty() {
                next.nuking = Some(rule_id);
                next.message = None;
            }
            next
        });
        if ids.is_empty() {
            return;
        }
        let store = Arc::clone(self);
        std::thread::spawn(move || {
            let fresh = scan_rule(rule, &Env::read());
            let items: Vec<Item> = fresh
                .into_iter()
                .filter(|item| item.busy.is_none() && ids.contains(&item.id))
                .collect();
            let stayed = ids.len() - items.len();
            let before = fsutil::disk().free;
            let outcome = nuke::nuke(&items);
            let rescanned = scan_rule(rule, &Env::read());
            let after = fsutil::disk().free;
            let left: u64 = rescanned.iter().map(|item| item.bytes).sum();
            let mut message = format!(
                "Deleted {} of {} in {}. The disk shows {} more free space.",
                outcome.deleted,
                ids.len(),
                rule.title,
                fsutil::bytes(after.saturating_sub(before)),
            );
            if stayed > 0 {
                message.push_str(&format!(" {stayed} came into use or went away and stayed."));
            }
            if !outcome.errors.is_empty() {
                message.push_str(&format!(
                    " {} failed: {}",
                    outcome.errors.len(),
                    outcome.errors.join("; ")
                ));
            }
            log::info!("cransweep: {message}");
            store.state.update(|state| {
                let mut next = state.clone();
                next.history.record_nuke(
                    rule.id,
                    outcome.freed,
                    left,
                    fsutil::unix(SystemTime::now()),
                );
                next.found.insert(
                    rule.id,
                    Found {
                        items: rescanned.clone(),
                        done: true,
                    },
                );
                next.nuking = None;
                next.disk = fsutil::disk();
                next.message = Some(message.clone());
                next.history.save();
                next
            });
        });
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

/// Finds and measures the items of `rule`, the largest first.
pub fn scan_rule(rule: &Rule, env: &Env) -> Vec<Item> {
    let mut items = (rule.find)(env);
    measure_all(&mut items);
    for item in &mut items {
        if let (Some(fresh), Some(newest)) = (rule.fresh_for, item.newest)
            && let Ok(age) = env.now.duration_since(newest)
            && age < fresh
        {
            let busy = format!("changed {}", fsutil::ago(env.now, newest));
            item.busy.get_or_insert(busy);
        }
    }
    items.retain(|item| item.bytes >= rule.min_bytes);
    items.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.label.cmp(&b.label)));
    items
}

// Measures every item that names paths, on a few threads.
fn measure_all(items: &mut [Item]) {
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get())
        .clamp(1, 6);
    let chunk = items.len().div_ceil(workers).max(1);
    std::thread::scope(|scope| {
        for part in items.chunks_mut(chunk) {
            scope.spawn(move || {
                for item in part {
                    if item.paths.is_empty() {
                        continue;
                    }
                    let mut bytes = 0;
                    let mut newest: Option<SystemTime> = None;
                    for path in &item.paths {
                        let (size, changed) = fsutil::measure(path);
                        bytes += size;
                        newest = newest.max(changed);
                    }
                    item.bytes = bytes;
                    item.newest = newest;
                }
            });
        }
    });
}

//! The state the window shows, and the scans and deletes that change it.
//! Scans and deletes wait in one queue and run one after another on a
//! thread of their own. They post what they do into a state flow, so the
//! window shows each step. The walks for big files and of attached disks run
//! beside the queue, as a disk can need minutes.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use coroflow::{MutableStateFlow, StateFlow};

use crate::checkout;
use crate::files;
use crate::fsutil::{self, Disk};
use crate::history::History;
use crate::model::{Action, Item, Line, Stamp};
use crate::nuke::{self, Progress};
use crate::patch;
use crate::programs::{self, Swap};
use crate::rules::{self, Env, Keeps, Rule};
use crate::system;

/// What one rule found in the last scan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// The items of the card: those of `scanned` after the age limit.
    pub items: Vec<Item>,
    /// The line about the items without a row.
    pub more: Option<Line>,
    pub done: bool,
    /// What the scan found, of any age.
    pub scanned: Arc<Vec<Item>>,
    /// The time of the scan. The ages count from here: nobody knows what
    /// changed after it.
    pub at: Option<SystemTime>,
    /// Lines for the card, such as the free space of an attached disk.
    pub told: Vec<Line>,
}

impl Found {
    // The items under another age limit.
    fn relist(&mut self, rule: &Rule, age: Option<Duration>) {
        if let Some(at) = self.at {
            let items = rule.listed(&self.scanned, at, age);
            (self.items, self.more) = if rule.files() {
                files::largest(items)
            } else {
                (items, None)
            };
        }
    }
}

/// The step of a delete that runs now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The rule is scanned again: an item that came into use stays.
    Checking,
    Deleting,
    /// The rule is scanned after the delete.
    Measuring,
}

/// The delete that runs now.
#[derive(Clone, Debug, PartialEq)]
pub struct Running {
    pub rule: &'static str,
    pub step: Step,
    pub progress: Progress,
}

/// What the last delete of a rule did.
#[derive(Clone, Debug, PartialEq)]
pub struct Done {
    /// The items the person asked to delete.
    pub asked: usize,
    pub deleted: usize,
    /// The bytes of the removed files.
    pub freed: u64,
    /// The items that something else deleted between the scan and this delete,
    /// such as a build folder inside a worktree that went first.
    pub gone: usize,
    /// The items that stayed because they came into use, each with its reason.
    pub stayed: Vec<String>,
    /// The items that are not gone in full, each with its first error.
    pub errors: Vec<String>,
    /// The patches with the work of the deleted checkouts.
    pub saved: Vec<PathBuf>,
}

impl Done {
    pub fn ok(&self) -> bool {
        self.stayed.is_empty() && self.errors.is_empty()
    }

    /// One line that says what the delete did.
    pub fn summary(&self, rule: &Rule) -> String {
        let title = rule.title;
        let mut line = if rule.programs() {
            format!("{title}: stopped {} of {}.", self.deleted, self.asked)
        } else {
            format!(
                "{title}: deleted {} of {}, {} freed.",
                self.deleted,
                self.asked,
                fsutil::bytes(self.freed)
            )
        };
        match self.saved.len() {
            0 => {}
            1 => line.push_str(&format!(" 1 patch saved in ~/{}.", patch::FOLDER)),
            count => line.push_str(&format!(" {count} patches saved in ~/{}.", patch::FOLDER)),
        }
        line.push_str(&self.gone_already());
        if !self.stayed.is_empty() {
            line.push_str(&format!(" {} stayed.", self.stayed.len()));
        }
        if !self.errors.is_empty() {
            line.push_str(&format!(" {} failed.", self.errors.len()));
        }
        line
    }

    /// A sentence about the items that were gone, or nothing without one.
    pub fn gone_already(&self) -> String {
        match self.gone {
            0 => String::new(),
            1 => " 1 was gone already.".to_owned(),
            count => format!(" {count} were gone already."),
        }
    }
}

/// A line under the cards of the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub text: String,
    /// False when something stayed or failed.
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppState {
    pub found: BTreeMap<&'static str, Found>,
    pub scanning: bool,
    /// The rules whose walk runs beside the queue now.
    pub walking: BTreeSet<&'static str>,
    /// A scan the person asked for while a delete runs.
    pub scan_waits: bool,
    /// The ticks the person set or cleared. Every other free item is
    /// ticked, unless it is optional.
    pub ticks: BTreeMap<String, bool>,
    /// The items in use that the person ticked all the same. A tick from
    /// the time before something used the item is not enough.
    pub forced: BTreeSet<String>,
    pub running: Option<Running>,
    /// The rules whose delete waits, in the order they run.
    pub waiting: Vec<&'static str>,
    /// What the last delete of each rule did.
    pub done: BTreeMap<&'static str, Done>,
    pub message: Option<Message>,
    pub disk: Disk,
    /// The swap files at the last scan.
    pub swap: Option<Swap>,
    pub history: History,
    pub scanned_at: Option<SystemTime>,
}

impl AppState {
    fn new() -> Self {
        Self {
            found: BTreeMap::new(),
            scanning: false,
            walking: BTreeSet::new(),
            scan_waits: false,
            ticks: BTreeMap::new(),
            forced: BTreeSet::new(),
            running: None,
            waiting: Vec::new(),
            done: BTreeMap::new(),
            message: None,
            disk: fsutil::disk(),
            swap: system::swap(SystemTime::now()),
            history: History::load(),
            scanned_at: None,
        }
    }

    /// The age that the slider sets for all cards that judge by age. Without
    /// it each has its own limit.
    pub fn age(&self) -> Option<Duration> {
        self.history.old_after.map(Duration::from_secs)
    }

    /// The rule whose delete runs now.
    pub fn nuking(&self) -> Option<&'static str> {
        self.running.as_ref().map(|running| running.rule)
    }

    pub fn waits(&self, rule: &str) -> bool {
        self.waiting.contains(&rule)
    }

    /// Whether a delete of its rule would delete `item`.
    pub fn ticked(&self, item: &Item) -> bool {
        if item.held().is_some() {
            return item.busy.is_none() && self.forced.contains(&item.id);
        }
        self.ticks.get(&item.id).copied().unwrap_or(!item.optional)
    }

    fn set_tick(&mut self, id: &str, ticked: bool) {
        let in_use = self
            .found
            .values()
            .flat_map(|found| &found.items)
            .any(|item| item.id == id && item.in_use.is_some());
        if !ticked {
            self.forced.remove(id);
        } else if in_use {
            self.forced.insert(id.to_owned());
            return;
        }
        self.ticks.insert(id.to_owned(), ticked);
    }

    // After a scan of `rule`: a forced item that nothing uses any more has a
    // plain tick, and one without a row has none.
    fn settle_forced(&mut self, rule: &str) {
        let items = self.found.get(rule).map_or(&[][..], |found| &found.items);
        let ticks = &mut self.ticks;
        self.forced.retain(|id| {
            if id.split_once(':').is_none_or(|(of, _)| of != rule) {
                return true;
            }
            let item = items.iter().find(|item| item.id == *id);
            if item.is_some_and(|item| item.held().is_none()) {
                ticks.insert(id.clone(), true);
            }
            item.is_some_and(|item| item.in_use.is_some())
        });
    }

    /// The items of `rule` that a delete of the rule would delete.
    pub fn chosen(&self, rule: &str) -> Vec<&Item> {
        self.found
            .get(rule)
            .map(|found| {
                found
                    .items
                    .iter()
                    .filter(|item| self.ticked(item))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn chosen_bytes(&self, rule: &str) -> u64 {
        self.chosen(rule).iter().map(|item| item.bytes).sum()
    }

    /// All a delete of every rule would free. A build folder in a worktree
    /// that goes too counts once.
    pub fn reclaimable(&self) -> u64 {
        let chosen: Vec<&Item> = self
            .found
            .keys()
            .flat_map(|rule| self.chosen(rule))
            .collect();
        let paths: BTreeSet<&Path> = chosen
            .iter()
            .flat_map(|item| item.paths.iter().map(PathBuf::as_path))
            .collect();
        let builds: BTreeSet<&Path> = chosen
            .iter()
            .filter(|item| matches!(item.action, Action::RemoveBuild { .. }))
            .filter_map(|item| item.action.build_folder())
            .collect();
        let covered = |path: &PathBuf| {
            path.ancestors()
                .skip(1)
                .any(|parent| paths.contains(parent))
        };
        chosen
            .iter()
            .filter(|item| match &item.action {
                // They go with their build folder, or with its worktree.
                Action::RemoveOldBuilds { path } => {
                    !builds.contains(path.as_path())
                        && !path.ancestors().any(|folder| paths.contains(folder))
                }
                _ => item.paths.is_empty() || !item.paths.iter().all(covered),
            })
            .map(|item| item.bytes)
            .sum()
    }

    pub fn rule_bytes(&self, rule: &str) -> u64 {
        self.found
            .get(rule)
            .map(|found| found.items.iter().map(|item| item.bytes).sum())
            .unwrap_or_default()
    }
}

enum Job {
    Scan,
    Nuke {
        rule: &'static Rule,
        asked: Vec<Asked>,
        limit: Limit,
    },
}

// What made the items old in the list in which the person ticked them.
#[derive(Clone, Copy)]
struct Limit {
    age: Option<Duration>,
    /// The time of the scan from which the ages count. What gets old after it
    /// was not in the list.
    at: Option<SystemTime>,
}

/// An item that the person asked to delete, as the window showed it.
struct Asked {
    id: String,
    /// The window said that the item holds work without a copy.
    saves: bool,
    /// The file, when the item is one.
    seen: Option<Stamp>,
    /// The window said that something uses the item, and the person ticked
    /// it.
    force: bool,
}

impl Asked {
    fn new(item: &Item) -> Self {
        Self {
            id: item.id.clone(),
            saves: item.saves,
            seen: stamp(item),
            force: item.in_use.is_some(),
        }
    }
}

// Drops the tick of each row that now stands for other entries than the ones
// ticked by the person.
fn forget_grown(ticks: &mut BTreeMap<String, bool>, before: &[Item], after: &[Item]) {
    for item in after {
        let old = before.iter().find(|old| old.id == item.id);
        // The output of a build folder is the same thing after each build.
        if item.action.build_folder().is_none()
            && old.is_some_and(|old| old.paths != item.paths)
            && ticks.get(&item.id) == Some(&true)
        {
            ticks.remove(&item.id);
        }
    }
}

fn stamp(item: &Item) -> Option<Stamp> {
    match item.action {
        Action::RemoveFile { seen, .. } => Some(seen),
        _ => None,
    }
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    /// A worker thread takes jobs from the queue.
    working: bool,
}

pub struct Store {
    state: MutableStateFlow<AppState>,
    rules: &'static [Rule],
    queue: Mutex<Queue>,
}

// The window gets the progress of a delete at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

impl Store {
    pub fn new() -> Self {
        Self::with_rules(rules::active())
    }

    /// A store that scans and deletes with `rules` only.
    pub fn with_rules(rules: &'static [Rule]) -> Self {
        Self {
            state: MutableStateFlow::new(AppState::new()),
            rules,
            queue: Mutex::new(Queue::default()),
        }
    }

    pub fn rules(&self) -> &'static [Rule] {
        self.rules
    }

    pub fn state(&self) -> StateFlow<AppState> {
        self.state.as_state_flow()
    }

    pub fn tick(&self, id: &str, ticked: bool) {
        self.state.update(|state| {
            let mut next = state.clone();
            next.set_tick(id, ticked);
            next
        });
    }

    /// Ticks or unticks every free item of `rule`. The person ticks each big
    /// file, each program and each item in use by itself.
    pub fn tick_all(&self, rule: &str, ticked: bool) {
        if ticked
            && self
                .rules
                .iter()
                .any(|one| one.id == rule && one.one_by_one())
        {
            return;
        }
        self.state.update(|state| {
            let mut next = state.clone();
            if let Some(found) = state.found.get(rule) {
                for item in &found.items {
                    if !ticked || item.held().is_none() {
                        next.set_tick(&item.id, ticked);
                    }
                }
            }
            next
        });
    }

    /// Sets the age from which things count as old, or gives each rule its own
    /// limit back. The cards change at once: a scan keeps items of any age.
    pub fn set_age(&self, age: Option<Duration>) {
        if self.state.value().age() == age {
            return;
        }
        self.state.update(|state| {
            let mut next = state.clone();
            next.history.old_after = age.map(|age| age.as_secs());
            for rule in self.rules {
                if let (Keeps::Young(_), Some(found)) = (rule.keeps, next.found.get_mut(rule.id)) {
                    let before = std::mem::take(&mut found.items);
                    found.relist(rule, age);
                    forget_grown(&mut next.ticks, &before, &found.items);
                }
            }
            next
        });
        self.state.value().history.save();
    }

    pub fn dismiss_message(&self) {
        self.state.update(|state| AppState {
            message: None,
            ..state.clone()
        });
    }

    /// Scans every rule. A scan that runs or waits already takes this
    /// request; a delete that runs finishes first.
    pub fn scan(self: &Arc<Self>) {
        let mut queue = self.lock();
        if queue.jobs.iter().any(|job| matches!(job, Job::Scan)) || self.state.value().scanning {
            return;
        }
        queue.jobs.push_back(Job::Scan);
        let waits = queue.working;
        self.state.update(|state| AppState {
            scan_waits: waits,
            ..state.clone()
        });
        self.start(&mut queue);
    }

    /// Deletes the ticked free items of `rule`. The delete waits in the
    /// queue while a scan or another delete runs. Just before it runs, the
    /// rule is scanned once more and an item that came into use since the
    /// window showed it stays. The rule is scanned again after the delete.
    pub fn nuke(self: &Arc<Self>, rule_id: &str) {
        let Some(rule) = self.rules.iter().find(|rule| rule.id == rule_id) else {
            return;
        };
        let state = self.state.value();
        let limit = Limit {
            age: state.age(),
            at: state.found.get(rule.id).and_then(|found| found.at),
        };
        let asked: Vec<Asked> = state.chosen(rule.id).into_iter().map(Asked::new).collect();
        if asked.is_empty() {
            return;
        }
        let mut queue = self.lock();
        let queued = queue.jobs.iter_mut().find_map(|job| match job {
            Job::Nuke {
                rule: queued,
                asked,
                limit,
            } if queued.id == rule.id => Some((asked, limit)),
            _ => None,
        });
        match queued {
            Some((queued, old)) => (*queued, *old) = (asked, limit),
            None => queue.jobs.push_back(Job::Nuke { rule, asked, limit }),
        }
        self.state.update(|state| {
            let mut next = state.clone();
            if !next.waiting.contains(&rule.id) {
                next.waiting.push(rule.id);
            }
            next
        });
        self.start(&mut queue);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // Starts the worker thread unless it runs already.
    fn start(self: &Arc<Self>, queue: &mut Queue) {
        if queue.working {
            return;
        }
        queue.working = true;
        let store = Arc::clone(self);
        std::thread::spawn(move || store.work());
    }

    // Runs the jobs of the queue until it is empty.
    fn work(self: &Arc<Self>) {
        loop {
            let job = {
                let mut queue = self.lock();
                match queue.jobs.pop_front() {
                    Some(job) => job,
                    None => {
                        queue.working = false;
                        return;
                    }
                }
            };
            match job {
                Job::Scan => self.run_scan(),
                Job::Nuke { rule, asked, limit } => self.run_nuke(rule, &asked, limit),
            }
        }
    }

    fn run_scan(self: &Arc<Self>) {
        let running = self.state.value().walking;
        let walks: Vec<&'static Rule> = self
            .rules
            .iter()
            .filter(|rule| rule.beside() && !running.contains(rule.id))
            .collect();
        self.state.update(|state| {
            let mut next = state.clone();
            next.scanning = true;
            next.scan_waits = false;
            next.walking.extend(walks.iter().map(|rule| rule.id));
            for found in next.found.values_mut() {
                found.done = false;
            }
            next
        });
        let env = Arc::new(Env::read());
        for rule in walks {
            let (store, env) = (Arc::clone(self), Arc::clone(&env));
            std::thread::spawn(move || store.walk(rule, &env));
        }
        std::thread::scope(|scope| {
            for rule in self.rules.iter().filter(|rule| !rule.beside()) {
                let env = &env;
                scope.spawn(move || self.post(rule, env, scan(rule, env)));
            }
        });
        self.state.update(|state| {
            let mut next = state.clone();
            next.scanning = false;
            next.scanned_at = Some(SystemTime::now());
            next.disk = fsutil::disk();
            next.swap = system::swap(SystemTime::now());
            next.history.save();
            next
        });
    }

    // Finds the items of `rule` beside the queue. A delete can run at the same
    // time, so what went away meanwhile gets no row.
    fn walk(&self, rule: &'static Rule, env: &Env) {
        let mut scanned = scan(rule, env);
        scanned.retain(|item| {
            item.paths
                .iter()
                .all(|path| path.symlink_metadata().is_ok())
        });
        self.post(rule, env, scanned);
        self.state.update(|state| {
            let mut next = state.clone();
            next.walking.remove(rule.id);
            next.history.save();
            next
        });
    }

    fn post(&self, rule: &'static Rule, env: &Env, scanned: Vec<Item>) {
        let at = fsutil::unix(SystemTime::now());
        let mut found = Found {
            done: true,
            scanned: Arc::new(scanned),
            at: Some(env.now),
            told: env.told(rule.id),
            ..Found::default()
        };
        self.state.update(|state| {
            let mut next = state.clone();
            found.relist(rule, next.age());
            let bytes = found.items.iter().map(|item| item.bytes).sum();
            next.history.record_scan(rule.id, bytes, at);
            next.found.insert(rule.id, found.clone());
            next.settle_forced(rule.id);
            next
        });
    }

    fn set_running(&self, rule: &'static str, step: Step, progress: &Progress) {
        self.state.update(|state| {
            let mut next = state.clone();
            next.waiting.retain(|waiting| *waiting != rule);
            next.running = Some(Running {
                rule,
                step,
                progress: progress.clone(),
            });
            next
        });
    }

    // Scans `rule` again around a delete.
    fn scan_again(&self, rule: &'static Rule, env: &Env) -> Vec<Item> {
        // The person chose these programs. One that is calm at this moment is
        // still the one to stop.
        if rule.programs() {
            let found = self.state.value().found.get(rule.id).cloned();
            return programs::running(&found.unwrap_or_default().scanned);
        }
        if !rule.beside() {
            return scan(rule, env);
        }
        let found = self.state.value().found.get(rule.id).cloned();
        look_again(rule, env, &found.unwrap_or_default().scanned)
    }

    fn run_nuke(&self, rule: &'static Rule, asked: &[Asked], limit: Limit) {
        let mut progress = Progress {
            items: asked.len(),
            ..Progress::default()
        };
        self.set_running(rule.id, Step::Checking, &progress);
        let env = Env::read();
        let scanned = self.scan_again(rule, &env);
        let (items, stayed, gone) = pick(rule, asked, &scanned, env.now, limit);
        progress.items = items.len();
        progress.total = items.iter().map(|item| item.bytes).sum();
        self.set_running(rule.id, Step::Deleting, &progress);
        let before = fsutil::disk().free;
        let mut posted = Instant::now();
        let outcome = nuke::nuke(&items, &patch::folder(), &mut |now| {
            if posted.elapsed() >= PROGRESS_EVERY {
                posted = Instant::now();
                self.set_running(rule.id, Step::Deleting, now);
            }
        });
        progress.item = items.len();
        progress.freed = outcome.freed;
        self.set_running(rule.id, Step::Measuring, &progress);
        let env = Env::read();
        let mut found = Found {
            done: true,
            scanned: Arc::new(self.scan_again(rule, &env)),
            at: Some(env.now),
            told: self
                .state
                .value()
                .found
                .get(rule.id)
                .map(|found| found.told.iter().map(files::told_again).collect())
                .unwrap_or_default(),
            ..Found::default()
        };
        let after = fsutil::disk().free;
        let done = Done {
            asked: asked.len(),
            deleted: outcome.deleted,
            freed: outcome.freed,
            gone,
            stayed,
            errors: outcome.errors,
            saved: outcome.saved,
        };
        log::info!(
            "cransweep: {} The disk shows {} more free space. Stayed: {:?}. Failed: {:?}. Saved: {:?}",
            done.summary(rule),
            fsutil::bytes(after.saturating_sub(before)),
            done.stayed,
            done.errors,
            done.saved
        );
        self.state.update(|state| {
            let mut next = state.clone();
            found.relist(rule, next.age());
            found.done = !next.walking.contains(rule.id);
            let left = found.items.iter().map(|item| item.bytes).sum();
            next.history.record_nuke(
                rule.id,
                outcome.freed,
                left,
                fsutil::unix(SystemTime::now()),
            );
            next.found.insert(rule.id, found.clone());
            // A new build makes the folder again. Its delete needs a new tick.
            for asked in asked {
                next.forced.remove(&asked.id);
            }
            next.settle_forced(rule.id);
            next.running = None;
            next.disk = fsutil::disk();
            next.message = Some(Message {
                text: done.summary(rule),
                ok: done.ok(),
            });
            next.done.insert(rule.id, done.clone());
            next.history.save();
            next
        });
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

// The items of `scanned` that a delete of the items `asked` may delete, then a
// line for each one that stays, then the number of those that are gone.
fn pick(
    rule: &Rule,
    asked: &[Asked],
    scanned: &[Item],
    now: SystemTime,
    limit: Limit,
) -> (Vec<Item>, Vec<String>, usize) {
    let fresh = rule.listed(scanned, limit.at.unwrap_or(now), limit.age);
    still_free(asked, fresh, |id| {
        let young = scanned
            .iter()
            .find(|item| item.id == id)
            .and_then(|item| item.newest)
            .map(|newest| rules::changed(now, newest));
        // The folder of old builds stays when they go.
        let there = rule.id != rules::OLD_BUILDS
            && Path::new(path_of(id)).is_absolute()
            && Path::new(path_of(id)).symlink_metadata().is_ok();
        young.or_else(|| there.then(|| "the scan does not list it any more".to_owned()))
    })
}

fn path_of(id: &str) -> &str {
    id.split_once(':').map_or(id, |(_, path)| path)
}

// The items of `fresh` that the person asked to delete and that are still as
// the window showed them, then a line for each one that stays, then the number
// of those that are gone. `there` says why an item has no row any more, when it
// is still there.
fn still_free(
    asked: &[Asked],
    mut fresh: Vec<Item>,
    there: impl Fn(&str) -> Option<String>,
) -> (Vec<Item>, Vec<String>, usize) {
    let mut stayed = Vec::new();
    let mut gone = 0;
    for Asked {
        id,
        saves,
        seen,
        force,
    } in asked
    {
        match fresh.iter_mut().find(|item| &item.id == id) {
            Some(item) => {
                if *seen != stamp(item) {
                    item.busy
                        .get_or_insert_with(|| "it is not the file of the scan".to_owned());
                }
                if item.saves && !saves {
                    item.busy
                        .get_or_insert_with(|| "it has new work without a copy".to_owned());
                }
                let held = if *force {
                    item.busy.as_deref()
                } else {
                    item.held()
                };
                if let Some(reason) = held {
                    stayed.push(format!("{}: {reason}", item.label));
                }
            }
            None => match there(id) {
                Some(reason) => stayed.push(format!("{}: {reason}", path_of(id))),
                None => gone += 1,
            },
        }
    }
    fresh.retain(|item| {
        item.busy.is_none()
            && asked
                .iter()
                .any(|asked| asked.id == item.id && (asked.force || item.in_use.is_none()))
    });
    (fresh, stayed, gone)
}

/// The items of `rule` as its card lists them, the largest first. `age` is the
/// limit that the slider sets.
pub fn scan_rule(rule: &Rule, env: &Env, age: Option<Duration>) -> Vec<Item> {
    rule.listed(&scan(rule, env), env.now, age)
}

// Finds and measures the items of `rule`, of any age.
fn scan(rule: &Rule, env: &Env) -> Vec<Item> {
    let found = (rule.find)(env);
    if rule.files() {
        return files::look_again(env, &found);
    }
    check_all(rule, env, &found)
}

// The items `known` of a rule that walks beside the queue, as they are now. A
// walk of a disk can take minutes, so only the known paths are read.
fn look_again(rule: &Rule, env: &Env, known: &[Item]) -> Vec<Item> {
    if rule.files() {
        return files::look_again(env, known);
    }
    let folders: BTreeSet<&Path> = known
        .iter()
        .filter_map(|item| item.action.build_folder())
        .collect();
    let folders: Vec<PathBuf> = folders.into_iter().map(Path::to_path_buf).collect();
    check_all(rule, env, &rules::disk_build_rows(env, &folders))
}

fn check_all(rule: &Rule, env: &Env, found: &[Item]) -> Vec<Item> {
    fsutil::parallel(found, |item| check(rule, env, item.clone()))
}

// Measures `item` and says why it stays, when it does.
pub(crate) fn check(rule: &Rule, env: &Env, mut item: Item) -> Item {
    if item.paths.is_empty() {
        return item;
    }
    let mut size = fsutil::Size::default();
    for path in &item.paths {
        size.add(env.measure(path));
    }
    item.bytes = size.bytes;
    item.newest = size.newest;
    if let Some(mount) = size.mount {
        let mount = fsutil::tilde(&mount);
        item = item.busy(Some(format!("another disk is mounted at {mount}")));
    }
    // A change after the start of the scan is newer than `env.now`.
    if let (Keeps::InUse(limit), Some(newest)) = (rule.keeps, item.newest)
        && fsutil::younger(env.now, newest, limit)
    {
        let reason = Some(rules::changed(env.now, newest));
        item = if item.action.build_folder().is_some() {
            item.in_use(reason)
        } else {
            item.busy(reason)
        };
    }
    if !rule.asks_git || item.busy.is_some() || item.bytes < rule.min_bytes {
        return item;
    }
    let kept = match &item.action {
        Action::RemoveClone { kept, .. } => Some(kept.clone()),
        _ => None,
    };
    for path in item.paths.clone() {
        let mut review = checkout::review(&path, &size.repositories, kept.as_deref());
        let saves = matches!(
            item.action,
            Action::RemoveWorktree { .. } | Action::RemoveClone { .. }
        );
        if review.blocker.is_none() && !review.unsaved.is_empty() && !saves {
            review.blocker = Some(review.reasons());
        }
        if review.blocker.is_some() {
            // The item stays, so no patch gets written.
            review.unsaved.clear();
        }
        item.saves |= !review.unsaved.is_empty();
        if let Some(files) = review.note() {
            item.note = Some(match item.note.take() {
                Some(note) => format!("{note} {files}"),
                None => files,
            });
            item.optional = true;
        }
        item = item.busy(review.blocker);
    }
    item
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Category;
    use std::path::Path;

    fn state(items: Vec<Item>) -> AppState {
        let mut state = AppState {
            history: History::default(),
            ..AppState::new()
        };
        for item in items {
            let rule = if item.id.starts_with("builds") {
                "builds"
            } else {
                "worktrees"
            };
            state.found.entry(rule).or_default().items.push(item);
        }
        state
    }

    fn item(rule: &str, path: &str, bytes: u64) -> Item {
        let mut item = Item::new(
            rule,
            path,
            path,
            Action::Remove(vec![Path::new(path).to_path_buf()]),
        );
        item.bytes = bytes;
        item
    }

    #[test]
    fn a_change_during_the_scan_keeps_the_item() {
        fn find(_: &Env) -> Vec<Item> {
            let file =
                std::env::temp_dir().join(format!("cransweep-during-scan-{}", std::process::id()));
            std::fs::write(&file, b"new").unwrap();
            vec![Item::new("test", "key", "test", Action::Remove(vec![file]))]
        }
        let rule = Rule {
            id: "test",
            title: "Test",
            category: Category::Builds,
            icon: "",
            about: "",
            keeps: Keeps::InUse(Duration::from_secs(60)),
            min_bytes: 0,
            asks_git: false,
            find,
        };
        let mut env = Env::read();
        env.now = SystemTime::now() - Duration::from_secs(5);
        let items = scan_rule(&rule, &env, None);
        assert_eq!(items[0].busy.as_deref(), Some("changed just now"));
        std::fs::remove_file(&items[0].paths[0]).unwrap();
    }

    #[test]
    fn optional_items_wait_for_a_tick() {
        let optional = item("worktrees", "/a/tree", 5).optional(true);
        let mut state = state(vec![item("worktrees", "/a/other", 3), optional.clone()]);
        assert_eq!(state.chosen_bytes("worktrees"), 3);
        state.ticks.insert(optional.id.clone(), true);
        assert_eq!(state.chosen_bytes("worktrees"), 8);
        state.ticks.insert(optional.id.clone(), false);
        assert_eq!(state.chosen_bytes("worktrees"), 3);
        assert!(!state.ticked(&optional.busy(Some("busy".into()))));
    }

    #[test]
    fn work_that_came_after_the_question_keeps_the_item() {
        let mut fresh = vec![
            item("worktrees", "/a/told", 5),
            item("worktrees", "/a/new", 5),
            item("worktrees", "/a/clean", 5),
            item("worktrees", "/a/other", 5),
        ];
        fresh[0].saves = true;
        fresh[1].saves = true;
        let asked = [
            ("told", true),
            ("new", false),
            ("clean", false),
            ("gone", false),
        ]
        .map(|(name, saves)| Asked {
            id: format!("worktrees:/a/{name}"),
            saves,
            seen: None,
            force: false,
        });
        let (free, stayed, gone) = still_free(&asked, fresh, |_| None);
        let free: Vec<&str> = free.iter().map(|item| item.label.as_str()).collect();
        assert_eq!(free, ["/a/told", "/a/clean"]);
        assert_eq!(stayed, ["/a/new: it has new work without a copy"]);
        assert_eq!(gone, 1);
    }

    fn build(path: &str, bytes: u64) -> Item {
        let folder = PathBuf::from(path);
        let parts = vec![folder.clone()];
        let mut item = Item::new("builds", path, path, Action::RemoveBuild { folder, parts });
        item.bytes = bytes;
        item
    }

    #[test]
    fn an_item_in_use_goes_only_after_a_tick_of_its_own() {
        let used = |path: &str| build(path, 5).in_use(Some("zsh uses it".to_owned()));
        let list = |items: Vec<Item>| Found {
            items,
            ..Found::default()
        };
        let mut state = state(vec![build("/a/one/target", 3).optional(true)]);
        let (one, two) = ("builds:/a/one/target", "builds:/a/two/target");
        // A tick from the time before the use does not force the delete.
        state.set_tick(one, true);
        assert_eq!(state.chosen_bytes("builds"), 3);
        let found = list(vec![
            used("/a/one/target").optional(true),
            used("/a/two/target"),
        ]);
        state.found.insert("builds", found.clone());
        state.settle_forced("builds");
        assert_eq!(state.chosen_bytes("builds"), 0);
        state.set_tick(two, true);
        state.settle_forced("builds");
        state.settle_forced("worktrees");
        assert_eq!(state.chosen_bytes("builds"), 5);
        assert_eq!(state.reclaimable(), 5);
        let asked = Asked::new(state.chosen("builds")[0]);
        assert!(asked.force);
        state.set_tick(two, false);
        assert_eq!(state.chosen_bytes("builds"), 0);
        // A forced item that gets free keeps the tick, and no later use passes
        // for forced.
        state.set_tick(one, true);
        let free = list(vec![build("/a/one/target", 3).optional(true)]);
        state.found.insert("builds", free);
        state.settle_forced("builds");
        assert_eq!(state.chosen_bytes("builds"), 3);
        state.found.insert("builds", found);
        state.settle_forced("builds");
        assert_eq!(state.chosen_bytes("builds"), 0);
        // A folder that went and came back needs a new tick too.
        state.set_tick(two, true);
        let found = state.found.insert("builds", list(Vec::new())).unwrap();
        state.settle_forced("builds");
        state.found.insert("builds", found);
        assert_eq!(state.chosen_bytes("builds"), 0);
        // Nothing forces a hard reason.
        state.set_tick(two, true);
        let item = used("/a/two/target");
        assert!(state.ticked(&item));
        assert!(!state.ticked(&item.busy(Some("another disk is mounted".to_owned()))));
    }

    #[test]
    fn a_delete_takes_an_item_in_use_only_when_it_was_forced() {
        let used = |path: &str| build(path, 5).in_use(Some("cargo uses it".to_owned()));
        let fresh = || {
            let held = used("/a/held").busy(Some("it holds 1 stash".to_owned()));
            vec![used("/a/forced"), used("/a/later"), held]
        };
        let asked = [("forced", true), ("later", false), ("held", true)].map(|(name, force)| {
            let id = format!("builds:/a/{name}");
            Asked {
                id,
                saves: false,
                seen: None,
                force,
            }
        });
        let (items, stayed, gone) = still_free(&asked, fresh(), |_| None);
        let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
        assert_eq!((labels, gone), (vec!["/a/forced"], 0));
        assert_eq!(
            stayed,
            ["/a/later: cargo uses it", "/a/held: it holds 1 stash"]
        );
    }

    #[test]
    fn work_without_a_copy_holds_a_build_folder_in_use() {
        let fixture = checkout::tests::Fixture::new("forced-work");
        let target = fixture.root.join("code/host/target");
        let inner = target.join("copy");
        std::fs::create_dir_all(&inner).unwrap();
        // A smaller folder has no row, so nobody asks git about it.
        std::fs::write(target.join("app"), vec![1; 11_000_000]).unwrap();
        checkout::tests::run(&inner, &["init", "-q"]);
        std::fs::write(inner.join("new.rs"), b"only here").unwrap();
        checkout::tests::run(&inner, &["add", "."]);
        checkout::tests::commit(&inner, "only here");
        let item = build(&target.to_string_lossy(), 0).in_use(Some("zsh uses it".to_owned()));
        let env = Env::read();
        let item = check(rules::rule("builds").unwrap(), &env, item);
        assert!(item.bytes > 0 && item.in_use.is_some());
        assert!(item.busy.is_some(), "{item:?}");
    }

    // Each card has its own limit.
    const OWN: Limit = Limit {
        at: None,
        age: None,
    };

    #[test]
    fn what_another_delete_took_is_no_problem() {
        let root = std::env::temp_dir().join(format!("cransweep-gone-{}", std::process::id()));
        let target = root.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let asked = |rule: &str, path: &Path| Asked {
            id: format!("{rule}:{}", path.display()),
            saves: false,
            seen: None,
            force: false,
        };
        let now = SystemTime::now();
        // The builds that `cargo-seed` took from a folder that stays, then
        // those of a folder that the card before this one took.
        let rule = rules::rule("old-builds").unwrap();
        let both = [
            asked("old-builds", &target),
            asked("old-builds", &root.join("a/target")),
        ];
        let (items, stayed, gone) = pick(rule, &both, &[], now, OWN);
        assert_eq!((items.len(), stayed.len(), gone), (0, 0, 2));
        let done = Done {
            asked: 3,
            deleted: 1,
            freed: 0,
            gone,
            stayed,
            errors: Vec::new(),
            saved: Vec::new(),
        };
        assert!(done.ok());
        assert_eq!(
            done.summary(rules::rule(rules::OLD_BUILDS).unwrap()),
            "Old builds in build folders: deleted 1 of 3, 0 B freed. 2 were gone already."
        );
        // A build folder that is still there did not go.
        let rule = rules::rule("builds").unwrap();
        let both = [
            asked("builds", &target),
            asked("builds", &root.join("a/target")),
        ];
        let (_, stayed, gone) = pick(rule, &both, &[], now, OWN);
        assert_eq!(gone, 1);
        assert!(stayed.len() == 1 && stayed[0].ends_with("does not list it any more"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    // Entries of a temporary folder that share one row, by minutes of age.
    fn entries(now: SystemTime, ages: &[u64]) -> Vec<Item> {
        ages.iter()
            .map(|minutes| {
                let path = PathBuf::from(format!("/a/{minutes}"));
                let id = path.to_string_lossy().into_owned();
                let mut entry = Item::new("temp-files", &id, &id, Action::Remove(vec![path]));
                entry.paths = vec![PathBuf::from(id)];
                entry.bytes = 10_000_000;
                entry.newest = Some(now - Duration::from_secs(minutes * 60));
                entry.loose = true;
                entry
            })
            .collect()
    }

    #[test]
    fn a_delete_takes_only_what_was_old_at_the_scan() {
        let rule = rules::rule("temp-files").unwrap();
        let scan = SystemTime::now();
        let scanned = entries(scan, &[600, 50]);
        let hour = Some(Duration::from_secs(3_600));
        let shown = rule.listed(&scanned, scan, hour);
        assert_eq!(shown[0].paths, [Path::new("/a/600")]);
        let asked: Vec<Asked> = shown.iter().map(Asked::new).collect();
        // The delete runs when the second entry passed the limit too.
        let later = scan + Duration::from_secs(1_200);
        let limit = Limit {
            age: hour,
            at: Some(scan),
        };
        let (items, stayed, _) = pick(rule, &asked, &scanned, later, limit);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].paths, [Path::new("/a/600")]);
        assert!(stayed.is_empty(), "{stayed:?}");
    }

    #[test]
    fn a_tick_does_not_pass_to_entries_that_the_slider_adds() {
        let rule = rules::rule("temp-files").unwrap();
        let now = SystemTime::now();
        let scanned = entries(now, &[600, 50]);
        let list =
            |minutes: u64| rule.listed(&scanned, now, Some(Duration::from_secs(minutes * 60)));
        let (hour, half) = (list(60), list(30));
        assert_eq!(hour[0].id, half[0].id);
        let mut ticks = BTreeMap::from([(hour[0].id.clone(), true)]);
        forget_grown(&mut ticks, &hour, &hour);
        assert_eq!(ticks.len(), 1);
        forget_grown(&mut ticks, &hour, &half);
        assert!(ticks.is_empty());
    }

    #[test]
    fn a_build_folder_in_a_chosen_worktree_counts_once() {
        let tree = item("worktrees", "/a/tree", 10);
        let mut state = state(vec![
            tree.clone(),
            item("builds", "/a/tree/target", 7),
            item("builds", "/a/tree2/target", 2),
        ]);
        assert_eq!(state.reclaimable(), 12);
        state.ticks.insert(tree.id, false);
        assert_eq!(state.reclaimable(), 9);
        // The old builds in a build folder that goes, and those in another one.
        let old = |target: &str, bytes: u64| {
            let path = Path::new(target).to_path_buf();
            let mut old = Item::new(
                "old-builds",
                target,
                target,
                Action::RemoveOldBuilds { path },
            );
            old.bytes = bytes;
            old
        };
        state.found.insert(
            "old-builds",
            Found {
                items: vec![old("/a/tree2/target", 1), old("/a/busy/target", 5)],
                ..Found::default()
            },
        );
        assert_eq!(state.reclaimable(), 14);
        // A folder whose results stay lists its parts.
        let parts = vec![PathBuf::from("/a/busy/target/debug")];
        let folder = PathBuf::from("/a/busy/target");
        let mut split = Item::new(
            "builds",
            "/a/busy/target",
            "busy",
            Action::RemoveBuild { folder, parts },
        );
        split.bytes = 20;
        state.found.get_mut("builds").unwrap().items.push(split);
        assert_eq!(state.reclaimable(), 29);
    }
}

//! Programs that nobody needs any more or that use too much: those that run on
//! although their file is gone, and those that keep a processor or much memory
//! for long. The person ticks each one by itself, and a stop only asks the
//! program to quit.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::fsutil::bytes;
use crate::model::{Action, Item};
use crate::rules::Env;
use crate::system;

pub const LEFT: &str = "leftover-programs";
pub const HUNGRY: &str = "hungry-programs";

/// A program that runs now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Program {
    pub pid: u32,
    pub parent: u32,
    /// When it started, in the units of the system. It tells the program from
    /// a later one with the same number. `None` when the system does not tell
    /// it: macOS keeps it for the programs of other users.
    pub started: Option<u64>,
    /// How long it runs.
    pub runs: Duration,
    /// The processor time that it used since its start.
    pub cpu: Duration,
    /// Its memory in bytes, also the part that the system compressed or moved
    /// to swap, when the system tells it.
    pub memory: u64,
    pub name: String,
    pub command: String,
    /// It runs as this user.
    pub own: bool,
    /// The session of the person or the system needs it.
    pub system: bool,
    /// Its file was deleted.
    pub file_gone: bool,
}

/// Swap files that take space of the disk.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Swap {
    pub bytes: u64,
    /// How long the computer runs without a restart.
    pub runs: Duration,
}

// Some programs start helpers from a file that goes at once, and an update
// replaces the files of programs that restart a moment later.
const LEFT_AFTER: Duration = Duration::from_secs(3_600);
// An app starts its crash reporter in its first seconds.
const HELPER_AFTER: Duration = Duration::from_secs(10);
// A build, a test and the start of an app need much for minutes.
const HUNGRY_AFTER: Duration = Duration::from_secs(3_600);
// The part of one processor core that counts as busy.
const BUSY: f64 = 0.8;
// A program must be busy in each of the gaps. A short burst has an end in one.
const GAP: Duration = Duration::from_secs(3);
const GAPS: usize = 2;
// A program with less memory has no row on a computer of any size. On a large
// one the limit is a part of its memory.
const MUCH_MEMORY: u64 = 4_000_000_000;
const MEMORY_PART: u64 = 8;
// Swap files below this size have no line.
const MUCH_SWAP: u64 = 4_000_000_000;
// The letters of a command that a row shows.
const SHOWN: usize = 160;

/// The programs that run on although their file is gone.
pub fn leftovers(env: &Env) -> Vec<Item> {
    // Without the list of services each one would look forgotten.
    let Some(services) = system::services() else {
        return Vec::new();
    };
    left(&now(env), &services, std::process::id())
}

/// The programs that keep a processor core or much memory for long.
pub fn hungry(env: &Env) -> Vec<Item> {
    let mut reads = vec![(Instant::now(), now(env))];
    for _ in 0..GAPS {
        std::thread::sleep(GAP);
        reads.push((Instant::now(), now(env)));
    }
    greedy(&reads, system::memory(), std::process::id())
}

/// The items of `known` whose program still runs.
pub fn running(known: &[Item]) -> Vec<Item> {
    known
        .iter()
        .filter(|item| match item.action {
            Action::Stop { pid, started } => system::started(pid) == Some(started),
            _ => true,
        })
        .cloned()
        .collect()
}

/// The line about the swap files, when they are large.
pub fn swap_line(swap: Option<Swap>) -> Option<String> {
    let swap = swap.filter(|swap| swap.bytes >= MUCH_SWAP)?;
    Some(format!(
        "Swap files take {} of this disk, as programs used more memory than this {} has. A \
         restart gives the space back. The last one was {} ago.",
        bytes(swap.bytes),
        system::COMPUTER,
        words(swap.runs)
    ))
}

// The programs at this moment. The robots stop programs, so their window shows
// only those that they started. $CRANSWEEP_PROGRAMS has the first letters of
// their names. The app that people get has no such switch.
#[cfg(not(feature = "robot"))]
fn now(_env: &Env) -> Vec<Program> {
    system::programs()
}

#[cfg(feature = "robot")]
fn now(env: &Env) -> Vec<Program> {
    let mut programs = system::programs();
    if let Ok(name) = std::env::var("CRANSWEEP_PROGRAMS") {
        programs.retain(|program| program.name.starts_with(&name));
    }
    let later = env.now.duration_since(std::time::SystemTime::now());
    for program in &mut programs {
        program.runs += later.clone().unwrap_or_default();
    }
    programs
}

// The items for the programs of this person whose file is gone and that
// nothing looks after: what started them has ended, and no service manager
// keeps them.
fn left(programs: &[Program], services: &HashSet<u32>, me: u32) -> Vec<Item> {
    let family = ancestors(programs, me);
    programs
        .iter()
        .filter(|program| {
            program.own
                && program.file_gone
                && !program.system
                && program.runs >= LEFT_AFTER
                && orphan(programs, program)
                && !services.contains(&program.pid)
                && !helps(programs, services, program)
                && !family.contains(&program.pid)
        })
        .filter_map(|program| {
            let note = format!(
                "Its file is deleted. It runs for {} and used {} of processor time.",
                words(program.runs),
                words(program.cpu)
            );
            item(LEFT, program, note)
        })
        .collect()
}

// The items for the programs that were busy in all gaps between `reads`, or
// that hold much of the memory `all` of this computer.
fn greedy(reads: &[(Instant, Vec<Program>)], all: u64, me: u32) -> Vec<Item> {
    let Some((_, last)) = reads.last() else {
        return Vec::new();
    };
    let family = ancestors(last, me);
    let limit = MUCH_MEMORY.max(all / MEMORY_PART);
    last.iter()
        .filter(|program| program.runs >= HUNGRY_AFTER && program.pid != me)
        .filter_map(|program| {
            let busy = least_busy(reads, program).filter(|share| *share >= BUSY);
            let large = program.memory >= limit;
            let mut note = Vec::new();
            if let Some(share) = busy {
                note.push(format!(
                    "It keeps {:.0}% of a processor core busy now.",
                    share * 100.0
                ));
            }
            if large {
                note.push(format!(
                    "It holds {} of the {} of memory.",
                    bytes(program.memory),
                    bytes(all)
                ));
            }
            if note.is_empty() {
                return None;
            }
            note.push(format!(
                "It runs for {} and used {} of processor time.",
                words(program.runs),
                words(program.cpu)
            ));
            let reason = if !program.own {
                Some("it runs as another user, such as the system")
            } else if program.system {
                Some("your session needs it")
            } else if family.contains(&program.pid) {
                Some("Cransweep runs in it")
            } else {
                None
            };
            if let Some(hint) = system::fresh_start(&program.name) {
                note.push(hint.to_owned());
            }
            item(HUNGRY, program, note.join(" "))
                .map(|item| item.busy(reason.map(ToOwned::to_owned)))
        })
        .collect()
}

// The part of a core that `program` used in the calmest gap between `reads`.
fn least_busy(reads: &[(Instant, Vec<Program>)], program: &Program) -> Option<f64> {
    let shares: Option<Vec<f64>> = reads
        .windows(2)
        .map(|pair| {
            let used = |read: &[Program]| {
                read.iter()
                    .find(|other| other.pid == program.pid && other.started == program.started)
                    .map(|other| other.cpu)
            };
            let used = used(&pair[1].1)?.checked_sub(used(&pair[0].1)?)?;
            let passed = pair[1].0.duration_since(pair[0].0);
            (!passed.is_zero()).then(|| used.as_secs_f64() / passed.as_secs_f64())
        })
        .collect();
    shares?.into_iter().reduce(f64::min)
}

// A program without a start that the system tells can't be stopped, so it has
// a row only to inform.
fn item(rule: &str, program: &Program, note: String) -> Option<Item> {
    let app = app(&program.command).filter(|app| *app != program.name);
    let label = match app {
        Some(app) => format!("{}  {app}", program.name),
        None => program.name.clone(),
    };
    if program.started.is_none() && program.own {
        return None;
    }
    let started = program.started.unwrap_or_default();
    let mut item = Item::new(
        rule,
        &format!("{}-{started}", program.pid),
        label,
        Action::Stop {
            pid: program.pid,
            started,
        },
    )
    .with_detail(short(&program.command))
    .with_note(note)
    .optional(true);
    item.memory = program.memory;
    Some(item)
}

// Whether what started `program` has ended: the first process of the system,
// or that of the session, is its parent then.
fn orphan(programs: &[Program], program: &Program) -> bool {
    program.parent <= 1
        || programs.iter().any(|parent| {
            parent.pid == program.parent && parent.parent <= 1 && parent.name == "systemd"
        })
}

// Whether `program` belongs to an app that still runs. A crash reporter has no
// parent from its start, so it looks forgotten after an update of its app.
fn helps(programs: &[Program], services: &HashSet<u32>, program: &Program) -> bool {
    let Some(mine) = bundle(&program.command) else {
        return false;
    };
    programs.iter().any(|app| {
        services.contains(&app.pid)
            && bundle(&app.command) == Some(mine)
            && app
                .runs
                .checked_sub(program.runs)
                .is_some_and(|gap| gap <= HELPER_AFTER)
    })
}

// `me` and the programs in which it runs, such as a terminal.
fn ancestors(programs: &[Program], me: u32) -> HashSet<u32> {
    let mut family = HashSet::new();
    let mut next = Some(me);
    while let Some(pid) = next {
        if !family.insert(pid) {
            break;
        }
        next = programs
            .iter()
            .find(|program| program.pid == pid)
            .map(|program| program.parent);
    }
    family
}

// The path of the app whose bundle has the program of `command`, without its
// ending.
fn bundle(command: &str) -> Option<&str> {
    let (path, _) = command.split_once(".app/")?;
    path.starts_with('/').then_some(path)
}

// The name of that app.
fn app(command: &str) -> Option<&str> {
    let name = bundle(command)?.rsplit('/').next()?;
    (!name.is_empty()).then_some(name)
}

fn short(command: &str) -> String {
    let line = command.replace(['\n', '\t'], " ");
    match line.char_indices().nth(SHOWN) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

// `time` in its largest whole unit.
fn words(time: Duration) -> String {
    let (count, unit) = match time.as_secs() {
        seconds @ 0..60 => (seconds, "second"),
        seconds @ 60..3_600 => (seconds / 60, "minute"),
        seconds @ 3_600..172_800 => (seconds / 3_600, "hour"),
        seconds => (seconds / 86_400, "day"),
    };
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3_600);
    const ME: u32 = 900;

    fn program(pid: u32, name: &str) -> Program {
        Program {
            pid,
            parent: 1,
            started: Some(u64::from(pid) * 10),
            runs: 100 * HOUR,
            cpu: HOUR,
            memory: 5_000_000,
            name: name.to_owned(),
            command: format!("/opt/{name} --run"),
            own: true,
            system: false,
            file_gone: true,
        }
    }

    fn labels(items: &[Item]) -> Vec<&str> {
        items.iter().map(|item| item.label.as_str()).collect()
    }

    #[test]
    fn a_program_without_its_file_and_its_parent_is_left_over() {
        let old = program(10, "old");
        let programs = vec![
            old.clone(),
            Program {
                file_gone: false,
                ..program(11, "installed")
            },
            Program {
                parent: 11,
                ..program(12, "helper-of-installed")
            },
            Program {
                runs: HOUR / 2,
                ..program(13, "young")
            },
            Program {
                own: false,
                ..program(14, "of-another-user")
            },
            Program {
                system: true,
                ..program(15, "session")
            },
            program(16, "service"),
            Program {
                file_gone: false,
                ..program(17, "systemd")
            },
            Program {
                parent: 17,
                ..program(18, "left-to-the-session")
            },
            program(19, "terminal"),
            Program {
                parent: 19,
                ..program(ME, "cransweep")
            },
        ];
        let services = HashSet::from([16]);
        let items = left(&programs, &services, ME);
        assert_eq!(labels(&items), ["old", "left-to-the-session"]);
        let first = &items[0];
        assert!(first.optional && first.busy.is_none());
        assert_eq!((first.bytes, first.memory), (0, old.memory));
        assert_eq!(
            first.action,
            Action::Stop {
                pid: 10,
                started: 100
            }
        );
        assert_eq!(
            first.note.as_deref(),
            Some("Its file is deleted. It runs for 4 days and used 1 hour of processor time.")
        );
    }

    #[test]
    fn the_crash_reporter_of_an_app_that_runs_is_not_left_over() {
        let part = |pid, name: &str, app: &str, runs| Program {
            runs,
            command: format!("/Applications/{app}.app/Contents/{name}"),
            ..program(pid, name)
        };
        let second = Duration::from_secs(1);
        let programs = vec![
            part(20, "Chat", "Chat", 50 * HOUR + 2 * second),
            part(21, "its-reporter", "Chat", 50 * HOUR),
            part(22, "reporter-of-the-last-start", "Chat", 90 * HOUR),
            part(23, "reporter-of-a-later-start", "Chat", 40 * HOUR),
            part(24, "reporter-of-another-app", "Mail", 50 * HOUR),
        ];
        let items = left(&programs, &HashSet::from([20]), ME);
        assert_eq!(
            labels(&items),
            [
                "reporter-of-the-last-start  Chat",
                "reporter-of-a-later-start  Chat",
                "reporter-of-another-app  Mail"
            ]
        );
    }

    // Three reads in which the program used `first` and then `second` seconds
    // of its core.
    fn reads(program: &Program, first: f64, second: f64) -> Vec<(Instant, Vec<Program>)> {
        let start = Instant::now();
        let mut cpu = program.cpu;
        [0.0, first, second]
            .iter()
            .zip([0, 3, 6])
            .map(|(used, at)| {
                cpu += Duration::from_secs_f64(*used);
                let read = Program {
                    cpu,
                    ..program.clone()
                };
                (start + Duration::from_secs(at), vec![read])
            })
            .collect()
    }

    #[test]
    fn a_program_that_stays_busy_has_a_row_and_a_burst_has_none() {
        const GB: u64 = 1_000_000_000;
        let found =
            |program: &Program, first, second| greedy(&reads(program, first, second), 32 * GB, ME);
        let old = program(20, "spins");
        let items = found(&old, 3.0, 2.7);
        assert_eq!(labels(&items), ["spins"]);
        let note = items[0].note.as_deref().unwrap();
        assert!(note.contains("keeps 90% of a processor core"), "{note}");
        assert!(items[0].busy.is_none() && items[0].optional);
        assert!(found(&old, 3.0, 0.3).is_empty());
        assert!(found(&old, 0.3, 3.0).is_empty());
        let young = Program {
            runs: HOUR / 2,
            ..old.clone()
        };
        assert!(found(&young, 3.0, 3.0).is_empty());
        let me = program(ME, "cransweep");
        assert!(found(&me, 3.0, 3.0).is_empty());

        let large = Program {
            memory: 11 * GB,
            ..old.clone()
        };
        let items = found(&large, 0.0, 0.0);
        let note = items[0].note.as_deref().unwrap();
        assert!(note.contains("holds 11.0 GB of the 32.0 GB"), "{note}");
        // A large computer has a higher limit.
        assert!(greedy(&reads(&large, 0.0, 0.0), 128 * GB, ME).is_empty());
    }

    #[test]
    fn a_hungry_program_that_the_person_can_not_stop_stays() {
        let reason = |program: &Program| {
            let items = greedy(&reads(program, 3.0, 3.0), 32_000_000_000, ME);
            items[0].busy.clone().unwrap()
        };
        let root = Program {
            own: false,
            started: None,
            ..program(30, "daemon")
        };
        assert_eq!(reason(&root), "it runs as another user, such as the system");
        let shell = Program {
            system: true,
            ..program(31, "shell")
        };
        assert_eq!(reason(&shell), "your session needs it");
        let terminal = program(32, "terminal");
        let mut reads = reads(&terminal, 3.0, 3.0);
        for (_, read) in &mut reads {
            read.push(Program {
                parent: 32,
                ..program(ME, "cransweep")
            });
        }
        let items = greedy(&reads, 32_000_000_000, ME);
        assert_eq!(items[0].busy.as_deref(), Some("Cransweep runs in it"));
    }

    #[test]
    fn a_new_program_with_the_same_number_is_another_one() {
        let old = program(40, "spins");
        let mut reads = reads(&old, 3.0, 3.0);
        reads[0].1[0].started = Some(1);
        assert!(greedy(&reads, 32_000_000_000, ME).is_empty());
    }

    #[test]
    fn only_large_swap_files_have_a_line() {
        let swap = |bytes| {
            swap_line(Some(Swap {
                bytes,
                runs: 39 * 24 * HOUR,
            }))
        };
        assert_eq!(swap_line(None), None);
        assert_eq!(swap(1_000_000_000), None);
        let line = swap(19_300_000_000).unwrap();
        assert!(line.starts_with("Swap files take 19.3 GB of this disk"));
        assert!(line.ends_with("The last one was 39 days ago."), "{line}");
    }

    #[test]
    fn a_row_names_the_app_and_cuts_a_long_command() {
        let command = "/Applications/Some App.app/Contents/Frameworks/Some Kit/helper --x";
        assert_eq!(app(command), Some("Some App"));
        assert_eq!(app("python run.app/x"), None);
        assert_eq!(app("/usr/bin/python3 run.py"), None);
        let long = "ж".repeat(SHOWN + 5);
        assert_eq!(short(&long).chars().count(), SHOWN + 1);
        assert_eq!(short("a\nb"), "a b");
    }

    // The test below runs a copy of this file with only this test.
    #[test]
    #[ignore = "a helper of the test below"]
    fn sleeps() {
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn the_system_tells_a_real_program_whose_file_is_gone() {
        use std::process::{Command, Stdio};
        let dir = std::env::temp_dir().join(format!("cransweep-left-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("left-over");
        std::fs::copy(std::env::current_exe().unwrap(), &file).unwrap();
        let start = |out: &str| {
            let out = dir.join(out);
            // The shell ends at once, so nothing looks after its child.
            let script = "\"$0\" --ignored --exact programs::tests::sleeps >\"$1\" 2>&1 & echo $!";
            let result = Command::new("sh")
                .args(["-c", script])
                .args([&file, &out])
                .stdin(Stdio::null())
                .output()
                .unwrap();
            // macOS kills a program whose file goes while it starts.
            let begin = Instant::now();
            while !std::fs::read_to_string(&out).is_ok_and(|text| text.contains("running 1 test")) {
                assert!(begin.elapsed() < Duration::from_secs(20), "no start");
                std::thread::sleep(Duration::from_millis(20));
            }
            let text = String::from_utf8(result.stdout).unwrap();
            text.trim().parse::<u32>().unwrap()
        };
        let (pid, other) = (start("1"), start("2"));
        let find = |pid| {
            system::programs()
                .into_iter()
                .find(|program| program.pid == pid)
        };
        let wait = |ready: &dyn Fn(&Program) -> bool| {
            let begin = Instant::now();
            loop {
                match find(pid) {
                    Some(program) if ready(&program) => return program,
                    last => assert!(begin.elapsed() < Duration::from_secs(20), "{last:?}"),
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let before = wait(&|program| program.name == "left-over");
        assert!(!before.file_gone, "{before:?}");
        std::fs::remove_dir_all(&dir).unwrap();
        let mut seen = wait(&|program| program.file_gone);
        assert!(seen.own && !seen.system && seen.memory > 0, "{seen:?}");
        assert_eq!(seen.started, system::started(pid));
        assert!(seen.runs < Duration::from_secs(60), "{seen:?}");

        let mut programs = system::programs();
        seen.runs = LEFT_AFTER;
        programs.retain(|program| program.pid != pid);
        programs.push(seen);
        let services = system::services().unwrap_or_default();
        let items = left(&programs, &services, std::process::id());
        let id = format!("{LEFT}:{pid}-");
        let item = items.iter().find(|item| item.id.starts_with(&id));
        let item = item.unwrap_or_else(|| panic!("{items:?}")).clone();

        // A program that got the same number later stays.
        let (Action::Stop { started, .. }, patches) = (&item.action, std::env::temp_dir()) else {
            panic!("{item:?}");
        };
        let mut wrong = item.clone();
        wrong.action = Action::Stop {
            pid,
            started: started + 1,
        };
        crate::nuke::nuke(&[wrong], &patches, &mut |_| {});
        assert_eq!(system::started(pid), Some(*started));
        assert_eq!(running(std::slice::from_ref(&item)).len(), 1);

        let outcome = crate::nuke::nuke(std::slice::from_ref(&item), &patches, &mut |_| {});
        assert_eq!((outcome.deleted, outcome.freed), (1, 0), "{outcome:?}");
        assert_eq!(system::started(pid), None);
        assert!(running(&[item]).is_empty());
        // The other copy of the same program still runs.
        let other_start = system::started(other).expect("the other program had to stay");
        let rest = Item::new(
            LEFT,
            "rest",
            "rest",
            Action::Stop {
                pid: other,
                started: other_start,
            },
        );
        assert_eq!(crate::nuke::nuke(&[rest], &patches, &mut |_| {}).deleted, 1);
    }

    #[test]
    fn a_program_that_does_not_quit_stays_and_says_so() {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        let mut child = Command::new("sh")
            .args([
                "-c",
                "trap '' TERM; echo ready; while :; do sleep 0.1; done",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        out.read_line(&mut line).unwrap();
        let pid = child.id();
        let started = system::started(pid).unwrap();
        let item = Item::new(LEFT, "stubborn", "stubborn", Action::Stop { pid, started });
        let outcome = crate::nuke::nuke(&[item], &std::env::temp_dir(), &mut |_| {});
        let alive = system::started(pid) == Some(started);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(alive);
        assert_eq!(outcome.deleted, 0);
        assert!(
            outcome.errors[0].starts_with("stubborn: it did not quit"),
            "{outcome:?}"
        );
    }
}

//! The kinds of trash that only macOS has, and its places and texts for the
//! others.

use super::*;

pub(super) const DISK_BUILDS: &str = "The same build output on USB disks and other attached disks, also that of CI runners \
     there. The next build makes it again and takes longer once. Cransweep never reads a \
     network share, a disk image or a disk with backups of Time Machine.";
pub(super) const SCRATCH: &str = "Temporary files that Claude Code sessions leave in /private/tmp and the scratch folders of \
     Antigravity tasks. One with a checkout whose work has no copy has no tick. Its delete \
     saves that work as patches first. macOS never cleans the folders of Antigravity, so they \
     have no tick.";
pub(super) const TEMP_FILES: &str = "Files that apps, tests and scripts left in the temporary folders of macOS. macOS deletes \
     them itself three days after their last use. A checkout whose work has no copy has no \
     tick. Its delete saves that work as patches first.";
pub(super) const APP_CACHES: &str = "Caches in ~/Library/Caches. Each app fills its cache again when it needs it. A cache of a \
     running app waits.";
pub(super) const PACKAGES: &str = "Files that package managers and developer tools keep, such as npm, uv, Homebrew, NuGet, \
     CocoaPods and LLDB. The tools download or compute them again. Packages that projects link \
     to have no tick.";
pub(super) const BIG_FILES: &str = "Files of 100 MB or more in your folders that nothing changed or moved for long. macOS \
     notes only some reads, so a file in use can have a row. Each can be the only copy, so none \
     has a tick. The data of apps, the libraries of Photos and other apps, folders that a program \
     syncs, git repositories and build folders have no row.";
pub(super) const DISK_FILES: &str = "Files of 100 MB or more on USB disks and other attached disks that nothing changed or \
     moved for long. macOS notes only some reads, so a file in use can have a row. Each can be \
     the only copy, so none has a tick. Cransweep never reads a network share, a disk image or \
     a disk with backups of Time Machine.";
/// The folder below home for the downloads of Homebrew.
pub(super) const HOMEBREW: &str = "Library/Caches/Homebrew";
pub(super) const ANDROID_SDK: &str = "Library/Android/sdk";

// ---- Browser code-sign copies --------------------------------------------

// The bundle id in a copy folder's name, the app's name and the path of its
// main executable inside the bundle.
const CLONED_APPS: &[(&str, &str, &str)] = &[
    (
        "com.google.Chrome",
        "Google Chrome",
        "Google Chrome.app/Contents/MacOS/Google Chrome",
    ),
    (
        "com.brave.Browser",
        "Brave Browser",
        "Brave Browser.app/Contents/MacOS/Brave Browser",
    ),
    (
        "com.microsoft.teams2",
        "Microsoft Teams",
        "Microsoft Teams.app/Contents/MacOS/",
    ),
    (
        "com.microsoft.edgemac",
        "Microsoft Edge",
        "Microsoft Edge.app/Contents/MacOS/",
    ),
];

const UNKNOWN_APP_KEEPS: Duration = Duration::from_secs(24 * 3_600);
// An app makes its copy as it starts. A busy Mac can take minutes for that.
const COPY_TAKES: Duration = Duration::from_secs(10 * 60);

// Whether one of the processes that started at `starts` uses a copy that was
// `made` then. The date of a copy can be a moment before its process, as `ps`
// tells the start in full seconds.
fn copy_in_use(starts: &[SystemTime], made: SystemTime) -> bool {
    starts.iter().any(|start| {
        let earliest = *start - Duration::from_secs(2);
        made >= earliest && made <= *start + COPY_TAKES
    })
}

pub(super) fn browser_clones(env: &Env) -> Vec<Item> {
    // Without a list of processes no copy is known to be free.
    if env.processes.is_empty() {
        return Vec::new();
    }
    let Some(temp) = output("getconf", &["DARWIN_USER_TEMP_DIR"]) else {
        return Vec::new();
    };
    let Some(user_dir) = Path::new(temp.trim()).parent().map(Path::to_path_buf) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for folder in subdirs(&user_dir.join("X")) {
        let folder_name = name(&folder);
        let Some(bundle) = folder_name.strip_suffix(".code_sign_clone") else {
            continue;
        };
        let known = CLONED_APPS.iter().find(|(id, _, _)| *id == bundle);
        let app = known.map_or(bundle, |(_, app, _)| app);
        let starts = known.map(|(_, _, needle)| env.starts(needle));
        let mut stale = Vec::new();
        let mut kept = 0usize;
        for copy in subdirs(&folder) {
            let made = fs::symlink_metadata(&copy)
                .and_then(|meta| meta.modified())
                .ok();
            let in_use = match (&starts, made) {
                (_, None) => true,
                (Some(starts), Some(made)) => copy_in_use(starts, made),
                // An app Cransweep does not know: its process can't be
                // told, so copies of the last day stay.
                (None, Some(made)) => fsutil::younger(env.now, made, UNKNOWN_APP_KEEPS),
            };
            if in_use {
                kept += 1;
            } else {
                stale.push(copy);
            }
        }
        if stale.is_empty() {
            continue;
        }
        let (estimate, versions) = clone_estimate(&stale);
        let mut item = Item::new(
            "browser-clones",
            bundle,
            format!(
                "{app}  {} {}",
                stale.len(),
                if stale.len() == 1 { "copy" } else { "copies" }
            ),
            Action::Remove(stale),
        )
        .with_detail(tilde(&folder))
        .with_note(clone_note(versions, kept));
        item.paths = Vec::new();
        item.bytes = estimate;
        found.push(item);
    }
    found
}

fn clone_note(versions: usize, kept: usize) -> String {
    let versions = match versions {
        1 => "one app version".to_owned(),
        many => format!("{many} app versions"),
    };
    let kept = match kept {
        0 => "",
        1 => " One copy stays, as the running app uses it.",
        _ => " The copies of the running apps stay.",
    };
    format!(
        "The copies come from {versions}. APFS shares their blocks with each other, so the \
         size is an estimate.{kept}"
    )
}

// What deleting `copies` frees, about: one copy's size for each app version
// among them other than the installed one, whose blocks the app shares.
fn clone_estimate(copies: &[PathBuf]) -> (u64, usize) {
    let mut versions: Vec<(String, &PathBuf)> = Vec::new();
    for copy in copies {
        let version = clone_version(copy).unwrap_or_default();
        if !versions.iter().any(|(known, _)| *known == version) {
            versions.push((version, copy));
        }
    }
    let installed = installed_versions();
    let unique = versions.len();
    let bytes = versions
        .iter()
        .filter(|(version, _)| !installed.contains(version))
        .map(|(_, copy)| fsutil::measure(copy).bytes)
        .sum();
    (bytes, unique)
}

fn clone_version(copy: &Path) -> Option<String> {
    let bundle = subdirs(copy).into_iter().next()?;
    plist_version(&bundle.join("Contents/Info.plist"))
}

fn installed_versions() -> Vec<String> {
    CLONED_APPS
        .iter()
        .filter_map(|(_, app, _)| {
            plist_version(Path::new(&format!(
                "/Applications/{app}.app/Contents/Info.plist"
            )))
        })
        .collect()
}

// CFBundleShortVersionString of an XML property list.
fn plist_version(plist: &Path) -> Option<String> {
    let text = fs::read_to_string(plist).ok()?;
    let after = text.split("<key>CFBundleShortVersionString</key>").nth(1)?;
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")? + start;
    Some(after[start..end].trim().to_owned())
}

// ---- App caches ----------------------------------------------------------

const METAL_ARCHIVES_KEEP: Duration = Duration::from_secs(24 * 3_600);

pub(super) fn metal_archives(env: &Env) -> Vec<Item> {
    let Some(cache) = output("getconf", &["DARWIN_USER_CACHE_DIR"]) else {
        return Vec::new();
    };
    let root = Path::new(cache.trim()).join("com.apple.gpuarchiver");
    let (stale, kept) = stale_archives(&root, env.now);
    if stale.is_empty() {
        return Vec::new();
    }
    let label = format!("{} archive folders", stale.len());
    vec![
        Item::new(
            "metal-archives",
            "gpuarchiver",
            label,
            Action::Remove(stale),
        )
        .with_detail(tilde(&root))
        .with_note(format!("{kept} folders changed in the last day stay.")),
    ]
}

// The `gpuarchiver-*` folders under `root` that did not change in the last
// day, and the count of the folders that did. No process keeps these folders
// open, so their age is the only sign of use.
fn stale_archives(root: &Path, now: SystemTime) -> (Vec<PathBuf>, usize) {
    let mut stale = Vec::new();
    let mut kept = 0;
    for folder in subdirs(root) {
        if !name(&folder).starts_with("gpuarchiver-") {
            continue;
        }
        let changed = [folder.clone(), folder.join("PersistentState")]
            .iter()
            .filter_map(|path| {
                fs::symlink_metadata(path)
                    .and_then(|meta| meta.modified())
                    .ok()
            })
            .max();
        let old = changed.is_some_and(|changed| {
            now.duration_since(changed)
                .is_ok_and(|age| age >= METAL_ARCHIVES_KEEP)
        });
        if old {
            stale.push(folder);
        } else {
            kept += 1;
        }
    }
    (stale, kept)
}

// Cache folders of vendors that keep one folder per app inside.
const VENDOR_CACHES: &[&str] = &["Google", "JetBrains", "BraveSoftware", "Mozilla"];
// Caches that another rule owns or macOS keeps.
// ms-playwright holds the browsers Playwright installed, which do not come
// back on their own.
const CACHE_SKIP: &[&str] = &[
    "Homebrew",
    "CloudKit",
    "Metadata",
    "pip-tools",
    "ms-playwright",
];
// A part of a cache name and a part of the command of the app that uses it.
const CACHE_APPS: &[(&str, &str)] = &[
    ("Chrome", "Google Chrome.app/Contents/MacOS"),
    ("AndroidStudio", "Android Studio.app"),
    ("RustRover", "RustRover.app"),
    ("IntelliJIdea", "IntelliJ IDEA"),
    ("Toolbox", "JetBrains Toolbox"),
    ("Brave", "Brave Browser.app"),
    ("sccache", "sccache"),
    ("Codex", "Codex.app"),
    ("claudefordesktop", "Claude.app"),
    ("slack", "Slack.app"),
    ("Slack", "Slack.app"),
    ("zoom", "zoom.us.app"),
    ("Spotify", "Spotify.app"),
    ("Firefox", "Firefox.app"),
];

pub(super) fn app_caches(env: &Env) -> Vec<Item> {
    let root = env.path("Library/Caches");
    let mut found = Vec::new();
    for cache in subdirs(&root) {
        let cache_name = name(&cache);
        if cache_name.starts_with("com.apple.") || CACHE_SKIP.contains(&cache_name.as_str()) {
            continue;
        }
        let folders = if VENDOR_CACHES.contains(&cache_name.as_str()) {
            subdirs(&cache)
        } else {
            vec![cache]
        };
        for folder in folders {
            let label = tilde(&folder)
                .trim_start_matches("~/Library/Caches/")
                .to_owned();
            let busy = CACHE_APPS
                .iter()
                .find(|(part, needle)| label.contains(part) && env.running(needle))
                .map(|(_, needle)| format!("{} is running", app_name(needle)));
            found.push(
                Item::new(
                    "app-caches",
                    &label,
                    label.clone(),
                    Action::Remove(vec![folder]),
                )
                .busy(busy),
            );
        }
    }
    found
}

fn app_name(needle: &str) -> &str {
    needle.split(".app").next().unwrap_or(needle).trim()
}

// ---- IDEs ----------------------------------------------------------------

/// The folders below home for the settings and the logs of IDEs.
pub(super) const IDE_SETTINGS: &str = "Library/Application Support";
pub(super) const IDE_MORE: &str = "Library/Logs";

/// The files that describe the installed IDEs.
pub(super) fn ide_descriptions(home: &Path) -> Vec<PathBuf> {
    [PathBuf::from("/Applications"), home.join("Applications")]
        .iter()
        .flat_map(|folder| subdirs(folder))
        .map(|app| app.join("Contents/Resources/product-info.json"))
        .collect()
}

// ---- Xcode ---------------------------------------------------------------

pub(super) fn xcode(env: &Env) -> Vec<Item> {
    let mut found = Vec::new();
    let xcode_running = env.running("Xcode.app/Contents/MacOS/Xcode");
    for derived in subdirs(&env.path("Library/Developer/Xcode/DerivedData")) {
        let label = format!("DerivedData  {}", name(&derived));
        let key = derived.to_string_lossy().into_owned();
        found.push(
            Item::new("xcode", &key, label, Action::Remove(vec![derived]))
                .busy(xcode_running.then(|| "Xcode is running".to_owned())),
        );
    }
    for support in [
        "iOS DeviceSupport",
        "watchOS DeviceSupport",
        "tvOS DeviceSupport",
    ] {
        let mut versions = subdirs(&env.path(&format!("Library/Developer/Xcode/{support}")));
        versions.sort_by_key(|dir| fs::metadata(dir).and_then(|meta| meta.modified()).ok());
        let old = versions.len().saturating_sub(2);
        for version in versions.into_iter().take(old) {
            let label = format!("{support}  {}", name(&version));
            let key = version.to_string_lossy().into_owned();
            found.push(Item::new(
                "xcode",
                &key,
                label,
                Action::Remove(vec![version]),
            ));
        }
    }
    let devices = env.path("Library/Developer/CoreSimulator/Devices");
    for device in subdirs(&devices) {
        if !device.join("device.plist").exists() {
            let label = format!("Data of a deleted simulator  {}", short_id(&name(&device)));
            let key = device.to_string_lossy().into_owned();
            found.push(Item::new(
                "xcode",
                &key,
                label,
                Action::Remove(vec![device]),
            ));
        }
    }
    if let Some(cache) = output("getconf", &["DARWIN_USER_CACHE_DIR"]) {
        let modules = Path::new(cache.trim()).join("clang/ModuleCache");
        if modules.is_dir() {
            found.push(
                Item::new(
                    "xcode",
                    "clang-modules",
                    "Compiled Clang modules",
                    Action::Remove(vec![modules]),
                )
                .busy(xcode_running.then(|| "Xcode is running".to_owned())),
            );
        }
    }
    found.extend(simulator_items());
    found
}

// Runtimes no simulator uses, and simulators whose runtime is gone.
fn simulator_items() -> Vec<Item> {
    let mut found = Vec::new();
    // `None` when the device set is broken, for example its folder is gone.
    // Then no one knows which runtimes have a simulator.
    let by_runtime = output("xcrun", &["simctl", "list", "devices", "-j"])
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|devices| devices["devices"].as_object().cloned());
    let unavailable = by_runtime
        .iter()
        .flat_map(|by_runtime| by_runtime.values())
        .flat_map(|list| list.as_array().cloned().unwrap_or_default())
        .filter(|device| device["isAvailable"] == serde_json::Value::Bool(false))
        .count();
    if unavailable > 0 {
        found.push(Item::new(
            "xcode",
            "unavailable-simulators",
            format!("{unavailable} simulators without a runtime"),
            Action::Run(vec![
                "xcrun".into(),
                "simctl".into(),
                "delete".into(),
                "unavailable".into(),
            ]),
        ));
    }
    let Some(runtimes) = output("xcrun", &["simctl", "runtime", "list", "-j"])
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
    else {
        return found;
    };
    found.extend(runtime_items(
        by_runtime.as_ref(),
        &runtimes,
        SystemTime::now(),
    ));
    found
}

// The runtimes without a simulator in `by_runtime`, the devices of each
// runtime. All of them, without a tick, when the devices are not known.
fn runtime_items(
    by_runtime: Option<&serde_json::Map<String, serde_json::Value>>,
    runtimes: &serde_json::Value,
    now: SystemTime,
) -> Vec<Item> {
    let mut found = Vec::new();
    for (id, runtime) in runtimes.as_object().into_iter().flatten() {
        let identifier = runtime["runtimeIdentifier"].as_str().unwrap_or_default();
        let used = by_runtime
            .and_then(|by_runtime| by_runtime.get(identifier))
            .and_then(|list| list.as_array())
            .is_some_and(|list| !list.is_empty());
        if used || runtime["deletable"] == serde_json::Value::Bool(false) {
            continue;
        }
        let version = runtime["version"].as_str().unwrap_or("?");
        let platform = runtime["platformIdentifier"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches("com.apple.platform.")
            .replace("simulator", " simulator");
        let known = by_runtime.is_some();
        let label = if known {
            format!("Runtime {platform} {version}, no simulator uses it")
        } else {
            format!("Runtime {platform} {version}")
        };
        let mut item = Item::new(
            "xcode",
            id,
            label,
            Action::Run(vec![
                "xcrun".into(),
                "simctl".into(),
                "runtime".into(),
                "delete".into(),
                id.clone(),
            ]),
        )
        .with_detail(runtime["path"].as_str().unwrap_or_default().to_owned());
        if !known {
            let last = runtime["lastUsedAt"]
                .as_str()
                .and_then(fsutil::utc_time)
                .map_or("macOS has no date of its last use".to_owned(), |time| {
                    format!("It was last used {}", fsutil::ago(now, time))
                });
            item = item.optional(true).with_note(format!(
                "macOS can't list the simulators, so one can need this runtime. {last}."
            ));
        }
        item.bytes = runtime["sizeBytes"].as_u64().unwrap_or_default();
        found.push(item);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::super::tests::{by_label, env, process};
    use super::*;
    use crate::checkout::tests::Fixture;

    #[test]
    fn metal_archives_keep_the_last_day() {
        let root = std::env::temp_dir().join(format!("cransweep-metal-{}", std::process::id()));
        for folder in ["gpuarchiver-0001", "gpuarchiver-0002", "other"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let now = SystemTime::now();
        let (stale, kept) = stale_archives(&root, now);
        assert!(stale.is_empty());
        assert_eq!(kept, 2);
        let later = now + METAL_ARCHIVES_KEEP + Duration::from_secs(60);
        let (mut stale, kept) = stale_archives(&root, later);
        stale.sort();
        assert_eq!(
            stale,
            vec![root.join("gpuarchiver-0001"), root.join("gpuarchiver-0002")]
        );
        assert_eq!(kept, 0);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_browser_copy_stays_only_while_its_own_process_runs() {
        let start = SystemTime::now() - Duration::from_secs(10 * 3_600);
        let after = |minutes: u64| start + Duration::from_secs(minutes * 60);
        assert!(copy_in_use(&[start], after(0)));
        assert!(copy_in_use(&[start], after(1)));
        assert!(copy_in_use(&[start, after(120)], after(121)));
        // The copies of runs that came and went beside a long one.
        assert!(!copy_in_use(&[start], after(120)));
        assert!(!copy_in_use(&[start, after(240)], after(120)));
        assert!(!copy_in_use(&[], after(0)));
    }

    #[test]
    fn runtimes_have_no_tick_while_the_simulators_are_not_known() {
        let runtimes: serde_json::Value = serde_json::from_str(
            r#"{
                "A": {
                    "runtimeIdentifier": "iOS-18-1",
                    "platformIdentifier": "com.apple.platform.iphonesimulator",
                    "version": "18.1", "deletable": true, "sizeBytes": 8,
                    "lastUsedAt": "2026-05-04T14:14:43Z"
                },
                "B": {
                    "runtimeIdentifier": "iOS-26-5",
                    "platformIdentifier": "com.apple.platform.iphonesimulator",
                    "version": "26.5", "deletable": true, "sizeBytes": 9
                }
            }"#,
        )
        .unwrap();
        let now = fsutil::utc_time("2026-12-24T14:14:43Z").unwrap();
        let devices: serde_json::Value =
            serde_json::from_str(r#"{ "iOS-26-5": [{ "name": "iPhone" }], "iOS-18-1": [] }"#)
                .unwrap();
        let items = runtime_items(devices.as_object(), &runtimes, now);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].label,
            "Runtime iphone simulator 18.1, no simulator uses it"
        );
        assert!(!items[0].optional);
        let items = runtime_items(None, &runtimes, now);
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|item| item.optional));
        let old = by_label(&items, "Runtime iphone simulator 18.1");
        assert!(
            old.note
                .as_deref()
                .unwrap()
                .ends_with("It was last used 7 months ago.")
        );
    }

    #[test]
    fn old_ides_need_a_newer_version_and_no_app() {
        let fixture = Fixture::new("ides");
        let home = &fixture.root;
        for folder in [
            "Application Support/Google/AndroidStudio2026.2.2",
            "Application Support/Google/AndroidStudio2026.2.10",
            "Application Support/Google/Chrome",
            "Application Support/JetBrains/RustRover2026.1",
            "Application Support/JetBrains/RustRover2026.2",
            "Logs/Google/AndroidStudio2026.2.2",
        ] {
            fs::create_dir_all(home.join("Library").join(folder)).unwrap();
        }
        let app = home.join("Applications/RustRover.app/Contents/Resources");
        fs::create_dir_all(&app).unwrap();
        fs::write(
            app.join("product-info.json"),
            b"{\n  \"dataDirectoryName\": \"RustRover2026.1\",\n}",
        )
        .unwrap();
        let described = ide_descriptions(home);
        let file = app.join("product-info.json");
        assert!(described.contains(&file), "{described:?}");
        let installed = data_folders(&fs::read_to_string(&file).unwrap());
        assert_eq!(installed, ["RustRover2026.1"]);
        let items = old_ide_folders(&env(home, vec![process("zsh", None)]), &installed);
        assert_eq!(items.len(), 1, "{items:#?}");
        assert_eq!(items[0].label, "AndroidStudio2026.2.2");
        assert_eq!(items[0].paths.len(), 2);
    }

    #[test]
    fn plist_version_reads_the_short_version() {
        let dir = std::env::temp_dir().join("cransweep-plist-test");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Info.plist");
        fs::write(
            &file,
            "<dict><key>CFBundleShortVersionString</key>\n<string>158.0.1</string></dict>",
        )
        .unwrap();
        assert_eq!(plist_version(&file).as_deref(), Some("158.0.1"));
        fs::remove_dir_all(&dir).unwrap();
    }
}

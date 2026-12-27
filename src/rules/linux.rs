//! The places and texts of Linux.

use super::*;

pub(super) const DISK_BUILDS: &str = "The same build output on the disks below /media, /run/media and /mnt, also that of CI \
     runners there. The next build makes it again and takes longer once. Cransweep never reads \
     a network share, a cloud folder or a disk image.";
pub(super) const SCRATCH: &str = "Temporary files that Claude Code sessions leave in /tmp and the scratch folders of \
     Antigravity tasks. One with a checkout whose work has no copy has no tick. Its delete \
     saves that work as patches first. Nothing else cleans the folders of Antigravity, so they \
     have no tick.";
pub(super) const TEMP_FILES: &str = "Files that apps, tests and scripts left in /tmp and /var/tmp. Many systems keep these \
     folders in memory. A delete there frees memory and no disk space. A checkout whose work \
     has no copy has no tick. Its delete saves that work as patches first.";
pub(super) const APP_CACHES: &str = "Caches in ~/.cache. A program fills its cache again when it needs it. A cache that a \
     program has open waits. A folder that Cransweep does not know has no tick.";
pub(super) const PACKAGES: &str = "Files that package managers and developer tools keep, such as npm, uv, NuGet and LLDB. The \
     tools download or compute them again. Packages that projects link to have no tick.";
pub(super) const BIG_FILES: &str = "Files of 100 MB or more in your folders that nothing changed or moved for long. Linux notes \
     the reads of a file at most once a day, so a file in use can have a row. Each can be the \
     only copy, so none has a tick. Hidden folders with the data of apps, folders that a program \
     syncs, git repositories and build folders have no row.";
pub(super) const DISK_FILES: &str = "Files of 100 MB or more on the disks below /media, /run/media and /mnt that nothing changed \
     or moved for long. Linux notes the reads of a file at most once a day, so a file in use can \
     have a row. Each can be the only copy, so none has a tick. Cransweep never reads a network \
     share, a cloud folder or a disk image.";

/// The folder below home for the downloads of Homebrew.
pub(super) const HOMEBREW: &str = ".cache/Homebrew";
pub(super) const ANDROID_SDK: &str = "Android/Sdk";

// ---- App caches ----------------------------------------------------------

const CACHES: &str = ".cache";
// Vendors that keep one folder per app inside.
const VENDOR_CACHES: &[&str] = &[
    "Google",
    "JetBrains",
    "BraveSoftware",
    "Microsoft",
    "mozilla",
];
// Folders without a row. The first four belong to another rule or hold browsers
// that do not come back on their own. rclone keeps files in its cache that it
// has yet to upload.
const NO_ROW: &[&str] = &[
    "uv",
    "gh",
    "Homebrew",
    "ms-playwright",
    "ms-playwright-go",
    "rclone",
];
// The caches that a program makes again, each with the programs that can need
// it without a file open in it.
const KNOWN_CACHES: &[(&str, &[&str])] = &[
    ("Cypress", &["Cypress"]),
    ("bazelisk", &["bazelisk"]),
    ("ccache", &["ccache"]),
    ("chromium", &["chromium"]),
    ("composer", &["composer"]),
    ("debuginfod_client", &["gdb"]),
    ("deno", &["deno"]),
    ("electron", &["electron"]),
    ("electron-builder", &["electron-builder"]),
    ("fontconfig", &["fc-cache"]),
    ("go-build", &["go"]),
    ("golangci-lint", &["golangci-lint"]),
    ("google-chrome", &["chrome"]),
    ("gstreamer-1.0", &["gst-plugin-scanner"]),
    ("librewolf", &["librewolf"]),
    ("llvm-debuginfod", &["lldb"]),
    ("mesa_shader_cache", &[]),
    ("mesa_shader_cache_db", &[]),
    ("microsoft-edge", &["msedge"]),
    ("node-gyp", &["node-gyp"]),
    ("nvidia", &[]),
    ("paru", &["paru", "makepkg"]),
    ("pip", &["pip"]),
    ("pnpm", &["pnpm"]),
    ("pre-commit", &["pre-commit"]),
    ("pypoetry", &["poetry"]),
    ("sccache", &["sccache"]),
    ("spotify", &["spotify"]),
    ("thorium", &["thorium", "thorium-browser"]),
    ("thumbnails", &["tumblerd"]),
    ("typescript", &["tsserver"]),
    ("vcpkg", &["vcpkg"]),
    ("vivaldi", &["vivaldi-bin"]),
    ("yarn", &["yarn"]),
    ("yay", &["yay", "makepkg"]),
    ("zig", &["zig"]),
];
// The same for the caches of vendors.
const VENDOR_PROGRAMS: &[(&str, &[&str])] = &[
    ("BraveSoftware", &["brave"]),
    ("JetBrains/Toolbox", &["jetbrains-toolbox"]),
    ("mozilla", &["firefox", "firefox-bin"]),
];

pub(super) fn app_caches(env: &Env) -> Vec<Item> {
    let job = env
        .running("Runner.Worker")
        .then(|| "a CI job is running".to_owned());
    let mut found = Vec::new();
    let caches = env.path(CACHES);
    for cache in subdirs(&caches) {
        let cache_name = name(&cache);
        if NO_ROW.contains(&cache_name.as_str()) || env.mounts.contains(&cache) {
            continue;
        }
        let vendor = VENDOR_CACHES.contains(&cache_name.as_str());
        let known = KNOWN_CACHES.iter().find(|(cache, _)| *cache == cache_name);
        for folder in if vendor { subdirs(&cache) } else { vec![cache] } {
            let label = folder
                .strip_prefix(&caches)
                .unwrap_or(&folder)
                .to_string_lossy()
                .into_owned();
            let of_vendor = VENDOR_PROGRAMS
                .iter()
                .find(|(cache, _)| folder.starts_with(caches.join(cache)));
            let program = known.or(of_vendor).and_then(|(_, programs)| {
                programs.iter().find(|program| env.runs_program(program))
            });
            let item = Item::new(
                "app-caches",
                &label,
                label.clone(),
                Action::Remove(vec![folder.clone()]),
            )
            .busy(program.map(|program| format!("{program} is running")))
            .busy(env.used_by(&folder))
            .busy(env.holds_open(&folder));
            found.push(if vendor || known.is_some() {
                item
            } else {
                // Such as the cache that the jobs of a CI runner share.
                item.busy(job.clone()).optional(true).with_note(
                    "Cransweep does not know what made this folder. It can hold something that \
                     no program makes again.",
                )
            });
        }
    }
    found
}

// ---- IDEs ----------------------------------------------------------------

/// The folders below home for the settings and the plugins of IDEs. Their
/// caches are app caches.
pub(super) const IDE_SETTINGS: &str = ".config";
pub(super) const IDE_MORE: &str = ".local/share";

/// The files that describe the installed IDEs: those of JetBrains Toolbox, of
/// packages and of archives that the person unpacked.
pub(super) fn ide_descriptions(home: &Path) -> Vec<PathBuf> {
    let toolbox = home.join(".local/share/JetBrains/Toolbox/apps");
    let mut apps: Vec<PathBuf> = [
        "/opt".into(),
        "/usr/share".into(),
        "/usr/lib".into(),
        home.join("Applications"),
        home.join("apps"),
        home.join(".local/opt"),
        home.join(".local/share"),
        toolbox.clone(),
    ]
    .iter()
    .flat_map(|folder: &PathBuf| subdirs(folder))
    .collect();
    apps.extend(
        subdirs(Path::new("/snap"))
            .iter()
            .map(|app| app.join("current")),
    );
    // Toolbox 1 has `<app>/ch-0/<version>`.
    let channels = subdirs(&toolbox).into_iter().flat_map(|app| subdirs(&app));
    apps.extend(channels.flat_map(|channel| subdirs(&channel)));
    apps.iter()
        .map(|app| app.join("product-info.json"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{by_label, env, process};
    use super::*;
    use crate::checkout::tests::Fixture;

    #[test]
    fn only_known_caches_have_a_tick() {
        let fixture = Fixture::new("caches");
        let home = &fixture.root;
        for folder in [
            "google-chrome",
            "rclone/vfs",
            "uv",
            "my-tool",
            "yay/app",
            "JetBrains/RustRover2026.1",
            "JetBrains/RustRover2026.2",
            "JetBrains/Toolbox",
        ] {
            let folder = home.join(".cache").join(folder);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("file"), b"x").unwrap();
        }
        let used = home.join(".cache/JetBrains/RustRover2026.2/file");
        let open = format!("p7\ncjava\nn{}\n", used.display());
        let processes = vec![
            process("/usr/bin/makepkg -s", None),
            process("/opt/jetbrains-toolbox/jetbrains-toolbox --minimize", None),
        ];
        let environment = env(home, processes).with_open_files(open);
        let items = app_caches(&environment);
        assert_eq!(items.len(), 6, "{items:#?}");
        let item = |folder: &str| by_label(&items, folder);
        assert!(!item("google-chrome").optional && item("google-chrome").busy.is_none());
        assert!(item("my-tool").optional && item("my-tool").busy.is_none());
        let busy = |folder: &str| item(folder).busy.clone().unwrap_or_default();
        assert_eq!(busy("yay"), "makepkg is running");
        assert_eq!(busy("JetBrains/Toolbox"), "jetbrains-toolbox is running");
        assert_eq!(busy("JetBrains/RustRover2026.1"), "");
        assert_eq!(busy("JetBrains/RustRover2026.2"), "java uses it");
        // The cache of a CI job can have no file open now.
        let job = process("/home/me/actions-runner-app/bin/Runner.Worker spawn", None);
        let items = app_caches(&env(home, vec![job]));
        let shared = by_label(&items, "my-tool").busy.clone();
        assert_eq!(shared.as_deref(), Some("a CI job is running"));
    }

    #[test]
    fn old_ides_need_a_newer_version_and_no_app() {
        let fixture = Fixture::new("ides");
        let home = &fixture.root;
        for folder in [
            ".config/Google/AndroidStudio2026.2.2",
            ".config/Google/AndroidStudio2026.2.10",
            ".config/JetBrains/RustRover2026.1",
            ".config/JetBrains/RustRover2026.2",
            ".local/share/Google/AndroidStudio2026.2.2",
        ] {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        let app = home.join(".local/share/JetBrains/Toolbox/apps/rustrover");
        fs::create_dir_all(&app).unwrap();
        fs::write(
            app.join("product-info.json"),
            b"{\n  \"dataDirectoryName\": \"RustRover2026.1\",\n}",
        )
        .unwrap();
        let items = old_ides(&env(home, vec![process("zsh", None)]));
        assert_eq!(items.len(), 1, "{items:#?}");
        assert_eq!(items[0].label, "AndroidStudio2026.2.2");
        assert_eq!(items[0].paths.len(), 2);
    }
}

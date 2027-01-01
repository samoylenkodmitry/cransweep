# Cransweep
<img width="1041" height="1986" alt="image" src="https://github.com/user-attachments/assets/1b184be0-9730-4738-b91b-0fef366baa05" />

Cransweep finds the disk trash that comes back on a Mac or a Linux computer and deletes it when you ask. It also finds programs that nobody needs any more or that use too much. It stops those that you tick. The window is written with [Cranpose](https://github.com/samoylenkodmitry/Cranpose) and its Liquid components.

Each kind of trash has a rule in `src/rules.rs`. The parts for one system are in `src/rules/macos.rs` and `src/rules/linux.rs`. The table names the folders of macOS. A section below names those of Linux.

| Rule | What it finds | In use when |
| --- | --- | --- |
| Build folders | the build output of Cargo, Gradle, CMake, SwiftPM and Flutter projects, `.cxx`, `.dart_tool`, `.godot` and `node_modules` under the home folder, outside Desktop, Documents, Downloads and Library. A folder that git tracks is source and stays. `node_modules` needs a lock file beside it and has no tick. A folder that git does not ignore can hold source, so it has no tick. A project outside git has no tick either, as a new build can differ from the one you kept. Cransweep also finds Cargo output under any name by the marker files of Cargo. Cargo writes only one of the two into a folder that was there before. Such a folder counts when it holds nothing but the output. Such a folder has a tick only beside its `Cargo.toml`. An entry of a target folder that Cargo did not make, such as the results of a test run, has a row of its own without a tick. It stays when the Cargo output goes. Build folders inside such results have their own rows too, also without a tick. | it changed in the last 20 minutes, or a process uses it. You can force its delete. Cargo rewrites `.rustc_info.json` at each run, so that file does not count. |
| Old builds in build folders | in each Cargo target folder under the home folder, also in one where a build runs: the builds that a newer build of the same crate replaced 3 hours later or more, and the state for quick rebuilds that no build used for an hour. Worktrees that share a target folder add a build for each copy of the source. Each revision of a dependency from git adds one too. Such a build counts as replaced when another copy or version of the crate was built a day later or more. What a build of the last day links has no place in the card, however old it is. Cargo removes none of this. The delete waits up to a minute for a running build, moves the old builds aside and deletes them while the next build runs. | a process runs from the old build or names it. Cargo before 1.100 keeps its builds in other folders. There the card finds only the state. |
| Codex worktrees | `~/.codex/worktrees/*`. A delete also removes the record of the worktree in its repository. | it changed in the last 8 hours, a process uses it or it holds work that no patch can save |
| Old git worktrees | the other folders that `git worktree add` made. A worktree has a tick when the main branch has its commits or the server deleted its branch after a push. | it changed in the last 8 hours, a process uses it or it holds work that no patch can save |
| Duplicate clones | clones of a repository that has another clone. The clone with the most worktrees stays, then the one that was used last. The others have no tick. | it changed in the last 8 hours, a process or another clone uses it or it holds work that no patch can save |
| Copies of projects | projects outside git that share half of their files or more, by path and size, with a clone or with another such project, for example the source that a test run copied. The clone stays. Without a clone the newest copy stays. A row says how much is the same and how many files differ. The copies have no tick. | it changed in the last 8 hours, a process uses it or a checkout in it has work that no patch can save |
| Series of folders | three or more folders or archives side by side whose names differ only in a date, a hash or a number, such as `run-1`, `run-2` and `run-3`. The older ones must take 500 MB or more together. In a checkout only entries that git ignores count. Names with numbers alone count only there. The newest one stays. The others have a row from 40 MB. They have no tick, as each can be the only copy of its files. | it changed in the last day, a process uses it, it holds the copy of a project that stays or a checkout in it has work that no patch can save |
| Agent scratch folders | the session folders of Claude Code in `/private/tmp/claude-<user id>` and the other entries there, whose names the agents chose. Ten or more entries that differ only in a random ending, such as the browser profiles of a test run, share a row. Entries of 50 MB or more have a row each. The rest shares one row. Cransweep also finds the scratch folder of each Antigravity task, `~/.gemini/*/brain/<task>/scratch`. Those have no tick, as macOS never cleans them and they can hold the only copy of a result. | it changed in the last day, a process uses it or a checkout in it has work that no patch can save |
| Old temporary files | the files and folders of yours in the temporary folder of your user and in `/private/tmp`, without the scratch folder of Claude Code. Entries of 50 MB or more and entries with a checkout have a row each. Ten or more entries that differ only in a random ending share a row. | it changed in the last day, a process uses it, it holds a socket or a checkout in it has work that no patch can save |
| CI caches | `~/ci-cache/*/*` and the `_work` folder of each GitHub runner in `~/actions-runner/*`, `~/actions-runner` or `~/actions-runner-*` | a job runs. A workspace waits for the `Runner.Worker` process of its own runner only. |
| Browser code-sign copies | the copies of Chrome, Brave, Teams and Edge that macOS makes under `/var/folders/.../X` | the copy was made in the first 10 minutes of an app that still runs |
| App caches | the folders of `~/Library/Caches`, larger than 100 MB, without `com.apple.*` | its app runs, or it changed in the last 10 minutes |
| Metal archive folders | the `gpuarchiver-*` folders that macOS makes under `/var/folders/.../C/com.apple.gpuarchiver`, one for each Metal binary archive of a process | it changed in the last day |
| Package manager caches | the caches of uv, npm, bun, Homebrew, the GitHub CLI, the Dart analyzer, NuGet, LLDB and the Espressif tools. The packages of NuGet, Dart and Go and the spec repository of CocoaPods have no tick, as projects link to them or their download is long. The size of the spec repository is an estimate from its git index, as it has over a million files. | the tool runs |
| Cargo downloads | `~/.cargo/git/checkouts`, `~/.cargo/registry/src` and `cache`. The database of Cargo tells when a build last used each entry. | Cargo or rustc runs. An entry that no build used in the last 3 days waits only while the `Cargo.lock` of a running build names it. |
| Gradle caches | Gradle versions other than the two newest, the build cache, daemon logs and temporary files. The downloaded dependencies have no tick. | Gradle runs |
| Old Rust toolchains | toolchains that no `rust-toolchain` file in the projects or in the checkouts of the GitHub runners pins | a process of the toolchain runs |
| Old IDE versions | settings, plugins and logs of Android Studio and JetBrains versions that have a newer version and no installed app. They have no tick. | it changed in the last 7 days |
| Xcode leftovers | DerivedData, compiled Clang modules, simulator runtimes without a simulator, data of deleted simulators, old device support. When macOS cannot list the simulators, all runtimes show without a tick. | Xcode runs |
| Android SDK extras | NDKs and build tools older than the two newest, system images that no emulator uses | an emulator runs |
| Build folders on attached disks | the build folders of the first row on USB disks, cards and other attached disks, also the output of CI runners there. One that git ignores in a checkout has a tick. | something changed it in the last 20 minutes, a process uses it, its CI runner works, or it is in a `ci-cache` folder while any CI job runs. You can force its delete. |
| Leftover programs | programs of yours that run although their file is gone. What started them has ended, and no service of launchd or systemd keeps them. The crash reporter of an app that still runs has no row. They run for an hour or more. None has a tick. | the session needs it. Such a program has no row. |
| Hungry programs | programs that run for an hour or more and keep 80% of a processor core busy, or that hold an eighth of the memory and at least 4 GB. None has a tick. | it runs as another user, such as the system, your session needs it or Cransweep runs in it |
| Big old files | files of 100 MB or more under the home folder that nothing changed, moved or copied for a month. They have no tick, and no button ticks them all. The card shows the 200 largest. A section below says which folders have no row. | a program has it open, it is locked or you may not delete in its folder |
| Big old files on attached disks | the same on USB disks, cards and other attached disks. The card tells the free space of each disk. | the same |

## Linux

The rules for browser copies, Metal archives and Xcode exist only on macOS. The others work on both systems. These differ on Linux:

- App caches are the folders of `~/.cache`, larger than 100 MB. A folder has a tick when Cransweep knows the program that fills it again. The caches of Google, JetBrains, Brave, Microsoft and Mozilla have a row for each app. A folder with another name has no tick and waits while a CI job runs. The cache of rclone never has a row, as it can hold files that rclone has yet to upload.
- Temporary files are those of yours in `/tmp` and `/var/tmp`. Many systems keep `/tmp` in memory. A delete there frees memory and no disk space.
- The scratch folder of Claude Code is `/tmp/claude-<user id>`.
- Old IDE versions are the folders of Android Studio and JetBrains IDEs in `~/.config` and `~/.local/share`. Cransweep finds the installed ones through the `product-info.json` of JetBrains Toolbox, of packages and of unpacked archives.
- The Android SDK is `~/Android/Sdk`.
- Attached disks are the local file systems below `/media`, `/run/media` and `/mnt` that you can write to. A disk that the system mounts on demand counts when `/etc/fstab` names a local device for it. A scan wakes such a disk.
- A leftover program has no row when a new file is at its path, as an update put it there. One in a container has none either.
- Big files have no row in the hidden folders of home. On a disk with Windows or Linux the system folders have no row.

Cransweep reads the processes and their open files from `/proc`. It needs neither `lsof` nor `ps`. It sees the containers of your user too and finds their files under the paths of the computer. It asks for no password, so it has no rule for files of root such as `/var/cache/pacman`.

A bind mount has the device number of the disk around it. Cransweep asks the kernel whether a folder is the root of a mount and never deletes through one. Files that share blocks on Btrfs or XFS count in full.

Many Linux systems mount a disk with the option `noatime` or `relatime`. With `relatime` the system notes one read of a file each day at most. With `noatime` it notes none, so a file that a program only reads can look old. The cards for big files then say so.

## Programs

A program can run on for weeks after an update or a delete removed its file. An old crash reporter or the helper of a closed app does that. Some of them crash and start again each second, and macOS writes a report each time. A program can also leak memory. The system then moves it to swap files, which take space of the disk.

Cransweep measures the processor time over two gaps of three seconds. A program is busy when it used 80% of a core in both, so a short burst has no row. The memory is the one that Activity Monitor shows, with the part in swap. For a program of another user macOS tells only the part that is not in swap.

A tick and the button Stop ask the program to quit, as the system does before a shutdown. Cransweep waits ten seconds for its end. It never forces a program, as that one can still save its work. The card names a program that did not quit. Each program is known by its number and its start, so a new program with the same number is safe. The sizes on these cards are memory. They do not count as space that a delete frees.

Cransweep stops only programs of your user. A hungry one of the system has a row that tells the reason. For `fseventsd` the row also has the command that starts it fresh.

A line under the free space tells the size of the swap files on a Mac when they take 4 GB or more. No delete helps there. A restart gives the space back. Swap on Linux has a fixed size, so it has no such line.

## What counts as old

The slider at the top of the window sets how long something must be untouched to count as old. Its scale is logarithmic and goes from 5 minutes to 5 years. Until you move it, each card has its own limit: 8 hours for checkouts, a day for agent scratch folders, temporary files and series of folders, a month for big files. A move sets one limit for all of them. "Use own limits" gives each card its own limit back. The table names these own limits.

The cards follow the slider at once, as a scan keeps what it found at any age. Cransweep saves the limit, and `--list` uses it too. A delete works with the limit and the scan that you saw when you pressed the button, so nothing that got old later goes with it. Below the own limit of a card the slider adds rows without a tick, as a pause of minutes does not tell that the work ended. Build folders, caches and toolchains use a date only to see whether something works with them now, so the slider does not move their limits.

## Big old files

The age of a file is the newest of its change, its access date and the date of its entry in the file system. A film from an old archive has old dates, but its entry is new, so the file is young on the day when you unpack it.

macOS moves the access date only for some reads. When a program reads a file each day without a change of it, the date can stay where it is. So a file in use can have a row. Look at the name before you tick it.

These have no row:

- `~/Library`, `~/Applications`, the Trash, the folders of package managers and toolchains, the CI folders and `~/unmerged`
- folders that Nextcloud, ownCloud, Syncthing or Dropbox syncs, as a delete there also deletes the file on the other computers
- folders whose files a program manages: the libraries of Immich and Paperless, games of Steam, the blocks of a Bitcoin node, backups of Duplicity and the disks of Wine
- the chats and files of agents in `~/.claude`, `~/.codex` and `~/.gemini`
- git repositories, `node_modules`, `site-packages`, build folders and each folder with a `CACHEDIR.TAG`
- folders that Finder shows as one file, such as apps, libraries of Photos, projects of Final Cut and virtual machines
- a file with a second name, as the delete of one name frees nothing
- a file in iCloud that is not on this Mac

A delete looks at the file once more. When its inode, size or dates are not those of the scan, the file stays. The question before the delete names the files. A row says when a clone or a snapshot shares the blocks of the file, as the delete then frees less.

On a Mac an attached disk is a local volume that Finder shows and that you can write to. Cransweep reads the list of mounts from the kernel, which asks no server for it. It never touches SMB, NFS, WebDAV, a Tailscale drive or a FUSE mount that is no local disk, so a share without an answer can't hold up a scan. A disk image and a disk with backups of Time Machine stay out too. On a disk with macOS the system folders and the libraries of its users have no row.

One walk of a disk serves both of its cards. A build folder there has a row under the rules of the first card, at any depth. Its delete checks again that the folder is on an attached disk and still holds build output. No other card can delete on an attached disk, apart from the ticked big files.

The walks for big files and of disks run beside the queue. Other cards and deletes do not wait for them. A disk that gives no folder for a minute is left out, and its card says so. The first scan makes macOS ask whether Cransweep may read Desktop, Documents, Downloads and removable disks. The other cards work without this permission.

Items in use show a warning with the reason and stay. Only the rows of build folders have a box then, those of the results in them too. A tick there forces the delete: see below. An item without a tick is free to go, but its delete costs more than a new build or download, so you pick it. A delete asks first and does not use the Trash. Apart from single big files and build folders on attached disks, deletes only reach paths at least two levels below the home folder, four levels below `/private/var/folders`, the entries of `/private/tmp`, `/tmp` and `/var/tmp` or the entries of the scratch folder of Claude Code. A folder there that holds sessions never goes whole.

Some work exists only in a checkout:

- files that are not committed
- a commit on no branch
- in a clone, a commit of a branch or a tag that is neither pushed nor in the clone that stays

A checkout with such work has no tick, and its row names the work. When you tick it, the delete first saves the work as patches in `~/unmerged/<repository>/`. The files get one patch. Each branch or tag gets one of its own. Staged files get one when they differ from those in the folder. The head of a patch names the old folder, the branch, the commits with their messages and the commit where the patch starts. The server, the clone that stays or the repository of the worktree has that commit. A clone of a folder on this Mac has that folder for a server, as long as the folder stays and has the commit. To get the work back:

```sh
git switch --detach <commit from "Apply on commit">
git apply <patch>
```

Cransweep proves each patch before it deletes anything. Git applies the saved file to its commit in a temporary index, and the result must be the same tree as the work. When a save fails, the whole item stays. A patch holds the last state of a branch and not each commit. Ignored files are in no patch. Cransweep never overwrites a file in `~/unmerged` and has no rule for that folder. Work that came after the scan keeps the checkout.

No patch can save these, so a checkout with one of them stays:

- a branch without a commit that the server has
- commits that change no file together
- changes in a sparse checkout
- new files of more than 50 MB together, or a patch of more than 100 MB
- files that Git LFS or another git filter changes
- more than 50 branches and tags with commits that are not pushed
- a stash, in a clone
- a file with a merge conflict
- a rebase, merge or bisect that is not finished
- submodules or a `git worktree lock`

The same holds for every checkout inside the folder that goes, also in a build folder. A bare repository with commits always stays. So does everything on a disk that is mounted inside such a folder.

The branch of a deleted worktree stays in its repository. Git ignores some files that no build makes again, such as keys. A checkout with such files loses its tick and names them, unless the other checkout has the same file. Cransweep asks git again right before it deletes a checkout. It reads the last known state of the server and fetches nothing. Only a save in a partial clone can make git fetch the files that the clone lacks.

Copies of projects and series of folders can hold files without another copy. Cransweep shows them so that you can pick. It never ticks them itself. It has no rule for the chats of agents in `~/.claude/projects`, `~/.codex/sessions` and `~/.gemini`. Of an Antigravity task only the scratch folder has a row. The chat, the plans and the pictures beside it stay.

`git status` writes the index of a checkout again. With `core.fsmonitor` it also starts a daemon that keeps the checkout open for weeks. The `gitstatusd` of a shell prompt keeps checkouts open too. None of these puts a checkout in use. The dates of the git objects do not count either: git renews them when it writes an object again or packs. Real work also writes a ref or a log.

Agents can build in one folder all day, so such a folder is never free. Tick its row to delete it all the same. "Tick all" never ticks a row in use. A tick from the time before something used the folder does not count either. The question before the delete names the folder and the program that uses it. A build that runs there can fail. The next one starts from nothing. No build makes the results in such a folder again, and the question names them. Two things still stop a forced delete: a checkout in the folder with work that has no copy, and a disk that is mounted in it.

The output of a build folder first moves into `cransweep-old-builds` in the same folder. This takes a moment, and then the delete runs. A build that starts meanwhile finds an empty folder and not half of the old one. The lock files of Cargo stay while a build runs, so the next build waits for it. Without a forced tick, the delete waits ten seconds for a build that started after the scan. Then the folder stays.

Scans and deletes wait in one queue and run one after another. A card whose delete waits says so. A bar at the bottom of the window shows the step that runs: the check that the items are still free, the delete with the item, the bytes freed and the files removed, then the scan of what is left. A delete goes on past an entry that it can't remove. It gives a folder of the item write permission and unlocks a locked file when the system refuses the first try. After the delete, the card lists the items that stayed in use and the entries that failed.

Cransweep keeps the size of each rule at each scan and the limit of the slider in `~/Library/Application Support/Cransweep/history.json`, or `~/.local/state/cransweep/history.json` on Linux. A card shows those sizes as bars and, after a delete, how much came back since then. The bytes freed are those that the disk got back: a file with a second name counts nothing, and a clone on APFS counts only the blocks that no other file shares. The folder around a deleted one keeps its date, so a worktree does not look new after the delete of its build folder.

## Download

The [releases](https://github.com/samoylenkodmitry/cransweep/releases) hold a file for each system.

`cransweep-<version>-linux-x86_64.tar.gz` needs glibc 2.35 or later and a Vulkan or OpenGL driver. This command installs the program, its icon and its menu entry for your user:

```sh
mkdir -p ~/.local && tar -xzf cransweep-<version>-linux-x86_64.tar.gz --strip-components=1 -C ~/.local
```

The menu entry looks for the program in `~/.local/bin` first. A terminal finds `cransweep` when that folder is in `PATH`.

`cransweep-<version>.dmg` is for Apple Silicon and macOS 14 or later. Open the disk image and drag Cransweep to Applications. A release without a Developer ID signature says so in its notes. macOS refuses such an app until you run once:

```sh
xattr -dr com.apple.quarantine /Applications/Cransweep.app
```

## Run

```sh
cargo run --release
```

`cargo run -- --list` prints the scan as text and deletes nothing.

`scripts/bundle-macos.sh --install` builds `Cransweep.app` and copies it to `~/Applications`. `scripts/bundle-linux.sh --install` builds the Linux archive and unpacks it into `~/.local`.

## Test

```sh
cargo test
cargo test --test window_robot --features robot
cargo test --test delete_robot --features robot
cargo test --test files_robot --features robot
cargo test --test force_robot --features robot
cargo test --test rows_robot --features robot
cargo test --test icon_robot --features robot
```

The window robot opens a hidden window, waits for the scan, opens a card and saves pictures to `target/captures`. It never presses a delete button. The delete robot makes a scratch home folder with build folders and a Codex worktree, with a read-only folder and a locked file among them. It runs the window there with only the rules that look in the home folder (`CRANSWEEP_RULES=builds,codex-worktrees,worktrees`), presses Delete on three cards in a row and checks that the deletes run to the end. A worktree with a file that is not committed and one that is not merged must still be there. Then the robot ticks both and presses Delete again. The file must be in a patch in the scratch home folder. The force robot makes two projects and starts a script that writes into both build folders all the time. It ticks one folder in use and deletes it. The results beside the output and the other folder must still be there. The files robot makes a scratch home folder with three films and puts the clock of the scan forty days ahead (`CRANSWEEP_LATER`, which only a build with the `robot` feature reads). It moves the slider to five years and to one day, ticks one film and deletes it. The other films must still be there. The rows robot opens a card with 130 rows, which is more than one GPU texture holds. It checks each row in the picture against the layout. `CRANPOSE_ROBOT_CAPTURE_SCALE=2` makes the pictures of the robots as sharp as on a Retina display. The icon robot draws `assets/icon.png` with Cranpose.

CI runs the format check, Clippy and the unit tests on macOS and Linux for each push and pull request. On Linux it also runs the robots, each on its own Xvfb display with the software Vulkan driver of Mesa. On macOS the robots need a GPU, so they run on a developer's Mac.

One unit test on Linux makes a bind mount in a user namespace of its own. It fails on a system that forbids this. On Ubuntu 24.04 or later `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` allows it.

## Release

Set `version` in `Cargo.toml`, commit, then push a tag with the same version:

```sh
git tag v0.1.0
git push origin v0.1.0
```

The Release workflow builds the disk image on a GitHub Mac runner and the Linux archive in a Debian 12 container on a GitHub Linux runner. It publishes both in one GitHub release. `scripts/check-entry.sh` starts the menu entry of the archive in a made-up home folder. A tag that differs from the version in `Cargo.toml` fails the run. A manual run of the workflow builds both the same way, signs and notarizes the disk image and publishes nothing.

The workflow signs, notarizes and staples the app when the repository has these secrets: `CRANSWEEP_MACOS_DEVID_P12_BASE64`, `CRANSWEEP_MACOS_DEVID_P12_PASSWORD`, `CRANSWEEP_ASC_API_KEY_P8_BASE64`, `CRANSWEEP_ASC_API_KEY_ID` and `CRANSWEEP_ASC_API_ISSUER_ID`. Without them the app gets an ad-hoc signature.

## License

Cransweep is available under the Apache License 2.0 or the MIT license, at your choice.

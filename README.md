# Cransweep
<img width="1041" height="1986" alt="image" src="https://github.com/user-attachments/assets/1b184be0-9730-4738-b91b-0fef366baa05" />

Cransweep finds the disk trash that comes back on a Mac and deletes it when you ask. The window is written with [Cranpose](https://github.com/samoylenkodmitry/Cranpose) and its Liquid components.

Each kind of trash has a rule in `src/rules.rs`:

| Rule | What it finds | In use when |
| --- | --- | --- |
| Build folders | the build output of Cargo, Gradle, CMake, SwiftPM and Flutter projects, `.cxx`, `.dart_tool`, `.godot` and `node_modules` under the home folder, outside Desktop, Documents, Downloads and Library. A folder that git tracks is source and stays. `node_modules` needs a lock file beside it and has no tick. A folder that git does not ignore can hold source, so it has no tick. A project outside git has no tick either, as a new build can differ from the one you kept. Cransweep also finds Cargo output under any name by the marker files of Cargo. Such a folder has a tick only beside its `Cargo.toml` and only when Cargo made all of it. | it changed in the last 20 minutes, or a process uses it. Cargo rewrites `.rustc_info.json` at each run, so that file does not count. |
| Codex worktrees | `~/.codex/worktrees/*`. A delete also removes the record of the worktree in its repository. | it changed in the last 8 hours, a process uses it or it holds work that no patch can save |
| Old git worktrees | the other folders that `git worktree add` made. A worktree has a tick when the main branch has its commits or the server deleted its branch after a push. | it changed in the last 8 hours, a process uses it or it holds work that no patch can save |
| Duplicate clones | clones of a repository that has another clone. The clone with the most worktrees stays, then the one that was used last. The others have no tick. | it changed in the last 8 hours, a process or another clone uses it or it holds work that no patch can save |
| Copies of projects | projects outside git that share half of their files or more, by path and size, with a clone or with another such project, for example the source that a test run copied. The clone stays. Without a clone the newest copy stays. A row says how much is the same and how many files differ. The copies have no tick. | it changed in the last 8 hours, a process uses it or a checkout in it has work that no patch can save |
| Series of folders | three or more folders or archives side by side whose names differ only in a date, a hash or a number, such as `run-1`, `run-2` and `run-3`. The older ones must take 500 MB or more together. In a checkout only entries that git ignores count. Names with numbers alone count only there. The newest one stays. The others have a row from 40 MB. They have no tick, as each can be the only copy of its files. | it changed in the last day, a process uses it, it holds the copy of a project that stays or a checkout in it has work that no patch can save |
| Agent scratch folders | the session folders of Claude Code in `/private/tmp/claude-<user id>` and the other entries there, whose names the agents chose. Ten or more entries that differ only in a random ending, such as the browser profiles of a test run, share a row. Entries of 50 MB or more have a row each. The rest shares one row. Cransweep also finds the scratch folder of each Antigravity task, `~/.gemini/*/brain/<task>/scratch`. Those have no tick, as macOS never cleans them and they can hold the only copy of a result. | it changed in the last day, a process uses it or a checkout in it has work that no patch can save |
| Old temporary files | the files and folders of yours in the temporary folder of your user and in `/private/tmp`, without the scratch folder of Claude Code. Entries of 50 MB or more and entries with a checkout have a row each. Ten or more entries that differ only in a random ending share a row. | it changed in the last day, a process uses it, it holds a socket or a checkout in it has work that no patch can save |
| CI caches | `~/ci-cache/*/*` and `~/actions-runner/*/_work` | a job runs. A workspace waits for the `Runner.Worker` process of its own runner only. |
| Browser code-sign copies | the copies of Chrome, Brave, Teams and Edge that macOS makes under `/var/folders/.../X` | the copy was made in the first 10 minutes of an app that still runs |
| App caches | the folders of `~/Library/Caches`, larger than 100 MB, without `com.apple.*` | its app runs, or it changed in the last 10 minutes |
| Metal archive folders | the `gpuarchiver-*` folders that macOS makes under `/var/folders/.../C/com.apple.gpuarchiver`, one for each Metal binary archive of a process | it changed in the last day |
| Package manager caches | the caches of uv, npm, bun, Homebrew, the GitHub CLI, the Dart analyzer, NuGet, LLDB and the Espressif tools. The packages of NuGet, Dart and Go and the spec repository of CocoaPods have no tick, as projects link to them or their download is long. The size of the spec repository is an estimate from its git index, as it has over a million files. | the tool runs |
| Cargo downloads | `~/.cargo/git/checkouts`, `~/.cargo/registry/src` and `cache`. The database of Cargo tells when a build last used each entry. | Cargo or rustc runs. An entry that no build used in the last 3 days waits only while the `Cargo.lock` of a running build names it. |
| Gradle caches | Gradle versions other than the two newest, the build cache, daemon logs and temporary files. The downloaded dependencies have no tick. | Gradle runs |
| Old Rust toolchains | toolchains that no `rust-toolchain` file in the projects pins | a process of the toolchain runs |
| Old IDE versions | settings, plugins and logs of Android Studio and JetBrains versions that have a newer version and no installed app. They have no tick. | it changed in the last 7 days |
| Xcode leftovers | DerivedData, compiled Clang modules, simulator runtimes without a simulator, data of deleted simulators, old device support. When macOS cannot list the simulators, all runtimes show without a tick. | Xcode runs |
| Android SDK extras | NDKs and build tools older than the two newest, system images that no emulator uses | an emulator runs |

Items in use show a warning with the reason and are never deleted. An item without a tick is free to go, but its delete costs more than a new build or download, so you pick it. A delete asks first and does not use the Trash. Deletes only reach paths at least two levels below the home folder, four levels below `/private/var/folders`, the entries of `/private/tmp` or the entries of the scratch folder of Claude Code. A folder there that holds sessions never goes whole.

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

Scans and deletes wait in one queue and run one after another. A card whose delete waits says so. A bar at the bottom of the window shows the step that runs: the check that the items are still free, the delete with the item, the bytes freed and the files removed, then the scan of what is left. A delete goes on past an entry that it can't remove. It gives a folder of the item write permission and unlocks a locked file when the system refuses the first try. After the delete, the card lists the items that stayed in use and the entries that failed.

Cransweep keeps the size of each rule at each scan in `~/Library/Application Support/Cransweep/history.json`. A card shows those sizes as bars and, after a delete, how much came back since then. The bytes freed are those that the disk got back: a file with a second name counts nothing, and a clone counts only the blocks that no other file shares. The folder around a deleted one keeps its date, so a worktree does not look new after the delete of its build folder.

## Download

The [releases](https://github.com/samoylenkodmitry/cransweep/releases) hold `cransweep-<version>.dmg` for Apple Silicon and macOS 14 or later. Open the disk image and drag Cransweep to Applications. A release without a Developer ID signature says so in its notes. macOS refuses such an app until you run once:

```sh
xattr -dr com.apple.quarantine /Applications/Cransweep.app
```

## Run

```sh
cargo run --release
```

`cargo run -- --list` prints the scan as text and deletes nothing.

`scripts/bundle-macos.sh --install` builds `Cransweep.app` and copies it to `~/Applications`.

## Test

```sh
cargo test
cargo test --test window_robot --features robot
cargo test --test delete_robot --features robot
cargo test --test rows_robot --features robot
cargo test --test icon_robot --features robot
```

The window robot opens a hidden window, waits for the scan, opens a card and saves pictures to `target/captures`. It never presses a delete button. The delete robot makes a scratch home folder with build folders and a Codex worktree, with a read-only folder and a locked file among them. It runs the window there with only the rules that look in the home folder (`CRANSWEEP_RULES=builds,codex-worktrees,worktrees`), presses Delete on three cards in a row and checks that the deletes run to the end. A worktree with a file that is not committed and one that is not merged must still be there. Then the robot ticks both and presses Delete again. The file must be in a patch in the scratch home folder. The rows robot opens a card with 130 rows, which is more than one GPU texture holds. It checks each row in the picture against the layout. `CRANPOSE_ROBOT_CAPTURE_SCALE=2` makes the pictures of the window and rows robots as sharp as on a Retina display. The icon robot draws `assets/icon.png` with Cranpose.

CI runs the format check, Clippy and the unit tests on each push and pull request. The robots need a GPU and run only on a developer's Mac.

## Release

Set `version` in `Cargo.toml`, commit, then push a tag with the same version:

```sh
git tag v0.1.0
git push origin v0.1.0
```

The Release workflow builds the disk image on a GitHub Mac runner and publishes it as a GitHub release. A tag that differs from the version in `Cargo.toml` fails the run. A manual run of the workflow builds, signs and notarizes the disk image the same way and publishes nothing.

The workflow signs, notarizes and staples the app when the repository has these secrets: `CRANSWEEP_MACOS_DEVID_P12_BASE64`, `CRANSWEEP_MACOS_DEVID_P12_PASSWORD`, `CRANSWEEP_ASC_API_KEY_P8_BASE64`, `CRANSWEEP_ASC_API_KEY_ID` and `CRANSWEEP_ASC_API_ISSUER_ID`. Without them the app gets an ad-hoc signature.

## License

Cransweep is available under the Apache License 2.0 or the MIT license, at your choice.

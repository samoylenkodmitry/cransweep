# Cransweep
<img width="1041" height="1986" alt="image" src="https://github.com/user-attachments/assets/1b184be0-9730-4738-b91b-0fef366baa05" />

Cransweep finds the disk trash that comes back on a Mac and deletes it when you ask. The window is written with [Cranpose](https://github.com/samoylenkodmitry/Cranpose) and its Liquid components.

Each kind of trash has a rule in `src/rules.rs`:

| Rule | What it finds | In use when |
| --- | --- | --- |
| Build folders | `target`, `build` and `.build` folders of Cargo, Gradle, CMake and SwiftPM projects under the home folder, outside Desktop, Documents, Downloads and Library. A folder that git tracks is source and stays. | it changed in the last 20 minutes. Cargo rewrites `.rustc_info.json` at each run, so that file does not count. |
| Codex worktrees | `~/.codex/worktrees/*`. A delete also runs `git worktree prune` in the repository. | it changed in the last 8 hours |
| CI caches | `~/ci-cache/*/*` and `~/actions-runner/*/_work` | a `Runner.Worker` process runs |
| Browser code-sign copies | the copies of Chrome, Brave, Teams and Edge that macOS makes under `/var/folders/.../X` | the copy is newer than the running app |
| App caches | the folders of `~/Library/Caches`, larger than 100 MB, without `com.apple.*` | its app runs, or it changed in the last 10 minutes |
| Metal archive folders | the `gpuarchiver-*` folders that macOS makes under `/var/folders/.../C/com.apple.gpuarchiver`, one for each Metal binary archive of a process | it changed in the last day |
| Package manager caches | the caches of uv, npm, bun and Homebrew | the tool runs |
| Cargo downloads | `~/.cargo/git/checkouts`, `~/.cargo/registry/src` and `cache` | Cargo or rustc runs |
| Old Gradle versions | Gradle caches and distributions other than the two newest versions | a daemon of the version runs |
| Old Rust toolchains | toolchains that no `rust-toolchain` file in the projects pins | a process of the toolchain runs |
| Xcode leftovers | DerivedData, simulator runtimes without a simulator, data of deleted simulators, old device support | Xcode runs |
| Android SDK extras | NDKs older than the two newest, system images that no emulator uses | an emulator runs |

Items in use show a warning and are never deleted. A delete asks first and does not use the Trash. Deletes only reach paths at least two levels below the home folder or four levels below `/private/var/folders`.

Scans and deletes wait in one queue and run one after another. A card whose delete waits says so. A bar at the top of the window shows the step that runs: the check that the items are still free, the delete with the item, the bytes freed and the files removed, then the scan of what is left. A delete goes on past an entry that it can't remove. It gives a folder of the item write permission and unlocks a locked file when the system refuses the first try. After the delete, the card lists the items that stayed in use and the entries that failed.

Cransweep keeps the size of each rule at each scan in `~/Library/Application Support/Cransweep/history.json`. A card shows those sizes as bars and, after a delete, how much came back since then.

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
cargo test --test icon_robot --features robot
```

The window robot opens a hidden window, waits for the scan, opens a card and saves pictures to `target/captures`. It never presses a delete button. The delete robot makes a scratch home folder with build folders and a Codex worktree, with a read-only folder and a locked file among them. It runs the window there with only the rules that look in the home folder (`CRANSWEEP_RULES=builds,codex-worktrees`), presses Delete on two cards in a row and checks that both deletes run to the end. The icon robot draws `assets/icon.png` with Cranpose.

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

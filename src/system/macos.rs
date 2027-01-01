//! macOS.

use std::collections::HashSet;
use std::fs;
use std::os::darwin::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use crate::fsutil::{Process, output};
use crate::programs::{Program, Swap};

/// What the window calls this computer.
pub const COMPUTER: &str = "Mac";
/// The temporary folder that all users of the computer share.
pub const SHARED_TEMP: &str = "/private/tmp";
/// The folder below home for the history of Cransweep.
pub const STATE_FOLDER: &str = "Library/Application Support/Cransweep";
/// Folders with programs that the desktop does not add to PATH.
pub const TOOL_FOLDERS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];
/// What a disk that does not answer can mean.
pub const SILENCE: &str = "does not answer, or macOS waits for your permission to read it";

/// The temporary folders of this user.
pub fn temp_folders() -> Vec<PathBuf> {
    let own = output("getconf", &["DARWIN_USER_TEMP_DIR"]).map(|path| {
        let path = PathBuf::from(path.trim());
        path.canonicalize().unwrap_or(path)
    });
    own.into_iter()
        .chain([PathBuf::from(SHARED_TEMP)])
        .collect()
}

/// Whether `path` is deep enough in a temporary folder to go: an entry of the
/// shared one, or four levels below /private/var/folders.
pub fn in_temp(path: &Path) -> bool {
    [
        ("/private/var/folders", 4),
        ("/var/folders", 4),
        (SHARED_TEMP, 1),
    ]
    .iter()
    .any(|(folder, least)| {
        path.strip_prefix(folder)
            .is_ok_and(|below| below.components().count() >= *least)
    })
}

/// Whether the system itself needs the entry `name` of a temporary folder.
pub fn reserved_temp(_name: &str) -> bool {
    false
}

/// Whether the folder `child` of home holds the data of apps.
pub fn holds_app_data(child: &str) -> bool {
    matches!(child, "Library" | "Applications" | ".Trash")
}

/// The line about the folder `folder` that a walk could not read.
pub fn refused(folder: &str) -> String {
    format!(
        "macOS does not let Cransweep read {folder}. System Settings > Privacy & Security > \
         Files & Folders allows it."
    )
}

/// The line about a disk that notes no reads. macOS says that in the card.
pub fn no_reads(_disk: &str, _path: &Path) -> Option<String> {
    None
}

/// The processes of this computer, read from `ps`.
pub fn processes(now: SystemTime) -> Vec<Process> {
    let Some(text) = output("ps", &["-axww", "-o", "pid=,etime=,command="]) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let (pid, line) = line.trim_start().split_once(' ')?;
            let (elapsed, command) = line.trim_start().split_once(' ')?;
            let seconds = elapsed_seconds(elapsed)?;
            let pid: u32 = pid.parse().ok()?;
            Some(Process {
                pid,
                started: now - Duration::from_secs(seconds),
                command: command.trim().to_owned(),
                folders: working_folder(pid).into_iter().collect(),
                file: program_file(pid),
            })
        })
        .collect()
}

/// The programs that run now, read from `ps`, which also tells those of other
/// users.
pub fn programs() -> Vec<Program> {
    let Some(text) = output(
        "ps",
        &["-axww", "-o", "pid=,ppid=,uid=,etime=,time=,rss=,command="],
    ) else {
        return Vec::new();
    };
    // SAFETY: the call only returns a number.
    let me = unsafe { libc::geteuid() };
    text.lines()
        .filter_map(|line| {
            let mut rest = line.trim_start();
            let mut next = || {
                let (word, after) = rest.split_once(' ')?;
                rest = after.trim_start();
                Some(word)
            };
            let pid = next()?.parse().ok()?;
            let parent = next()?.parse().ok()?;
            let own = next()?.parse::<libc::uid_t>().ok()? == me;
            let runs = Duration::from_secs(elapsed_seconds(next()?)?);
            let cpu = processor_time(next()?)?;
            let resident = next()?.parse::<u64>().ok()? * 1024;
            let command = rest.trim_end().to_owned();
            let about = own.then(|| about(pid)).flatten();
            let file = program_file(pid);
            // The call fails like this only when the file has no name any more.
            let file_gone = about.is_some()
                && file.is_none()
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT);
            let name = match (&file, &about) {
                (Some(file), _) => crate::fsutil::name(file),
                (None, Some(about)) => text_of(&about.pbi_name),
                (None, None) => command.rsplit('/').next().unwrap_or(&command).to_owned(),
            };
            let system = file.as_ref().is_some_and(|file| {
                ["/System/", "/usr/libexec/", "/usr/sbin/", "/sbin/"]
                    .iter()
                    .any(|folder| file.starts_with(folder))
            });
            Some(Program {
                pid,
                parent,
                started: about.as_ref().map(start_of),
                runs,
                cpu,
                memory: footprint(pid).unwrap_or(resident),
                name,
                command,
                own,
                system,
                file_gone,
            })
        })
        .collect()
}

/// When the program `pid` of this user started, while it runs.
pub fn started(pid: u32) -> Option<u64> {
    about(pid).as_ref().map(start_of)
}

/// The programs that launchd started and looks after.
pub fn services() -> Option<HashSet<u32>> {
    let text = output("launchctl", &["list"])?;
    let pids: HashSet<u32> = text
        .lines()
        .filter_map(|line| line.split('\t').next()?.parse().ok())
        .collect();
    (!pids.is_empty()).then_some(pids)
}

/// The memory of this computer.
pub fn memory() -> u64 {
    number(c"hw.memsize").unwrap_or_default()
}

/// The swap files. macOS makes them as it needs them and deletes them at a
/// restart.
pub fn swap(now: SystemTime) -> Option<Swap> {
    let usage: libc::xsw_usage = value(c"vm.swapusage")?;
    let boot: libc::timeval = value(c"kern.boottime")?;
    let boot = SystemTime::UNIX_EPOCH + Duration::from_secs(u64::try_from(boot.tv_sec).ok()?);
    Some(Swap {
        bytes: usage.xsu_total,
        runs: now.duration_since(boot).unwrap_or_default(),
    })
}

/// How the person gets rid of the load of a program of the system.
pub fn fresh_start(name: &str) -> Option<&'static str> {
    (name == "fseventsd").then_some(
        "It tells other programs about changed files and can grow for weeks. In Terminal, \
         sudo killall fseventsd ends it, then macOS starts a fresh one.",
    )
}

// What the kernel tells of the process `pid` of this user. An ended process
// that its parent did not ask about yet counts as gone.
fn about(pid: u32) -> Option<libc::proc_bsdinfo> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` has room for the `size` bytes that the call may fill.
    let filled = unsafe {
        libc::proc_pidinfo(
            libc::pid_t::try_from(pid).ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if filled != size {
        return None;
    }
    // SAFETY: the call filled the whole structure, which holds only numbers.
    let info = unsafe { info.assume_init() };
    (info.pbi_status != libc::SZOMB).then_some(info)
}

fn start_of(info: &libc::proc_bsdinfo) -> u64 {
    info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec
}

fn text_of(letters: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = letters
        .iter()
        .map(|letter| *letter as u8)
        .take_while(|letter| *letter != 0)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

// The memory of a process as Activity Monitor shows it, with the part that is
// compressed or in swap. macOS tells it for processes of this user only.
fn footprint(pid: u32) -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: `usage` has room for the structure of this version.
    let status = unsafe {
        libc::proc_pid_rusage(
            libc::c_int::try_from(pid).ok()?,
            libc::RUSAGE_INFO_V4,
            usage.as_mut_ptr().cast(),
        )
    };
    // SAFETY: the structure holds only numbers and was zeroed before the call.
    (status == 0).then(|| unsafe { usage.assume_init() }.ri_phys_footprint)
}

fn number(name: &std::ffi::CStr) -> Option<u64> {
    value(name)
}

// The value `name` of the kernel, when it has the size of a `T`. Each `T` here
// is made of numbers only.
fn value<T: Copy>(name: &std::ffi::CStr) -> Option<T> {
    let mut value = std::mem::MaybeUninit::<T>::zeroed();
    let mut size = size_of::<T>();
    // SAFETY: `value` has room for `size` bytes, and the call writes no more.
    let status = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            value.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    // SAFETY: the call filled the whole value, which is made of numbers.
    (status == 0 && size == size_of::<T>()).then(|| unsafe { value.assume_init() })
}

// `ps` writes processor time as minutes:seconds.hundredths.
fn processor_time(text: &str) -> Option<Duration> {
    let mut seconds = 0f64;
    for part in text.split(':') {
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
    }
    Duration::try_from_secs_f64(seconds).ok()
}

// `ps` writes elapsed time as [[dd-]hh:]mm:ss.
fn elapsed_seconds(text: &str) -> Option<u64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let mut seconds = 0u64;
    for part in clock.split(':') {
        seconds = seconds * 60 + part.parse::<u64>().ok()?;
    }
    Some(days * 86_400 + seconds)
}

// The working folder of a process. macOS tells it for processes of this
// user only.
fn working_folder(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = size_of::<libc::proc_vnodepathinfo>() as libc::c_int;
    // SAFETY: `info` has room for the `size` bytes that the call may fill.
    let filled = unsafe {
        libc::proc_pidinfo(
            libc::pid_t::try_from(pid).ok()?,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if filled != size {
        return None;
    }
    // SAFETY: the call filled the whole structure, which holds only numbers.
    let info = unsafe { info.assume_init() };
    let bytes: Vec<u8> = info
        .pvi_cdir
        .vip_path
        .iter()
        .flatten()
        .map(|byte| *byte as u8)
        .take_while(|byte| *byte != 0)
        .collect();
    (!bytes.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

// The file of the program that a process runs.
fn program_file(pid: u32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer has room for the bytes that the call may write.
    let length = unsafe {
        libc::proc_pidpath(
            libc::pid_t::try_from(pid).ok()?,
            path.as_mut_ptr().cast(),
            path.len() as u32,
        )
    };
    let path = path.get(..usize::try_from(length).ok()?)?;
    (!path.is_empty()).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(path)))
}

/// The open files of all processes, as `lsof` writes them. `lsof` fails for
/// the processes of other users and still tells the rest. `-b` keeps it from
/// calls that wait for a network share without an answer.
pub fn open_files() -> String {
    Command::new("lsof")
        .args(["-b", "-w", "-n", "-P", "-F", "cnR"])
        // An app opened from Finder has no language. `lsof` then writes the
        // letters outside ASCII as codes, and no path matches.
        .env("LC_ALL", "en_US.UTF-8")
        .output()
        .map(|result| String::from_utf8_lossy(&result.stdout).into_owned())
        .unwrap_or_default()
}

/// The bytes of a file that no other file and no snapshot shares. `None` on a
/// disk that does not tell them.
pub fn private_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    // The kernel packs the answer to 4 bytes.
    #[repr(C, packed(4))]
    struct Answer {
        length: u32,
        returned: libc::attribute_set_t,
        private: i64,
    }
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        // With the option for extended attributes the call reads them from
        // the fork group.
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE,
    };
    let mut answer = std::mem::MaybeUninit::<Answer>::zeroed();
    // SAFETY: `path` is a valid C string, and the call writes at most the
    // size of `Answer` into `answer`.
    let status = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut wanted).cast(),
            answer.as_mut_ptr().cast(),
            size_of::<Answer>(),
            libc::FSOPT_NOFOLLOW | libc::FSOPT_ATTR_CMN_EXTENDED,
        )
    };
    if status != 0 {
        return None;
    }
    // SAFETY: the structure holds only numbers and was zeroed before the call.
    let answer = unsafe { answer.assume_init() };
    let returned = answer.returned;
    if returned.forkattr & libc::ATTR_CMNEXT_PRIVATESIZE == 0 {
        return None;
    }
    let private = answer.private;
    u64::try_from(private).ok()
}

/// Whether something is mounted at the folder `path` although it has the
/// device number of the folder around it. macOS has no such mounts.
pub fn hidden_mount(_path: &Path) -> bool {
    false
}

/// Whether the file `path` with `meta` has a lock, such as that of Finder.
pub fn locked(_path: &Path, meta: &fs::Metadata) -> bool {
    const LOCKS: u32 = libc::UF_IMMUTABLE | libc::UF_APPEND | libc::SF_IMMUTABLE | libc::SF_APPEND;
    meta.st_flags() & LOCKS != 0
}

/// Clears the user immutable and append-only flags of `path`, if it has one.
pub fn unlock(path: &Path) {
    const LOCKS: u32 = libc::UF_IMMUTABLE | libc::UF_APPEND;
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.st_flags() & LOCKS == 0 {
        return;
    }
    let _ = Command::new("chflags")
        .args(["-h", "nouchg,nouappnd"])
        .arg(path)
        .output();
}

/// iCloud can keep only the name of a folder on this Mac. A read of it then
/// waits for the server. With this policy the read fails at once for the
/// thread that calls it, and the walk goes on.
pub fn leave_the_cloud() {
    // The names in <sys/resource.h>: IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
    // IOPOL_SCOPE_THREAD and IOPOL_MATERIALIZE_DATALESS_FILES_OFF.
    const MATERIALIZE: libc::c_int = 3;
    const THREAD: libc::c_int = 1;
    const OFF: libc::c_int = 1;
    unsafe extern "C" {
        fn setiopolicy_np(
            kind: libc::c_int,
            scope: libc::c_int,
            policy: libc::c_int,
        ) -> libc::c_int;
    }
    // SAFETY: the call takes three numbers and changes only this thread.
    if unsafe { setiopolicy_np(MATERIALIZE, THREAD, OFF) } != 0 {
        log::warn!("cransweep: a walk can wait for iCloud");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_times_of_ps_have_their_seconds() {
        assert_eq!(elapsed_seconds("14-11:41:50"), Some(1_251_710));
        assert_eq!(elapsed_seconds("01:05"), Some(65));
        let minutes = processor_time("1443:18.69").unwrap();
        assert_eq!(minutes.as_millis(), 86_598_690);
        assert_eq!(processor_time("x"), None);
    }

    #[test]
    fn the_kernel_tells_the_memory_and_the_swap() {
        assert!(memory() > 1_000_000_000);
        let swap = swap(SystemTime::now()).unwrap();
        assert!(!swap.runs.is_zero());
    }
}

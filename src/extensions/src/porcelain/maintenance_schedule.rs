//! `git maintenance start` and `git maintenance stop`: the background schedule
//! (builtin/gc.c:1892-3063).
//!
//! `start` installs one scheduler's hourly, daily and weekly entries, each of which
//! runs `git for-each-repo --keep-going --config=maintenance.repo maintenance run
//! --schedule=<frequency>`, after removing whatever every other available scheduler
//! carries; `stop` removes the entries of every available scheduler. Both hold
//! `<objdir>/schedule.lock` throughout (update_background_schedule()).
//!
//! The four schedulers are launchd (`launchctl` plus a plist under
//! `~/Library/LaunchAgents`), cron (a delimited region of `crontab -l`), systemd
//! user timers (unit files under `$XDG_CONFIG_HOME/systemd/user` plus
//! `systemctl --user`) and Windows Task Scheduler (`schtasks` fed an XML file).
//!
//! `GIT_TEST_MAINT_SCHEDULER` replaces the scheduler commands with mocks, exactly
//! as git's test suite uses it (get_schedule_cmd(), builtin/gc.c:1931-1969): a
//! scheduler named in it is available and runs the mock, one absent from it is
//! unavailable, and the random minute is pinned to 13.

use anyhow::Result;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// `enum scheduler` (builtin/gc.c:2868-2875), without `SCHEDULER_INVALID`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Scheduler {
    Auto,
    Cron,
    Systemd,
    Launchctl,
    Schtasks,
}

/// `scheduler_fn[]`'s order (builtin/gc.c:2877-2903): the order `stop` and the
/// clean-up half of `start` visit the schedulers in.
const ALL: [Scheduler; 4] = [Scheduler::Cron, Scheduler::Systemd, Scheduler::Launchctl, Scheduler::Schtasks];

#[derive(Clone, Copy)]
enum Frequency {
    Hourly,
    Daily,
    Weekly,
}

const FREQUENCIES: [Frequency; 3] = [Frequency::Hourly, Frequency::Daily, Frequency::Weekly];

/// `get_frequency()` (builtin/gc.c:1823-1835).
fn frequency_name(f: Frequency) -> &'static str {
    match f {
        Frequency::Hourly => "hourly",
        Frequency::Daily => "daily",
        Frequency::Weekly => "weekly",
    }
}

/// `parse_scheduler()` (builtin/gc.c:2905-2922): case-insensitive, with `cron`
/// and `systemd` as aliases.
pub(super) fn parse_scheduler(value: &str) -> Option<Scheduler> {
    let v = value.to_ascii_lowercase();
    match v.as_str() {
        "auto" => Some(Scheduler::Auto),
        "cron" | "crontab" => Some(Scheduler::Cron),
        "systemd" | "systemd-timer" => Some(Scheduler::Systemd),
        "launchctl" => Some(Scheduler::Launchctl),
        "schtasks" => Some(Scheduler::Schtasks),
        _ => None,
    }
}

/// `scheduler_fn[].name` (builtin/gc.c:2877-2903).
fn scheduler_name(s: Scheduler) -> &'static str {
    match s {
        Scheduler::Cron => "crontab",
        Scheduler::Systemd => "systemctl",
        Scheduler::Launchctl => "launchctl",
        Scheduler::Schtasks => "schtasks",
        Scheduler::Auto => unreachable!("resolve_scheduler() runs first"),
    }
}

/// `get_schedule_cmd()` (builtin/gc.c:1931-1969): `None` when
/// `GIT_TEST_MAINT_SCHEDULER` is unset; otherwise whether `cmd` is one of its
/// `<scheduler>:<mock>` pairs, and the command to run — the mock, or `cmd` itself.
/// A list item splits into exactly two fields or is skipped
/// (`string_list_split_in_place(&pair, item, ":", 2) != 2`).
fn schedule_cmd(cmd: &str) -> (Option<bool>, String) {
    let Ok(testing) = std::env::var("GIT_TEST_MAINT_SCHEDULER") else {
        return (None, cmd.to_string());
    };
    for item in testing.split(',') {
        let pair: Vec<&str> = item.split(':').collect();
        if pair.len() == 2 && pair[0] == cmd {
            return (Some(true), pair[1].to_string());
        }
    }
    (Some(false), cmd.to_string())
}

/// A uniformly drawn value below `n`, standing in for `rand()` and `git_rand()`.
fn random_below(n: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(std::process::id() as u64);
    h.finish() % n
}

/// `get_random_minute()` (builtin/gc.c:1971-1978): 13 under test, otherwise
/// `git_rand() % 60`.
fn random_minute() -> u32 {
    if std::env::var_os("GIT_TEST_MAINT_SCHEDULER").is_some() {
        return 13;
    }
    random_below(60) as u32
}

/// `strvec_split()` (strvec.c:110-128): whitespace-separated words.
fn split_cmd(cmd: &str) -> Vec<String> {
    cmd.split_ascii_whitespace().map(str::to_string).collect()
}

/// How a child's stdio is wired, mirroring `child_process`'s `no_stdout`,
/// `no_stderr` and `no_stdin` and an `out` descriptor.
#[derive(Default)]
struct Io {
    no_stdin: bool,
    no_stdout: bool,
    no_stderr: bool,
    stdout_to: Option<std::fs::File>,
    silent_exec_failure: bool,
}

/// `start_command()` + `finish_command()`: `Err(())` when the program could not
/// be started — after reporting it the way run-command.c does unless
/// `silent_exec_failure` (`error: cannot run <cmd>` for a PATH lookup that failed,
/// run-command.c:432-441, `fatal: cannot exec '<path>'` from the child for a path,
/// :403) — else whether it exited 0.
fn run(argv: &[String], io: Io) -> std::result::Result<bool, ()> {
    let Some((program, args)) = argv.split_first() else {
        return Err(());
    };
    let mut command = Command::new(program);
    command.args(args);
    if io.no_stdin {
        command.stdin(Stdio::null());
    }
    if let Some(file) = io.stdout_to {
        command.stdout(file);
    } else if io.no_stdout {
        command.stdout(Stdio::null());
    }
    if io.no_stderr {
        command.stderr(Stdio::null());
    }
    match command.status() {
        Ok(status) => Ok(status.success()),
        Err(e) => {
            if !io.silent_exec_failure {
                let reason = crate::external::strerror(&e);
                if program.contains('/') {
                    eprintln!("fatal: cannot exec '{program}': {reason}");
                } else {
                    eprintln!("error: cannot run {program}: {reason}");
                }
            }
            Err(())
        }
    }
}

/// The `-c` pairs every scheduled run is given (builtin/gc.c:1837-1841).
const EXTRA_CONFIG: [&str; 2] = ["credential.interactive=false", "core.askPass=true"];

/// `get_extra_config_parameters()` (builtin/gc.c:1843-1856): `-c <pair> ` each.
fn extra_config_parameters() -> String {
    EXTRA_CONFIG.iter().map(|s| format!("-c {s} ")).collect()
}

/// `get_extra_launchctl_strings()` (builtin/gc.c:1858-1871).
fn extra_launchctl_strings() -> String {
    EXTRA_CONFIG
        .iter()
        .map(|s| format!("<string>-c</string>\n<string>{s}</string>\n"))
        .collect()
}

/// `safe_create_leading_directories()` for a file we are about to write.
fn create_leading_directories(filename: &Path) -> bool {
    filename.parent().is_none_or(|dir| std::fs::create_dir_all(dir).is_ok())
}

/// `warn_on_fopen_errors()` (wrapper.c): every failure but a missing path warns.
fn fopen_or_warn(path: &Path) -> Option<std::fs::File> {
    match std::fs::File::create(path) {
        Ok(f) => Some(f),
        Err(e) => {
            if !matches!(e.raw_os_error(), Some(libc::ENOENT) | Some(libc::ENOTDIR)) {
                eprintln!("warning: unable to access '{}': {}", path.display(), crate::external::strerror(&e));
            }
            None
        }
    }
}

/// `unlink()` that tolerates a missing file, as `is_missing_file_error()` does:
/// `Err` carries the `strerror()` text of any other failure.
fn unlink_existing(path: &Path) -> std::result::Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT) | Some(libc::ENOTDIR)) => Ok(()),
        Err(e) => Err(crate::external::strerror(&e)),
    }
}

// ---------------------------------------------------------------------------
// launchd
// ---------------------------------------------------------------------------

/// `is_launchctl_available()` (builtin/gc.c:1980-1991).
fn is_launchctl_available() -> bool {
    match schedule_cmd("launchctl").0 {
        Some(available) => available,
        None => cfg!(target_os = "macos"),
    }
}

/// `launchctl_service_name()` (builtin/gc.c:1993-1998).
fn launchctl_service_name(frequency: &str) -> String {
    format!("org.git-scm.git.{frequency}")
}

/// `launchctl_service_filename()` (builtin/gc.c:2000-2012):
/// `~/Library/LaunchAgents/<name>.plist`, through `interpolate_path()`.
fn launchctl_service_filename(name: &str) -> Result<PathBuf> {
    let filename = format!("~/Library/LaunchAgents/{name}.plist");
    crate::setup::interpolate_path(&filename)
        .ok_or_else(|| crate::fatal::die(format!("failed to expand path '{filename}'")))
}

/// `launchctl_get_uid()` (builtin/gc.c:2014-2017).
fn launchctl_uid() -> String {
    // Safety: getuid() cannot fail.
    format!("gui/{}", unsafe { libc::getuid() })
}

/// `launchctl_boot_plist()` (builtin/gc.c:2019-2043): `bootstrap` or `bootout`
/// with stdout and stderr discarded; a launchctl that cannot be started dies.
fn launchctl_boot_plist(enable: bool, filename: &Path) -> Result<bool> {
    let (_, cmd) = schedule_cmd("launchctl");
    let mut argv = split_cmd(&cmd);
    argv.push(if enable { "bootstrap" } else { "bootout" }.to_string());
    argv.push(launchctl_uid());
    argv.push(filename.to_string_lossy().into_owned());
    run(&argv, Io { no_stdout: true, no_stderr: true, ..Io::default() })
        .map_err(|()| crate::fatal::die("failed to start launchctl"))
}

/// `launchctl_remove_plist()` (builtin/gc.c:2045-2055): boot the service out,
/// then unlink its plist whatever launchctl said.
fn launchctl_remove_plist(frequency: Frequency) -> Result<bool> {
    let name = launchctl_service_name(frequency_name(frequency));
    let filename = launchctl_service_filename(&name)?;
    let ok = launchctl_boot_plist(false, &filename)?;
    let _ = std::fs::remove_file(&filename);
    Ok(ok)
}

/// `launchctl_remove_plists()` (builtin/gc.c:2057-2062): short-circuits on the
/// first failure.
fn launchctl_remove_plists() -> Result<bool> {
    for f in FREQUENCIES {
        if !launchctl_remove_plist(f)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `launchctl_list_contains_plist()` (builtin/gc.c:2064-2079).
fn launchctl_list_contains_plist(name: &str, cmd: &str) -> Result<bool> {
    let mut argv = split_cmd(cmd);
    argv.push("list".to_string());
    argv.push(name.to_string());
    run(&argv, Io { no_stdout: true, no_stderr: true, ..Io::default() })
        .map_err(|()| crate::fatal::die("failed to start launchctl"))
}

/// `launchctl_schedule_plist()` (builtin/gc.c:2081-2191).
fn launchctl_schedule_plist(repo: &gix::Repository, exec_path: &str, frequency: Frequency) -> Result<bool> {
    let freq = frequency_name(frequency);
    let name = launchctl_service_name(freq);
    let filename = launchctl_service_filename(&name)?;
    let minute = random_minute();
    let (_, cmd) = schedule_cmd("launchctl");

    let mut plist = format!(
        "<?xml version=\"1.0\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{name}</string>\n\
         <key>ProgramArguments</key>\n\
         <array>\n\
         <string>{exec_path}/git</string>\n\
         <string>--exec-path={exec_path}</string>\n\
         {extra}<string>for-each-repo</string>\n\
         <string>--keep-going</string>\n\
         <string>--config=maintenance.repo</string>\n\
         <string>maintenance</string>\n\
         <string>run</string>\n\
         <string>--schedule={freq}</string>\n\
         </array>\n\
         <key>StartCalendarInterval</key>\n\
         <array>\n",
        extra = extra_launchctl_strings(),
    );
    match frequency {
        Frequency::Hourly => {
            for hour in 1..=23 {
                plist.push_str(&format!(
                    "<dict>\n<key>Hour</key><integer>{hour}</integer>\n<key>Minute</key><integer>{minute}</integer>\n</dict>\n"
                ));
            }
        }
        Frequency::Daily => {
            for day in 1..=6 {
                plist.push_str(&format!(
                    "<dict>\n<key>Weekday</key><integer>{day}</integer>\n<key>Hour</key><integer>0</integer>\n<key>Minute</key><integer>{minute}</integer>\n</dict>\n"
                ));
            }
        }
        Frequency::Weekly => {
            plist.push_str(&format!(
                "<dict>\n<key>Weekday</key><integer>0</integer>\n<key>Hour</key><integer>0</integer>\n<key>Minute</key><integer>{minute}</integer>\n</dict>\n"
            ));
        }
    }
    plist.push_str("</array>\n</dict>\n</plist>\n");

    if !create_leading_directories(&filename) {
        crate::git_fatal!("failed to create directories for '{}'", filename.display());
    }

    // `gc.launchctlPlistLockTimeoutMs`, 150 ms by default, then
    // `hold_lock_file_for_update_timeout(..., LOCK_DIE_ON_ERROR, ...)`.
    let timeout_ms = repo
        .config_snapshot()
        .integer("gc.launchctlplistlocktimeoutms")
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or(150);
    let lock = LockFile::hold_timeout(&filename, timeout_ms)
        .map_err(|e| crate::fatal::die(unable_to_lock_message(&filename, &e)))?;

    // Already there, with these contents, and registered: nothing to do.
    let unchanged = std::fs::read(&filename).is_ok_and(|have| have == plist.as_bytes())
        && launchctl_list_contains_plist(&name, &cmd)?;
    if unchanged {
        drop(lock);
    } else {
        if lock.commit(plist.as_bytes()).is_err() {
            let e = std::io::Error::last_os_error();
            crate::git_fatal!("could not write '{}': {}", filename.display(), crate::external::strerror(&e));
        }
        // bootout might fail if not already running, so ignore
        launchctl_boot_plist(false, &filename)?;
        if !launchctl_boot_plist(true, &filename)? {
            crate::git_fatal!("failed to bootstrap service {}", filename.display());
        }
    }
    Ok(true)
}

/// `launchctl_update_schedule()` (builtin/gc.c:2203-2209).
fn launchctl_update_schedule(repo: &gix::Repository, run_maintenance: bool) -> Result<bool> {
    if !run_maintenance {
        return launchctl_remove_plists();
    }
    let exec_path = crate::exec_path();
    for f in FREQUENCIES {
        if !launchctl_schedule_plist(repo, &exec_path, f)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// Windows Task Scheduler
// ---------------------------------------------------------------------------

/// `is_schtasks_available()` (builtin/gc.c:2211-2222).
fn is_schtasks_available() -> bool {
    match schedule_cmd("schtasks").0 {
        Some(available) => available,
        None => cfg!(windows),
    }
}

/// `schtasks_task_name()` (builtin/gc.c:2224-2229).
fn schtasks_task_name(frequency: &str) -> String {
    format!("Git Maintenance ({frequency})")
}

/// `schtasks_remove_task()` (builtin/gc.c:2231-2246): `run_command()` with
/// stdio inherited.
fn schtasks_remove_task(frequency: Frequency) -> bool {
    let (_, cmd) = schedule_cmd("schtasks");
    let mut argv = split_cmd(&cmd);
    let name = schtasks_task_name(frequency_name(frequency));
    argv.extend(["/delete", "/tn", &name, "/f"].map(str::to_string));
    run(&argv, Io::default()) == Ok(true)
}

/// `schtasks_schedule_task()` (builtin/gc.c:2255-2367): the task XML goes to a
/// `<commondir>/schedule_<frequency>_XXXXXX` tempfile handed to `/create ... /xml`
/// and deleted afterwards.
fn schtasks_schedule_task(repo: &gix::Repository, exec_path: &str, frequency: Frequency) -> Result<bool> {
    let freq = frequency_name(frequency);
    let name = schtasks_task_name(freq);
    let minute = random_minute();
    let (_, cmd) = schedule_cmd("schtasks");

    // `repo_get_common_dir()` is the git directory setup found, made absolute
    // by joining it to the directory git runs in: `<top>/.git`, or `<cwd>/.` for
    // a bare repository entered at its root.
    let common = git_spelled_absolute(repo, repo.common_dir());
    let template = PathBuf::from(format!("{common}/schedule_{freq}_"));
    let Some((path, mut file)) = mks_tempfile(&template) else {
        crate::git_fatal!("failed to create temp xml file");
    };
    let _cleanup = RemoveOnDrop(path.clone());

    let mut xml = String::from(
        "<?xml version=\"1.0\" ?>\n\
         <Task version=\"1.4\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
         <Triggers>\n\
         <CalendarTrigger>\n",
    );
    match frequency {
        Frequency::Hourly => xml.push_str(&format!(
            "<StartBoundary>2020-01-01T01:{minute:02}:00</StartBoundary>\n\
             <Enabled>true</Enabled>\n\
             <ScheduleByDay>\n\
             <DaysInterval>1</DaysInterval>\n\
             </ScheduleByDay>\n\
             <Repetition>\n\
             <Interval>PT1H</Interval>\n\
             <Duration>PT23H</Duration>\n\
             <StopAtDurationEnd>false</StopAtDurationEnd>\n\
             </Repetition>\n"
        )),
        Frequency::Daily => xml.push_str(&format!(
            "<StartBoundary>2020-01-01T00:{minute:02}:00</StartBoundary>\n\
             <Enabled>true</Enabled>\n\
             <ScheduleByWeek>\n\
             <DaysOfWeek>\n\
             <Monday />\n\
             <Tuesday />\n\
             <Wednesday />\n\
             <Thursday />\n\
             <Friday />\n\
             <Saturday />\n\
             </DaysOfWeek>\n\
             <WeeksInterval>1</WeeksInterval>\n\
             </ScheduleByWeek>\n"
        )),
        Frequency::Weekly => xml.push_str(&format!(
            "<StartBoundary>2020-01-01T00:{minute:02}:00</StartBoundary>\n\
             <Enabled>true</Enabled>\n\
             <ScheduleByWeek>\n\
             <DaysOfWeek>\n\
             <Sunday />\n\
             </DaysOfWeek>\n\
             <WeeksInterval>1</WeeksInterval>\n\
             </ScheduleByWeek>\n"
        )),
    }
    xml.push_str(&format!(
        "</CalendarTrigger>\n\
         </Triggers>\n\
         <Principals>\n\
         <Principal id=\"Author\">\n\
         <LogonType>InteractiveToken</LogonType>\n\
         <RunLevel>LeastPrivilege</RunLevel>\n\
         </Principal>\n\
         </Principals>\n\
         <Settings>\n\
         <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n\
         <Enabled>true</Enabled>\n\
         <Hidden>true</Hidden>\n\
         <UseUnifiedSchedulingEngine>true</UseUnifiedSchedulingEngine>\n\
         <WakeToRun>false</WakeToRun>\n\
         <ExecutionTimeLimit>PT72H</ExecutionTimeLimit>\n\
         <Priority>7</Priority>\n\
         </Settings>\n\
         <Actions Context=\"Author\">\n\
         <Exec>\n\
         <Command>\"{exec_path}\\headless-git.exe\"</Command>\n\
         <Arguments>--exec-path=\"{exec_path}\" {extra} for-each-repo --keep-going --config=maintenance.repo maintenance run --schedule={freq}</Arguments>\n\
         </Exec>\n\
         </Actions>\n\
         </Task>\n",
        extra = extra_config_parameters(),
    ));
    let _ = file.write_all(xml.as_bytes());
    drop(file);

    let mut argv = split_cmd(&cmd);
    argv.extend(["/create", "/tn", &name, "/f", "/xml"].map(str::to_string));
    argv.push(path.to_string_lossy().into_owned());
    run(&argv, Io { no_stdout: true, no_stderr: true, ..Io::default() })
        .map_err(|()| crate::fatal::die("failed to start schtasks"))
}

/// `schtasks_update_schedule()` (builtin/gc.c:2378-2384); both halves
/// short-circuit on the first failure.
fn schtasks_update_schedule(repo: &gix::Repository, run_maintenance: bool) -> Result<bool> {
    if !run_maintenance {
        return Ok(FREQUENCIES.iter().all(|&f| schtasks_remove_task(f)));
    }
    let exec_path = crate::exec_path();
    for f in FREQUENCIES {
        if !schtasks_schedule_task(repo, &exec_path, f)? {
            return Ok(false);
        }
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// cron
// ---------------------------------------------------------------------------

/// `check_crontab_process()` (builtin/gc.c:2386-2402): `crontab -l` can be
/// started at all; its exit code is ignored.
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn check_crontab_process(cmd: &str) -> bool {
    let mut argv = split_cmd(cmd);
    argv.push("-l".to_string());
    run(
        &argv,
        Io { no_stdin: true, no_stdout: true, no_stderr: true, silent_exec_failure: true, ..Io::default() },
    )
    .is_ok()
}

/// `is_crontab_available()` (builtin/gc.c:2404-2428). On macOS git refuses cron
/// outright: it "requires special permissions and will create a UI alert".
fn is_crontab_available() -> bool {
    let (testing, cmd) = schedule_cmd("crontab");
    if let Some(available) = testing {
        return available;
    }
    if cfg!(target_os = "macos") {
        let _ = cmd;
        false
    } else {
        check_crontab_process(&cmd)
    }
}

const BEGIN_LINE: &str = "# BEGIN GIT MAINTENANCE SCHEDULE";
const END_LINE: &str = "# END GIT MAINTENANCE SCHEDULE";

/// `crontab_update_schedule()` (builtin/gc.c:2433-2540): `crontab -l` writes the
/// current table into the schedule lock file, which is read back with the old
/// git region filtered out (and the new one appended) into a
/// `$TMPDIR/.git_cron_edit_tmpXXXXXX` file that `crontab <file>` installs.
fn crontab_update_schedule(run_maintenance: bool, lock: &mut std::fs::File) -> bool {
    use std::io::{Read as _, Seek as _};
    let minute = random_minute();
    let (_, cmd) = schedule_cmd("crontab");

    let mut list = split_cmd(&cmd);
    list.push("-l".to_string());
    let Ok(out) = lock.try_clone() else {
        eprintln!("error: failed to run 'crontab -l'; your system might not support 'cron'");
        return false;
    };
    // `crontab_list.in = -1`: a pipe that is closed straight away.
    if run(&list, Io { no_stdin: true, stdout_to: Some(out), ..Io::default() }).is_err() {
        eprintln!("error: failed to run 'crontab -l'; your system might not support 'cron'");
        return false;
    }

    // `mks_tempfile_t()` (tempfile.c:185-194): `"%s/%s"` of `$TMPDIR`, or `/tmp`
    // when it is unset, and the template, so a trailing `/` is kept doubled.
    let tmpdir = std::env::var_os("TMPDIR").unwrap_or_else(|| "/tmp".into());
    let mut template = tmpdir;
    template.push("/.git_cron_edit_tmp");
    let Some((tmp_path, mut cron_in)) = mks_tempfile(Path::new(&template)) else {
        eprintln!("error: failed to create crontab temporary file");
        return false;
    };
    let _cleanup = RemoveOnDrop(tmp_path.clone());

    let mut current = Vec::new();
    let _ = lock.rewind();
    let _ = lock.read_to_end(&mut current);

    let mut new_table = Vec::new();
    let mut in_old_region = false;
    // strbuf_getline_lf(): a final line without its newline still counts.
    let mut lines: Vec<&[u8]> = current.split(|&b| b == b'\n').collect();
    if current.ends_with(b"\n") || current.is_empty() {
        lines.pop();
    }
    for line in lines {
        if !in_old_region && line == BEGIN_LINE.as_bytes() {
            in_old_region = true;
        } else if in_old_region && line == END_LINE.as_bytes() {
            in_old_region = false;
        } else if !in_old_region {
            new_table.extend_from_slice(line);
            new_table.push(b'\n');
        }
    }

    if run_maintenance {
        let exec_path = crate::exec_path();
        let extra = extra_config_parameters();
        new_table.extend_from_slice(
            format!(
                "{BEGIN_LINE}\n\
                 # The following schedule was created by Git\n\
                 # Any edits made in this region might be\n\
                 # replaced in the future by a Git command.\n\n"
            )
            .as_bytes(),
        );
        for (hours, days, freq) in [("1-23", "*", "hourly"), ("0", "1-6", "daily"), ("0", "0", "weekly")] {
            new_table.extend_from_slice(
                format!(
                    "{minute} {hours} * * {days} \"{exec_path}/git\" --exec-path=\"{exec_path}\" {extra} for-each-repo --keep-going --config=maintenance.repo maintenance run --schedule={freq}\n"
                )
                .as_bytes(),
            );
        }
        new_table.extend_from_slice(format!("\n{END_LINE}\n").as_bytes());
    }
    let _ = cron_in.write_all(&new_table);
    let _ = cron_in.flush();

    let mut edit = split_cmd(&cmd);
    edit.push(tmp_path.to_string_lossy().into_owned());
    match run(&edit, Io::default()) {
        Err(()) => {
            eprintln!("error: failed to run 'crontab'; your system might not support 'cron'");
            false
        }
        Ok(false) => {
            eprintln!("error: 'crontab' died");
            false
        }
        Ok(true) => true,
    }
}

// ---------------------------------------------------------------------------
// systemd
// ---------------------------------------------------------------------------

/// `real_is_systemd_timer_available()` (builtin/gc.c:2542-2557).
fn real_is_systemd_timer_available() -> bool {
    let argv = ["systemctl", "--user", "list-timers"].map(str::to_string);
    run(
        &argv,
        Io { no_stdin: true, no_stdout: true, no_stderr: true, silent_exec_failure: true, ..Io::default() },
    ) == Ok(true)
}

/// `is_systemd_timer_available()` (builtin/gc.c:2559-2567).
fn is_systemd_timer_available() -> bool {
    match schedule_cmd("systemctl").0 {
        Some(available) => available,
        None => real_is_systemd_timer_available(),
    }
}

/// `xdg_config_home_systemd()` → `xdg_config_home_for("systemd/user", ...)`
/// (path.c:1545-1560).
fn xdg_config_home_systemd(filename: &str) -> Option<PathBuf> {
    if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(config_home).join("systemd/user").join(filename));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config/systemd/user").join(filename))
}

/// `SYSTEMD_UNIT_FORMAT` (builtin/gc.c:2574).
fn systemd_unit(frequency: &str, suffix: &str) -> String {
    format!("git-maintenance@{frequency}.{suffix}")
}

/// `unlink()` of one unit file, reported as `error: failed to delete` (or, for
/// the stale timer template, a `warning:`).
fn systemd_delete(name: &str, level: &str) -> bool {
    let Some(filename) = xdg_config_home_systemd(name) else {
        return true;
    };
    match unlink_existing(&filename) {
        Ok(()) => true,
        Err(reason) => {
            eprintln!("{level}: failed to delete '{}': {reason}", filename.display());
            false
        }
    }
}

/// `systemd_timer_write_timer_file()` (builtin/gc.c:2604-2672).
fn systemd_timer_write_timer_file(frequency: Frequency, minute: u32) -> bool {
    let freq = frequency_name(frequency);
    let Some(filename) = xdg_config_home_systemd(&systemd_unit(freq, "timer")) else {
        return false;
    };
    if !create_leading_directories(&filename) {
        eprintln!("error: failed to create directories for '{}'", filename.display());
        return false;
    }
    let Some(mut file) = fopen_or_warn(&filename) else {
        return false;
    };
    let pattern = match frequency {
        Frequency::Hourly => format!("*-*-* 1..23:{minute:02}:00"),
        Frequency::Daily => format!("Tue..Sun *-*-* 0:{minute:02}:00"),
        Frequency::Weekly => format!("Mon 0:{minute:02}:00"),
    };
    let unit = format!(
        "# This file was created and is maintained by Git.\n\
         # Any edits made in this file might be replaced in the future\n\
         # by a Git command.\n\
         \n\
         [Unit]\n\
         Description=Optimize Git repositories data\n\
         \n\
         [Timer]\n\
         OnCalendar={pattern}\n\
         Persistent=true\n\
         \n\
         [Install]\n\
         WantedBy=timers.target\n"
    );
    if file.write_all(unit.as_bytes()).is_err() {
        eprintln!("error: failed to write to '{}'", filename.display());
        return false;
    }
    true
}

/// `systemd_timer_write_service_template()` (builtin/gc.c:2681-2738).
fn systemd_timer_write_service_template(exec_path: &str) -> bool {
    let Some(filename) = xdg_config_home_systemd(&systemd_unit("", "service")) else {
        return false;
    };
    if !create_leading_directories(&filename) {
        eprintln!("error: failed to create directories for '{}'", filename.display());
        return false;
    }
    let Some(mut file) = fopen_or_warn(&filename) else {
        return false;
    };
    let unit = format!(
        "# This file was created and is maintained by Git.\n\
         # Any edits made in this file might be replaced in the future\n\
         # by a Git command.\n\
         \n\
         [Unit]\n\
         Description=Optimize Git repositories data\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart=\"{exec_path}/git\" --exec-path=\"{exec_path}\" {extra} for-each-repo --keep-going --config=maintenance.repo maintenance run --schedule=%i\n\
         LockPersonality=yes\n\
         MemoryDenyWriteExecute=yes\n\
         NoNewPrivileges=yes\n\
         RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_VSOCK\n\
         RestrictNamespaces=yes\n\
         RestrictRealtime=yes\n\
         RestrictSUIDSGID=yes\n\
         SystemCallArchitectures=native\n\
         SystemCallFilter=@system-service\n",
        extra = extra_config_parameters(),
    );
    if file.write_all(unit.as_bytes()).is_err() {
        eprintln!("error: failed to write to '{}'", filename.display());
        return false;
    }
    true
}

/// `systemd_timer_enable_unit()` (builtin/gc.c:2740-2799): enabling writes the
/// timer file first and treats a failing systemctl as an error; disabling hides
/// systemctl's stderr and ignores its exit code, since disabling a disabled unit
/// fails.
fn systemd_timer_enable_unit(enable: bool, frequency: Frequency, minute: u32) -> bool {
    if enable && !systemd_timer_write_timer_file(frequency, minute) {
        return false;
    }
    let (_, cmd) = schedule_cmd("systemctl");
    let mut argv = split_cmd(&cmd);
    argv.extend(["--user", if enable { "enable" } else { "disable" }, "--now"].map(str::to_string));
    argv.push(systemd_unit(frequency_name(frequency), "timer"));
    match run(&argv, Io { no_stderr: !enable, ..Io::default() }) {
        Err(()) => {
            eprintln!("error: failed to start systemctl");
            false
        }
        Ok(false) if enable => {
            eprintln!("error: failed to run systemctl");
            false
        }
        Ok(_) => true,
    }
}

/// `systemd_timer_delete_stale_timer_templates()` (builtin/gc.c:2801-2811).
fn systemd_timer_delete_stale_timer_templates() {
    systemd_delete(&systemd_unit("", "timer"), "warning");
}

/// `systemd_timer_delete_unit_files()` (builtin/gc.c:2813-2822): every file is
/// tried, the results or'ed together.
fn systemd_timer_delete_unit_files() -> bool {
    systemd_timer_delete_stale_timer_templates();
    let mut ok = true;
    for f in FREQUENCIES {
        ok &= systemd_delete(&systemd_unit(frequency_name(f), "timer"), "error");
    }
    ok &= systemd_delete(&systemd_unit("", "service"), "error");
    ok
}

/// `systemd_timer_delete_units()` (builtin/gc.c:2824-2832), not short-circuited.
fn systemd_timer_delete_units() -> bool {
    let minute = random_minute();
    let mut ok = true;
    for f in FREQUENCIES {
        ok &= systemd_timer_enable_unit(false, f, minute);
    }
    ok & systemd_timer_delete_unit_files()
}

/// `systemd_timer_setup_units()` (builtin/gc.c:2834-2850): short-circuited, and a
/// failure tears every unit down again.
fn systemd_timer_setup_units() -> bool {
    let minute = random_minute();
    let exec_path = crate::exec_path();
    let ok = systemd_timer_write_service_template(&exec_path)
        && FREQUENCIES.iter().all(|&f| systemd_timer_enable_unit(true, f, minute));
    if ok {
        systemd_timer_delete_stale_timer_templates();
    } else {
        systemd_timer_delete_units();
    }
    ok
}

// ---------------------------------------------------------------------------
// start / stop
// ---------------------------------------------------------------------------

/// `scheduler_fn[s].is_available()`.
fn is_available(s: Scheduler) -> bool {
    match s {
        Scheduler::Cron => is_crontab_available(),
        Scheduler::Systemd => is_systemd_timer_available(),
        Scheduler::Launchctl => is_launchctl_available(),
        Scheduler::Schtasks => is_schtasks_available(),
        Scheduler::Auto => unreachable!("resolve_scheduler() runs first"),
    }
}

/// `scheduler_fn[s].update_schedule()`: whether it succeeded, or a `die()`.
fn update_schedule(repo: &gix::Repository, s: Scheduler, run_maintenance: bool, lock: &mut std::fs::File) -> Result<bool> {
    Ok(match s {
        Scheduler::Cron => crontab_update_schedule(run_maintenance, lock),
        Scheduler::Systemd => {
            if run_maintenance {
                systemd_timer_setup_units()
            } else {
                systemd_timer_delete_units()
            }
        }
        Scheduler::Launchctl => launchctl_update_schedule(repo, run_maintenance)?,
        Scheduler::Schtasks => schtasks_update_schedule(repo, run_maintenance)?,
        Scheduler::Auto => unreachable!("resolve_scheduler() runs first"),
    })
}

/// `resolve_scheduler()` (builtin/gc.c:2938-2954).
fn resolve_scheduler(s: Scheduler) -> Result<Scheduler> {
    if s != Scheduler::Auto {
        return Ok(s);
    }
    if cfg!(target_os = "macos") {
        Ok(Scheduler::Launchctl)
    } else if cfg!(windows) {
        Ok(Scheduler::Schtasks)
    } else if cfg!(target_os = "linux") {
        if is_systemd_timer_available() {
            Ok(Scheduler::Systemd)
        } else if is_crontab_available() {
            Ok(Scheduler::Cron)
        } else {
            Err(crate::fatal::die("neither systemd timers nor crontab are available"))
        }
    } else {
        Ok(Scheduler::Cron)
    }
}

/// `update_background_schedule()` (builtin/gc.c:2968-3006): under
/// `<objdir>/schedule.lock`, remove the entries of every available scheduler
/// but the one being enabled, then install that one. `Ok(false)` is the `-1`
/// a held lock returns, after its `error:`.
fn update_background_schedule(repo: &gix::Repository, enable: Option<Scheduler>) -> Result<bool> {
    let objdir = repo.objects.store_ref().path().to_path_buf();
    let lock_path = objdir.join("schedule");
    let mut lock = match LockFile::hold(&lock_path) {
        Ok(lock) => lock,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // `absolute_path(lock_path)` and `strerror(errno)` are arguments of one
            // call, and the first is evaluated first: it can leave its own errno
            // behind, which is what the message then names.
            let (shown, errno) = absolute_path_errno(repo, &objdir, "schedule", libc::EEXIST);
            eprintln!(
                "error: unable to create '{shown}.lock': {}.\n\n\
                 Another scheduled git-maintenance(1) process seems to be running in this\n\
                 repository. Please make sure no other maintenance processes are running and\n\
                 then try again. If it still fails, a git-maintenance(1) process may have\n\
                 crashed in this repository earlier: remove the file manually to continue.",
                crate::external::strerror(&std::io::Error::from_raw_os_error(errno))
            );
            return Ok(false);
        }
        Err(e) => {
            eprintln!(
                "error: cannot acquire lock for scheduled background maintenance: {}",
                crate::external::strerror(&e)
            );
            return Ok(false);
        }
    };

    for s in ALL {
        if enable == Some(s) || !is_available(s) {
            continue;
        }
        update_schedule(repo, s, false, &mut lock.file)?;
    }
    let result = match enable {
        Some(s) => update_schedule(repo, s, true, &mut lock.file)?,
        None => true,
    };
    drop(lock);
    Ok(result)
}

/// A path in the git directory the way git holds it once setup has made it
/// absolute: its spelling relative to the directory git runs in (the top of the
/// work tree, or the cwd of a bare repository), joined to that directory.
fn git_spelled_absolute(repo: &gix::Repository, path: &Path) -> String {
    let rel = super::prune_packed::display_objdir(repo, path);
    if rel.is_absolute() {
        return rel.display().to_string();
    }
    let mut base = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    for _ in rel.components() {
        base.pop();
    }
    let rel = if rel.as_os_str().is_empty() { PathBuf::from(".") } else { rel };
    format!("{}/{}", base.display(), rel.display())
}

/// `absolute_path(<objdir>/<name>)` (abspath.c:252-316) for the objdir git holds,
/// with the errno it leaves behind. git's objdir is relative to the top of the
/// work tree it has chdir'ed to (or to the cwd of a bare repository) unless it
/// was given an absolute one; a relative path is joined to `xgetcwd()`, or to
/// `$PWD` when that names the same directory. `strbuf_getcwd()` first offers
/// getcwd(3) a 129-byte buffer (strbuf.c:609-619), so a longer cwd leaves
/// `ERANGE`; a `$PWD` that differs and cannot be stat(2)ed leaves stat's errno.
fn absolute_path_errno(repo: &gix::Repository, objdir: &Path, name: &str, errno: i32) -> (String, i32) {
    let shown = super::prune_packed::display_objdir(repo, objdir).join(name);
    if shown.is_absolute() {
        return (shown.display().to_string(), errno);
    }
    let real_objdir = std::fs::canonicalize(objdir).unwrap_or_else(|_| objdir.to_path_buf());
    let mut cwd = real_objdir.clone();
    for _ in super::prune_packed::display_objdir(repo, objdir).components() {
        cwd.pop();
    }
    let cwd = cwd.display().to_string();
    let mut errno = if cwd.len() + 1 > 129 { libc::ERANGE } else { errno };
    let mut base = cwd.clone();
    if let Some(pwd) = std::env::var_os("PWD").map(|p| p.to_string_lossy().into_owned()) {
        if pwd != cwd {
            use std::os::unix::fs::MetadataExt as _;
            if let Ok(cwd_stat) = std::fs::metadata(&cwd) {
                if cwd_stat.dev() != 0 || cwd_stat.ino() != 0 {
                    match std::fs::metadata(&pwd) {
                        Ok(pwd_stat) => {
                            if pwd_stat.dev() == cwd_stat.dev() && pwd_stat.ino() == cwd_stat.ino() {
                                base = pwd;
                            }
                        }
                        Err(e) => errno = e.raw_os_error().unwrap_or(errno),
                    }
                }
            }
        }
    }
    if !base.ends_with('/') {
        base.push('/');
    }
    (format!("{base}{}", shown.display()), errno)
}

/// `maintenance_start()` past its option parsing (builtin/gc.c:3013-3045):
/// validate the scheduler, install it, then `maintenance register`, whose
/// failure is only a warning.
pub(super) fn start(repo: &gix::Repository, scheduler: Scheduler) -> Result<ExitCode> {
    let scheduler = resolve_scheduler(scheduler)?;
    // validate_scheduler() (builtin/gc.c:2956-2966).
    if !is_available(scheduler) {
        crate::git_fatal!("{} scheduler is not available", scheduler_name(scheduler));
    }
    if !update_background_schedule(repo, Some(scheduler))? {
        crate::git_fatal!("failed to set up maintenance schedule");
    }
    let code = super::maintenance::register_repo(repo, None)?;
    if code != ExitCode::SUCCESS {
        return Ok(code);
    }
    Ok(ExitCode::SUCCESS)
}

/// `maintenance_stop()` past its option parsing (builtin/gc.c:3047-3059): the
/// `-1` a held lock returns is the exit status, 255.
pub(super) fn stop(repo: &gix::Repository) -> Result<ExitCode> {
    Ok(if update_background_schedule(repo, None)? {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(255)
    })
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// A `<path>.lock` taken with `O_CREAT | O_EXCL` and rolled back when dropped —
/// on success, error and `die()` alike, as the lockfile atexit handler does.
struct LockFile {
    lock_path: PathBuf,
    target: PathBuf,
    file: std::fs::File,
    committed: bool,
}

impl LockFile {
    /// `hold_lock_file_for_update()` with no timeout.
    fn hold(path: &Path) -> std::io::Result<Self> {
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock_path = PathBuf::from(lock_path);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&lock_path)?;
        Ok(LockFile { lock_path, target: path.to_path_buf(), file, committed: false })
    }

    /// `hold_lock_file_for_update_timeout()` (lockfile.c:206-252): a zero timeout
    /// tries once; otherwise a held lock is retried with quadratic back-off, each
    /// wait between 0.75 and 1.25 times the current period, until `timeout_ms` is
    /// spent.
    fn hold_timeout(path: &Path, timeout_ms: u64) -> std::io::Result<Self> {
        if timeout_ms == 0 {
            return Self::hold(path);
        }
        let mut n: u64 = 1;
        let mut multiplier: u64 = 1;
        let mut remaining_ms = timeout_ms as i64;
        loop {
            match Self::hold(path) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && remaining_ms > 0 => {
                    let backoff_ms = multiplier; // INITIAL_BACKOFF_MS = 1
                    let wait_ms = (750 + random_below(500)) * backoff_ms / 1000;
                    std::thread::sleep(std::time::Duration::from_millis(wait_ms));
                    remaining_ms -= wait_ms as i64;
                    multiplier += 2 * n + 1;
                    if multiplier > 1000 {
                        multiplier = 1000; // BACKOFF_MAX_MULTIPLIER
                    } else {
                        n += 1;
                    }
                }
                other => return other,
            }
        }
    }

    /// `write_in_full()` then `commit_lock_file()`.
    fn commit(mut self, data: &[u8]) -> std::io::Result<()> {
        self.file.write_all(data)?;
        std::fs::rename(&self.lock_path, &self.target)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.lock_path);
        }
    }
}

/// `unable_to_lock_message()` (lockfile.c:254-300) without a pid file.
pub(super) fn unable_to_lock_message(path: &Path, err: &std::io::Error) -> String {
    // `absolute_path()` on git's own spelling, which has no `./` in front.
    let abs = crate::pathspec::absolute_path(path.strip_prefix(".").unwrap_or(path));
    if err.kind() == std::io::ErrorKind::AlreadyExists {
        format!(
            "Unable to create '{}.lock': {}.\n\n\
             Another git process seems to be running in this repository, \
             or the lock file may be stale",
            abs.display(),
            crate::external::strerror(err)
        )
    } else {
        format!("Unable to create '{}.lock': {}", abs.display(), crate::external::strerror(err))
    }
}

/// `mks_tempfile()`: `<prefix>XXXXXX`, created exclusively.
fn mks_tempfile(prefix: &Path) -> Option<(PathBuf, std::fs::File)> {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    use std::hash::{BuildHasher, Hasher};
    for attempt in 0..100u64 {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(attempt);
        let mut v = h.finish();
        let mut name = prefix.as_os_str().to_owned();
        let mut suffix = String::new();
        for _ in 0..6 {
            suffix.push(CHARS[(v % CHARS.len() as u64) as usize] as char);
            v /= CHARS.len() as u64;
        }
        name.push(suffix);
        let path = PathBuf::from(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Some((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// `delete_tempfile()` on the way out.
struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

//! One run's thread: start the sandbox, read its streams, keep its clock,
//! stop it when asked, and clean up after it.

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{Cell, Plan, Sandbox, State, Stream, lock};

/// How often the thread checks for the end, a stop and the clock.
const POLL: Duration = Duration::from_millis(50);
/// How long the streams may stay open after the command ends (something it
/// left running holds them) before they're closed.
const DRAIN: Duration = Duration::from_secs(1);
/// How often its processes are counted, on Linux.
const COUNT_EVERY: u32 = 5;

pub(super) fn spawn(
    plan: Plan,
    cell: Arc<Mutex<Cell>>,
    retire: impl FnOnce(&str) + Send + 'static,
) {
    let id = plan.id.clone();
    let spawned = std::thread::Builder::new()
        .name(format!("cww-run-{id}"))
        .spawn({
            let cell = cell.clone();
            move || {
                let mut plan = plan;
                let state = run(&mut plan, &cell);
                lock(&cell).finish(state);
                remove_home(&plan.home);
                let _ = std::fs::remove_file(plan.blocked_log());
                retire(&plan.id);
            }
        });
    if let Err(e) = spawned {
        lock(&cell).finish(State::Failed(format!(
            "couldn't start a thread for it: {e}"
        )));
    }
}

fn run(plan: &mut Plan, cell: &Arc<Mutex<Cell>>) -> State {
    // The run's clock starts now, fetching included.
    let deadline = Instant::now() + Duration::from_secs(plan.limits.timeout_seconds.max(1));
    // The folder's repositories, fresh: `git fetch origin` in the run reads
    // the mirror, which only this side fetches. A stop ends a fetch too.
    let stopped = || lock(cell).stop;
    for (mirror, repo) in &plan.coding.mirrors {
        if stopped() {
            return State::Stopped;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return State::TimedOut;
        }
        crate::coding::repositories::fetch_if_stale(mirror, Some(repo), left, &stopped);
    }
    if let Err(e) = make_home(plan) {
        return State::Failed(format!("couldn't make its home folder: {e}"));
    }
    plan.caches = plan
        .caches
        .take()
        .and_then(|caches| match make_caches(&caches) {
            Ok(real) => Some(real),
            Err(e) => {
                // It builds from nothing, as before: no reason to stop it.
                tracing::warn!(run = %plan.id, error = %e.kind(), "a folder's caches weren't made");
                None
            }
        });
    let sandbox = match Sandbox::for_host() {
        Ok(sandbox) => sandbox,
        Err(e) => {
            tracing::warn!(run = %plan.id, "no sandbox for commands on this computer");
            return State::Failed(e.message);
        }
    };
    plan.networks = super::plan::Networks::current(sandbox, plan.blocked_log());
    lock(cell).watch_blocked(plan, sandbox);
    if let Some(e) = sandbox.refuses(plan) {
        tracing::info!(run = %plan.id, code = %e.code, "the sandbox refused a command");
        return State::Failed(e.message);
    }
    // A stop that came during the fetches, or the clock run out on them,
    // starts nothing.
    if stopped() {
        return State::Stopped;
    }
    if Instant::now() >= deadline {
        return State::TimedOut;
    }
    // Its memory limit, which its `$( )`s are held to as well. Dropped,
    // with anything still in it, when the run ends.
    #[cfg(target_os = "linux")]
    let cgroup = (plan.limits.memory_mb > 0)
        .then(|| super::cgroup::RunCgroup::make(&plan.id, plan.limits.memory_mb))
        .flatten();
    #[cfg(target_os = "linux")]
    {
        plan.cgroup = cgroup.as_ref().map(|c| c.path().to_path_buf());
    }
    let home = crate::paths::home_dir().ok();
    if let Err(state) = resolve_env(plan, cell, sandbox, home.as_deref(), deadline) {
        // A `$( )` the kernel ended at the run's memory limit.
        #[cfg(target_os = "linux")]
        if cgroup.as_ref().is_some_and(|c| c.ran_out_of_memory()) {
            lock(cell).limit = Some("memory");
        }
        say_process_limit(cell, plan.limits.processes);
        return state;
    }
    // The `$( )`s took time: a stop or the clock may have come meanwhile.
    if stopped() {
        return State::Stopped;
    }
    if Instant::now() >= deadline {
        return State::TimedOut;
    }
    if let Err(e) = plan.write_values(home.as_deref(), sandbox) {
        return State::Failed(format!("couldn't give it its folder's environment: {e}"));
    }
    let request = plan.request_json(home.as_deref(), sandbox);
    let mut process = match mxc_sdk::__ffi::spawn_container_json(&request, false) {
        Ok(process) => process,
        Err(e) => {
            tracing::warn!(run = %plan.id, code = %e.code, "the command sandbox didn't start");
            return State::Failed(refusal(&e));
        }
    };
    // Nothing to read: a program that waits for input (Claude Code waits
    // three seconds) sees its end at once.
    drop(process.take_stdin());
    let readers: Vec<_> = [
        (process.take_stdout(), Stream::Out),
        (process.take_stderr(), Stream::Err),
    ]
    .into_iter()
    .filter_map(|(reader, stream)| reader.map(|r| (r, stream)))
    .map(|(mut reader, stream)| {
        let cell = cell.clone();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => lock(&cell).append(stream, &buffer[..n]),
                }
            }
        })
    })
    .collect();
    let closers = [process.stdout_closer(), process.stderr_closer()];
    let mut ended = None;
    let mut polls: u32 = 0;
    let state = loop {
        polls = polls.wrapping_add(1);
        if polls.is_multiple_of(COUNT_EVERY)
            && too_many_processes(process.id(), plan.limits.processes, sandbox)
        {
            tracing::info!(run = %plan.id, "a command reached its process limit");
            lock(cell).limit = Some("processes");
            let _ = process.kill();
            let _ = process.wait();
            break State::Stopped;
        }
        if polls.is_multiple_of(COUNT_EVERY) {
            lock(cell).read_blocked();
        }
        let stop = lock(cell).stop;
        if stop || Instant::now() >= deadline {
            let _ = process.kill();
            let _ = process.wait();
            break if stop {
                State::Stopped
            } else {
                State::TimedOut
            };
        }
        match process.try_wait() {
            Ok(Some(code)) => {
                ended = Some(code);
                break State::Exited(code);
            }
            Ok(None) => std::thread::sleep(POLL),
            // Bubblewrap that couldn't set the sandbox up, before the
            // command started: why is on its stderr.
            Err(e) => {
                let _ = process.kill();
                break State::Failed(format!("the sandbox failed: {e}"));
            }
        }
    };
    // Its output may still be in the pipes: give the readers a moment.
    let drained = Instant::now() + DRAIN;
    while readers.iter().any(|r| !r.is_finished()) && Instant::now() < drained {
        std::thread::sleep(Duration::from_millis(10));
    }
    for closer in closers.into_iter().flatten() {
        closer.close();
    }
    for reader in readers {
        let _ = reader.join();
    }
    if let Some(code) = ended {
        let _ = process.wait();
        let exceeded = process
            .output_metadata()
            .and_then(|m| m.resource_usage)
            .and_then(|u| u.limit_exceeded);
        if let Some(limit) = limit_that_ended(exceeded, code) {
            lock(cell).limit = Some(limit);
        }
        // The kernel ended it at its memory limit.
        #[cfg(target_os = "linux")]
        if cgroup.as_ref().is_some_and(|c| c.ran_out_of_memory()) {
            tracing::info!(run = %plan.id, "a command reached its memory limit");
            lock(cell).limit = Some("memory");
        }
    }
    say_process_limit(cell, plan.limits.processes);
    state
}

/// End the output of a run its process limit stopped with what stopped it,
/// after what the run printed itself, so whoever reads it (a coding agent
/// included) needn't guess at a run that just stopped.
fn say_process_limit(cell: &Arc<Mutex<Cell>>, limit: u32) {
    let mut cell = lock(cell);
    if cell.limit == Some("processes") {
        let note = format!(
            "\nChat with Work Desktop stopped this command: it reached its limit of {limit} \
             processes running at once. This computer's owner can change the limit \
             (command_processes under [limits] in config.toml; 0 turns it off).\n"
        );
        cell.append(Stream::Err, note.as_bytes());
    }
}

/// Work out the folder's values in order, before the command starts: text
/// as it is, and each `$( )` by running it in this run's own sandbox, with
/// the values before it in its environment. Its output, less the newlines
/// at its end, is the value; it never reaches the run's output. One that
/// fails stops the run, naming the variable, with what it printed on its
/// error stream, the values known by then taken out.
fn resolve_env(
    plan: &mut Plan,
    cell: &Arc<Mutex<Cell>>,
    sandbox: Sandbox,
    home: Option<&std::path::Path>,
    deadline: Instant,
) -> Result<(), State> {
    let variables = std::mem::take(&mut plan.env.variables);
    let mut ran = false;
    for variable in &variables {
        let mut value = String::new();
        for part in &variable.parts {
            match part {
                super::env::Part::Text(text) => value.push_str(text),
                super::env::Part::Command(command) => {
                    ran = true;
                    let mut sub = plan.clone();
                    sub.command = command.clone();
                    let output = capture(&sub, cell, sandbox, home, deadline);
                    let (code, out, err) = match output {
                        Ok(output) => output,
                        Err(Captured::Ended(state)) => return Err(state),
                        Err(Captured::Failed(why)) => {
                            return Err(State::Failed(format!(
                                "{}'s $( ) didn't run: {why}",
                                variable.name
                            )));
                        }
                    };
                    let why = if code != 0 {
                        Some(format!("exited with {code}"))
                    } else if out.len() > super::env::MAX_OUTPUT {
                        Some(format!(
                            "printed more than {} KiB",
                            super::env::MAX_OUTPUT / 1024
                        ))
                    } else {
                        None
                    };
                    if let Some(why) = why {
                        let mut cell = lock(cell);
                        cell.redact(plan);
                        cell.append(Stream::Err, &err);
                        return Err(State::Failed(format!("{}'s $( ) {why}", variable.name)));
                    }
                    match String::from_utf8(out) {
                        Ok(text) if !text.contains('\0') => {
                            value.push_str(text.trim_end_matches(['\n', '\r']));
                            // One variable is one string the system passes
                            // whole, which Linux holds to 128 KiB.
                            if value.len() > super::env::MAX_OUTPUT {
                                return Err(State::Failed(format!(
                                    "{}'s value is over {} KiB",
                                    variable.name,
                                    super::env::MAX_OUTPUT / 1024
                                )));
                            }
                        }
                        _ => {
                            return Err(State::Failed(format!(
                                "{}'s $( ) printed something that isn't text",
                                variable.name
                            )));
                        }
                    }
                }
            }
        }
        plan.env
            .values
            .push((variable.name.clone(), crate::coding::Secret::new(value)));
    }
    plan.env.variables = variables;
    if ran && cfg!(windows) {
        // The script the `$( )` read is the run's own again.
        std::fs::write(plan.script_path(), super::windows::script(&plan.command))
            .map_err(|e| State::Failed(format!("couldn't write its script: {e}")))?;
    }
    lock(cell).redact(plan);
    Ok(())
}

enum Captured {
    /// Stopped, or the run's clock ran out.
    Ended(State),
    Failed(String),
}

/// Run `plan` in its sandbox and keep what it prints, apart from the run's
/// output: its exit code, its output (up to a byte past
/// [`super::env::MAX_OUTPUT`]), and the end of its error stream. A stop
/// or the run's clock ends it.
fn capture(
    plan: &Plan,
    cell: &Arc<Mutex<Cell>>,
    sandbox: Sandbox,
    home: Option<&std::path::Path>,
    deadline: Instant,
) -> Result<(i32, Vec<u8>, Vec<u8>), Captured> {
    if cfg!(windows) {
        std::fs::write(plan.script_path(), super::windows::script(&plan.command))
            .map_err(|e| Captured::Failed(format!("couldn't write its script: {e}")))?;
    }
    plan.write_values(home, sandbox)
        .map_err(|e| Captured::Failed(format!("couldn't give it its folder's environment: {e}")))?;
    let request = plan.request_json(home, sandbox);
    let mut process = mxc_sdk::__ffi::spawn_container_json(&request, false)
        .map_err(|e| Captured::Failed(refusal(&e)))?;
    drop(process.take_stdin());
    let keep = |reader: Option<_>, limit: usize, tail: bool| {
        reader.map(|mut reader: Box<dyn std::io::Read + Send>| {
            std::thread::spawn(move || {
                let mut kept = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    match reader.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            kept.extend_from_slice(&buffer[..n]);
                            if kept.len() > limit {
                                let drop = kept.len() - limit;
                                if tail {
                                    kept.drain(..drop);
                                } else {
                                    kept.truncate(limit);
                                }
                            }
                        }
                    }
                }
                kept
            })
        })
    };
    let out = keep(process.take_stdout(), super::env::MAX_OUTPUT + 1, false);
    let err = keep(process.take_stderr(), 4096, true);
    let closers = [process.stdout_closer(), process.stderr_closer()];
    let mut polls: u32 = 0;
    let ended = loop {
        polls = polls.wrapping_add(1);
        // A `$( )` is held to the run's process limit, as the run is.
        if polls.is_multiple_of(COUNT_EVERY)
            && too_many_processes(process.id(), plan.limits.processes, sandbox)
        {
            lock(cell).limit = Some("processes");
            let _ = process.kill();
            let _ = process.wait();
            break Err(Captured::Ended(State::Stopped));
        }
        if lock(cell).stop || Instant::now() >= deadline {
            let stopped = lock(cell).stop;
            let _ = process.kill();
            let _ = process.wait();
            break Err(Captured::Ended(if stopped {
                State::Stopped
            } else {
                State::TimedOut
            }));
        }
        match process.try_wait() {
            Ok(Some(code)) => break Ok(code),
            Ok(None) => std::thread::sleep(POLL),
            Err(e) => {
                let _ = process.kill();
                break Err(Captured::Failed(format!("the sandbox failed: {e}")));
            }
        }
    };
    let drained = Instant::now() + DRAIN;
    while [&out, &err]
        .iter()
        .any(|r| r.as_ref().is_some_and(|r| !r.is_finished()))
        && Instant::now() < drained
    {
        std::thread::sleep(Duration::from_millis(10));
    }
    for closer in closers.into_iter().flatten() {
        closer.close();
    }
    let out = out.and_then(|r| r.join().ok()).unwrap_or_default();
    let err = err.and_then(|r| r.join().ok()).unwrap_or_default();
    let code = ended?;
    let _ = process.wait();
    Ok((code, out, err))
}

/// The limit to name for a run that exited with `code`, from what MXC says
/// it ran into. Running out of CPU time ends a process wherever it's
/// enforced. Windows also refuses a process past the process limit, and
/// memory past the memory limit, without ending the run: those are named
/// only when the run failed.
fn limit_that_ended(
    exceeded: Option<mxc_sdk::mxc_common::models::ResourceLimit>,
    code: i32,
) -> Option<&'static str> {
    use mxc_sdk::mxc_common::models::ResourceLimit;
    match exceeded? {
        ResourceLimit::CpuTime => Some("cpu_time"),
        ResourceLimit::MaxProcesses if code != 0 => Some("processes"),
        ResourceLimit::Memory if code != 0 => Some("memory"),
        _ => None,
    }
}

/// Why MXC didn't start a run, for the person who asked for it.
fn refusal(e: &mxc_sdk::v1::Error) -> String {
    use mxc_sdk::v1::ErrorCode;
    match e.code {
        ErrorCode::BackendUnavailable | ErrorCode::UnsupportedContainment => {
            format!("commands can't run on this computer: {}", e.message)
        }
        ErrorCode::PolicyValidation => {
            format!("the sandbox can't hold this folder's rules: {}", e.message)
        }
        _ => format!("the sandbox couldn't start it: {}", e.message),
    }
}

/// Whether the sandbox started from `root` holds more than `limit` of the
/// command's processes. MXC limits processes only on Windows, so on Linux
/// the daemon counts them itself, from `/proc`, a few times a second. A
/// limit of 0 means none.
#[cfg(target_os = "linux")]
fn too_many_processes(root: u32, limit: u32, sandbox: Sandbox) -> bool {
    limit > 0 && descendants(root, &parents()) + 1 > limit as usize + sandbox.own_processes()
}

#[cfg(not(target_os = "linux"))]
fn too_many_processes(_root: u32, _limit: u32, _sandbox: Sandbox) -> bool {
    false
}

/// Every process's parent, from `/proc/<pid>/stat`.
#[cfg(target_os = "linux")]
fn parents() -> Vec<(u32, u32)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|e| {
            let pid: u32 = e.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            Some((pid, parent_in_stat(&stat)?))
        })
        .collect()
}

#[cfg(any(target_os = "linux", test))]
/// The parent in a `stat` line: the field after the state, which follows
/// the name in parentheses (which can hold anything, parentheses too).
fn parent_in_stat(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(any(target_os = "linux", test))]
/// How many processes descend from `root`, from (pid, parent) pairs.
fn descendants(root: u32, parents: &[(u32, u32)]) -> usize {
    let mut children: std::collections::HashMap<u32, Vec<u32>> = std::collections::HashMap::new();
    for &(pid, parent) in parents {
        children.entry(parent).or_default().push(pid);
    }
    let mut count = 0;
    let mut queue = vec![root];
    let mut seen = std::collections::HashSet::from([root]);
    while let Some(pid) = queue.pop() {
        for &child in children.get(&pid).map_or(&[][..], Vec::as_slice) {
            if seen.insert(child) {
                count += 1;
                queue.push(child);
            }
        }
    }
    count
}

/// Remove a run's home once it has ended. On Windows the files of the
/// processes it left (ended when its container closed) are let go of a
/// moment later, so it tries again for a few seconds. A folder the run made
/// read-only (mbx's and Go's caches keep their finished builds so) can't be
/// emptied, so its folders are made writable once and it tries again: on
/// chalk every Rust run's home stayed behind, 1 to 2 GB each.
fn remove_home(home: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(if cfg!(windows) { 5 } else { 0 });
    let mut opened = false;
    loop {
        match std::fs::remove_dir_all(home) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && !opened => {
                opened = true;
                open_folders(home);
            }
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                tracing::warn!(error = %e.kind(), "a command's home wasn't removed");
                return;
            }
        }
    }
}

/// Every folder under `dir`, `dir` included, made writable by its owner, so
/// what's in it can be removed. Never through a link: a run's home links to
/// the person's own sign-in folders, which stay as they are.
fn open_folders(dir: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::symlink_metadata(dir) else {
            return;
        };
        if !meta.file_type().is_dir() {
            return;
        }
        let mode = meta.permissions().mode();
        if mode & 0o700 != 0o700 {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode | 0o700));
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    open_folders(&entry.path());
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// A shared folder's caches (`plan::CACHES`), made where they are if they
/// aren't yet, private to this user, with mbx's settings naming its store
/// beside them. Where it really is: a sandbox binds a folder there, and the
/// person may have linked the caches to another disk.
fn make_caches(caches: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    std::fs::create_dir_all(caches)?;
    let real = caches.canonicalize()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700))?;
    }
    let mut settings = toml::Table::new();
    settings.insert(
        "cache_dir".into(),
        real.join("mbx").to_string_lossy().into_owned().into(),
    );
    let settings = toml::to_string(&settings).map_err(std::io::Error::other)?;
    let file = real.join(super::plan::MBX_SETTINGS);
    if std::fs::read_to_string(&file).ok().as_deref() != Some(settings.as_str()) {
        std::fs::write(&file, settings)?;
    }
    Ok(real)
}

/// The run's own home and temporary folder, private to this user (on
/// Windows by where they are, under `%LOCALAPPDATA%`), and there the script
/// a Windows run's PowerShell reads.
fn make_home(plan: &Plan) -> std::io::Result<()> {
    let mut dirs = vec![plan.home.clone(), plan.home.join("tmp")];
    if cfg!(unix) {
        dirs.push(plan.home.join("run"));
    }
    if cfg!(windows) {
        dirs.push(plan.home.join("AppData").join("Local"));
        dirs.push(plan.home.join("AppData").join("Roaming"));
    }
    for dir in dirs {
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    if cfg!(windows) {
        std::fs::write(plan.script_path(), super::windows::script(&plan.command))?;
    }
    #[cfg(unix)]
    for run in &plan.coding.agents {
        // The one program of that name first on its PATH: a link to the one
        // setup checked, where it really is, which the sandbox reads.
        let bin = plan.agents_bin();
        std::fs::create_dir_all(&bin)?;
        std::os::unix::fs::symlink(&run.real, bin.join(run.agent.program()))?;
        // Codex finds its helpers beside the program it was started as.
        for helper in run.helpers() {
            if let Some(name) = helper.file_name() {
                std::os::unix::fs::symlink(&helper, bin.join(name))?;
            }
        }
        // The sign-in where the agent looks for it, in the run's home: links
        // to the person's `~/.claude` and `~/.claude.json`, `~/.codex`, or
        // `~/.local/share/opencode`, which the sandbox lets it read and write.
        if let Some(dir) = &run.login.dir {
            let link = run.agent.config_dir_in(&plan.home);
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::os::unix::fs::symlink(dir, link)?;
        }
        if let Some(file) = &run.login.file {
            std::os::unix::fs::symlink(file, plan.home.join(crate::coding::CONFIG_FILE))?;
        }
        // macOS finds the login keychain from the home folder, and a run has
        // one of its own: without this `security` searches only the system's,
        // and Claude Code says it isn't logged in. The sandbox's keychain
        // access is what lets it read there (`keychainAccess`).
        #[cfg(target_os = "macos")]
        if run.login.keychain
            && let Ok(real) = crate::paths::home_dir()
            && !plan.home.join("Library/Keychains").exists()
        {
            std::fs::create_dir_all(plan.home.join("Library"))?;
            std::os::unix::fs::symlink(
                real.join("Library/Keychains"),
                plan.home.join("Library/Keychains"),
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_folders_caches_are_made_where_they_really_are_with_mbxs_store_beside() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = dir.path().join("scratch");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let caches = dir.path().join("caches");
        std::os::unix::fs::symlink(&elsewhere, &caches).unwrap();

        let real = make_caches(&caches.join("solco")).unwrap();

        assert_eq!(real, elsewhere.canonicalize().unwrap().join("solco"));
        let settings: toml::Table =
            toml::from_str(&std::fs::read_to_string(real.join("mbx.toml")).unwrap()).unwrap();
        assert_eq!(
            settings["cache_dir"].as_str().unwrap(),
            real.join("mbx").to_str().unwrap()
        );
        assert_eq!(
            make_caches(&caches.join("solco")).unwrap(),
            real,
            "made once, kept after"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_home_with_read_only_folders_goes_and_what_it_links_to_stays() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("mine");
        std::fs::create_dir_all(mine.join("sign-in")).unwrap();
        std::fs::set_permissions(mine.join("sign-in"), std::fs::Permissions::from_mode(0o500))
            .unwrap();
        let home = dir.path().join("home");
        let kept = home.join(".cache/mbx/out-dirs/v1/abc");
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(kept.join("lib.rmeta"), "built").unwrap();
        std::os::unix::fs::symlink(mine.join("sign-in"), home.join(".claude")).unwrap();
        for read_only in [kept.as_path(), kept.parent().unwrap()] {
            std::fs::set_permissions(read_only, std::fs::Permissions::from_mode(0o555)).unwrap();
        }

        remove_home(&home);

        assert!(!home.exists());
        let mode = std::fs::metadata(mine.join("sign-in"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o500, "a linked folder is never changed");
        std::fs::set_permissions(mine.join("sign-in"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
    }

    #[test]
    fn the_parent_is_read_past_a_name_with_parentheses() {
        assert_eq!(parent_in_stat("42 (sh) S 7 42 42 0"), Some(7));
        assert_eq!(parent_in_stat("43 (a) b) (c) R 42 1"), Some(42));
        assert_eq!(parent_in_stat("nonsense"), None);
    }

    #[test]
    fn refusals_say_whether_the_computer_or_the_folder_is_the_problem() {
        use mxc_sdk::v1::{Error, ErrorCode};
        let abi = Error::new(ErrorCode::BackendUnavailable, "Landlock ABI 2 is too old");
        assert_eq!(
            refusal(&abi),
            "commands can't run on this computer: Landlock ABI 2 is too old"
        );
        let network = Error::new(ErrorCode::PolicyValidation, "Landlock: no rules");
        assert!(refusal(&network).starts_with("the sandbox can't hold this folder's rules"));
        let other = Error::new(ErrorCode::BackendError, "spawn failed");
        assert!(refusal(&other).starts_with("the sandbox couldn't start it"));
    }

    #[test]
    fn only_a_failed_run_names_the_limits_windows_refuses_past() {
        use mxc_sdk::mxc_common::models::ResourceLimit;
        assert_eq!(
            limit_that_ended(Some(ResourceLimit::CpuTime), -1),
            Some("cpu_time")
        );
        assert_eq!(
            limit_that_ended(Some(ResourceLimit::CpuTime), 0),
            Some("cpu_time")
        );
        assert_eq!(
            limit_that_ended(Some(ResourceLimit::Memory), 1),
            Some("memory")
        );
        assert_eq!(limit_that_ended(Some(ResourceLimit::Memory), 0), None);
        assert_eq!(
            limit_that_ended(Some(ResourceLimit::MaxProcesses), 1),
            Some("processes")
        );
        assert_eq!(limit_that_ended(Some(ResourceLimit::MaxProcesses), 0), None);
        assert_eq!(limit_that_ended(None, 1), None);
    }

    #[test]
    fn descendants_count_the_whole_tree_and_nothing_else() {
        let tree = [(2, 1), (3, 2), (4, 2), (5, 4), (6, 1), (7, 99)];
        assert_eq!(descendants(2, &tree), 3);
        assert_eq!(descendants(1, &tree), 5);
        assert_eq!(descendants(7, &tree), 0);
    }
}

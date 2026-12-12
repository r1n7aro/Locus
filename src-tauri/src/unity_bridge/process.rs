use std::{collections::HashMap, path::Path, sync::OnceLock, time::Duration};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use super::{strip_extended_path_prefix, unix_now_ms};

const UNITY_RUNNING_PROCESS_PROBE_CACHE_TTL_MS: u64 = 15_000;
const UNITY_NON_RUNNING_PROCESS_PROBE_CACHE_TTL_MS: u64 = 250;
const UNITY_PROCESS_PROBE_TIMEOUT_SECS: u64 = 5;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UnityEditorProcessState {
    Running,
    NotRunning,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct UnityEditorProcessInfo {
    pub state: UnityEditorProcessState,
    pub process_id: Option<u32>,
    pub executable_path: Option<String>,
    pub project_path: Option<String>,
    pub checked_at_ms: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UnityProjectProcessCloseResult {
    pub process_ids: Vec<u32>,
    pub forced_process_ids: Vec<u32>,
}

#[derive(Debug, Clone)]
pub(super) struct UnityProcessLivenessRefresh {
    /// Liveness of the exact process generation supplied by the caller.
    pub observed: UnityEditorProcessInfo,
    /// Process generation that remains authoritative for the project cache.
    pub effective: UnityEditorProcessInfo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnityProcessIdentityLiveness {
    Alive,
    Exited,
    Replaced,
}

#[derive(Debug, Clone)]
struct Win32UnityProcess {
    process_id: u32,
    executable_path: Option<String>,
    command_line: Option<String>,
}

/// Manifest the Unity editor (2017.1+) writes to `Library/EditorInstance.json`
/// while it has the project open and removes again on clean shutdown. Extra
/// fields (`version`, `app_contents_path`) are ignored.
#[cfg(any(windows, target_os = "macos"))]
#[derive(Debug, Deserialize)]
struct EditorInstanceManifest {
    process_id: u32,
    #[serde(default)]
    app_path: Option<String>,
}

fn unity_process_probe_cache() -> &'static Mutex<HashMap<String, UnityEditorProcessInfo>> {
    static CACHE: OnceLock<Mutex<HashMap<String, UnityEditorProcessInfo>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn process_probe_cache_ttl_ms(info: &UnityEditorProcessInfo) -> u64 {
    match info.state {
        UnityEditorProcessState::Running => UNITY_RUNNING_PROCESS_PROBE_CACHE_TTL_MS,
        UnityEditorProcessState::NotRunning | UnityEditorProcessState::Unknown => {
            UNITY_NON_RUNNING_PROCESS_PROBE_CACHE_TTL_MS
        }
    }
}

fn cached_process_supersedes_candidate(
    cached: &UnityEditorProcessInfo,
    candidate: &UnityEditorProcessInfo,
) -> bool {
    cached.checked_at_ms > candidate.checked_at_ms
        || (cached.checked_at_ms == candidate.checked_at_ms
            && cached.state == UnityEditorProcessState::Running
            && candidate.state != UnityEditorProcessState::Running)
}

fn cached_process_is_different_generation(
    cached: &UnityEditorProcessInfo,
    observed_process_id: u32,
) -> bool {
    cached
        .process_id
        .is_some_and(|cached_process_id| cached_process_id != observed_process_id)
}

fn write_process_cache_if_fresh(
    cache: &mut HashMap<String, UnityEditorProcessInfo>,
    key: String,
    project_path: &str,
    candidate: UnityEditorProcessInfo,
) -> UnityEditorProcessInfo {
    if let Some(cached) = cache.get(&key) {
        if cached_process_supersedes_candidate(cached, &candidate) {
            return cached.clone();
        }
    }
    ensure_exit_watch(&key, project_path, &candidate);
    cache.insert(key, candidate.clone());
    candidate
}

/// A kernel wait on one editor process. The cache keeps a Running entry for
/// `UNITY_RUNNING_PROCESS_PROBE_CACHE_TTL_MS`; the wait turns the process exit
/// into an immediate `NotRunning` instead of letting that entry outlive it.
struct ExitWatch {
    /// `(cache key, project path)` of every project whose entry names the process.
    projects: Vec<(String, String)>,
    /// The wait thread is running. `false` once the wait could not be installed
    /// (e.g. no `SYNCHRONIZE` access); cached reads then re-verify liveness.
    active: bool,
}

fn exit_watches() -> std::sync::MutexGuard<'static, HashMap<u32, ExitWatch>> {
    static WATCHES: OnceLock<std::sync::Mutex<HashMap<u32, ExitWatch>>> = OnceLock::new();
    WATCHES
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn exit_watch_active(process_id: u32) -> bool {
    exit_watches()
        .get(&process_id)
        .is_some_and(|watch| watch.active)
}

/// Install the exit wait for a Running entry. Idempotent per process; one
/// thread per editor process, which lives exactly as long as that process.
fn ensure_exit_watch(key: &str, project_path: &str, info: &UnityEditorProcessInfo) {
    let (UnityEditorProcessState::Running, Some(process_id)) = (&info.state, info.process_id)
    else {
        return;
    };
    {
        let mut watches = exit_watches();
        if let Some(watch) = watches.get_mut(&process_id) {
            if !watch.projects.iter().any(|(watched, _)| watched == key) {
                watch.projects.push((key.to_string(), project_path.to_string()));
            }
            return;
        }
        watches.insert(
            process_id,
            ExitWatch {
                projects: vec![(key.to_string(), project_path.to_string())],
                active: true,
            },
        );
    }
    super::note_editor_processes_changed();
    if !spawn_exit_waiter(process_id) {
        if let Some(watch) = exit_watches().get_mut(&process_id) {
            watch.active = false;
        }
    }
}

#[cfg(windows)]
fn spawn_exit_waiter(process_id: u32) -> bool {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return false;
    };
    // Read before waiting: if the PID is reused by the time the wait opens
    // it, the creation time differs and the watched editor is already gone.
    let expected_created_at_ms = process_created_at_unix_ms(process_id);
    std::thread::Builder::new()
        .name(format!("unity-exit-{process_id}"))
        .stack_size(256 * 1024)
        .spawn(move || {
            if let Err(error) =
                probe_native::wait_for_identity_exit(process_id, expected_created_at_ms)
            {
                tracing::debug!(
                    log_module = "Locus",
                    "Unity process {} exit wait unavailable: {}",
                    process_id,
                    error
                );
                if let Some(watch) = exit_watches().get_mut(&process_id) {
                    watch.active = false;
                }
                return;
            }
            let projects = exit_watches()
                .remove(&process_id)
                .map(|watch| watch.projects)
                .unwrap_or_default();
            runtime.spawn(on_watched_process_exited(process_id, projects));
        })
        .is_ok()
}

#[cfg(not(windows))]
fn spawn_exit_waiter(_process_id: u32) -> bool {
    false
}

/// Replace the exited process' cache entries and let the observers react now.
/// An entry that already names another process (a relaunch) is left alone.
async fn on_watched_process_exited(process_id: u32, projects: Vec<(String, String)>) {
    super::note_editor_processes_changed();
    let checked_at_ms = unix_now_ms();
    for (key, project_path) in projects {
        let exited = {
            let mut cache = unity_process_probe_cache().lock().await;
            let names_process = cache
                .get(&key)
                .is_some_and(|current| current.process_id == Some(process_id));
            if names_process {
                cache.insert(key, UnityEditorProcessInfo::not_running(checked_at_ms));
            }
            names_process
        };
        if exited {
            super::note_editor_process_exited(&project_path);
        }
    }
}

/// A Running entry is trusted for its TTL only while an exit wait covers it.
/// Without one, a cheap liveness check stops a missed exit from outliving it.
fn cached_running_process_is_alive(info: &UnityEditorProcessInfo) -> bool {
    let (UnityEditorProcessState::Running, Some(process_id)) = (&info.state, info.process_id)
    else {
        return true;
    };
    if exit_watch_active(process_id) {
        return true;
    }
    match is_process_alive(process_id) {
        Ok(false) => {
            exit_watches().remove(&process_id);
            false
        }
        _ => true,
    }
}

impl UnityEditorProcessInfo {
    pub fn inferred_running(checked_at_ms: u64) -> Self {
        Self {
            state: UnityEditorProcessState::Running,
            process_id: None,
            executable_path: None,
            project_path: None,
            checked_at_ms,
            last_error: None,
        }
    }

    fn not_running(checked_at_ms: u64) -> Self {
        Self {
            state: UnityEditorProcessState::NotRunning,
            process_id: None,
            executable_path: None,
            project_path: None,
            checked_at_ms,
            last_error: None,
        }
    }

    fn unknown(checked_at_ms: u64, error: impl Into<String>) -> Self {
        Self {
            state: UnityEditorProcessState::Unknown,
            process_id: None,
            executable_path: None,
            project_path: None,
            checked_at_ms,
            last_error: Some(error.into()),
        }
    }

    fn running(checked_at_ms: u64, process: Win32UnityProcess, project_path: String) -> Self {
        Self {
            state: UnityEditorProcessState::Running,
            process_id: Some(process.process_id),
            executable_path: process.executable_path,
            project_path: Some(project_path),
            checked_at_ms,
            last_error: None,
        }
    }
}

pub async fn close_current_project_unity_processes(
    project_path: &str,
    timeout: Duration,
) -> Result<UnityProjectProcessCloseResult, String> {
    close_current_project_unity_processes_inner(project_path, timeout, false).await
}

pub async fn force_close_current_project_unity_processes(
    project_path: &str,
    timeout: Duration,
) -> Result<UnityProjectProcessCloseResult, String> {
    close_current_project_unity_processes_inner(project_path, timeout, true).await
}

/// Recovery is tied to the process the user actually confirmed. Do not close
/// a replacement Editor or enumerate/kill every Unity process on the machine.
pub(crate) async fn force_close_editor_identity(
    project_path: &str, process_id: u32, created_at_ms: u64, timeout: Duration,
) -> Result<UnityProjectProcessCloseResult, String> {
    let project = project_path.to_string();
    tokio::task::spawn_blocking(move || {
        #[cfg(windows)]
        {
            let current = query_current_project_editor_process_uncached(project);
            if current.process_id != Some(process_id) {
                return Err("Unity process changed; refresh its status before restarting".to_string());
            }
            probe_native::terminate_identity(process_id, created_at_ms, timeout)
        }
        #[cfg(not(windows))]
        { let _ = (project, process_id, created_at_ms, timeout); Err("Unity recovery restart is only supported on Windows".to_string()) }
    }).await.map_err(|error| error.to_string())??;
    unity_process_probe_cache().lock().await.remove(&process_cache_key(project_path));
    super::invalidate_closed_editor_status(project_path);
    Ok(UnityProjectProcessCloseResult { process_ids: vec![process_id], forced_process_ids: vec![process_id] })
}

async fn close_current_project_unity_processes_inner(
    project_path: &str,
    timeout: Duration,
    force_first: bool,
) -> Result<UnityProjectProcessCloseResult, String> {
    if !force_first {
        // Observe before requesting close: save/recovery prompts can block
        // shutdown while the managed bridge is already unavailable.
        let _ = super::dialog::ensure_project_observed(project_path).await;
    }
    let project_path = project_path.to_string();
    let project_path_for_task = project_path.clone();
    let result = tokio::task::spawn_blocking(move || {
        close_current_project_unity_processes_sync(&project_path_for_task, timeout, force_first)
    })
    .await
    .map_err(|error| format!("Unity process close task failed: {error}"))??;

    let key = process_cache_key(project_path.as_str());
    let mut cache = unity_process_probe_cache().lock().await;
    cache.remove(&key);
    drop(cache);
    super::invalidate_closed_editor_status(&project_path);
    Ok(result)
}

pub(super) async fn refresh_known_project_editor_process_liveness(
    project_path: &str,
    known_process: Option<UnityEditorProcessInfo>,
) -> Option<UnityProcessLivenessRefresh> {
    let key = process_cache_key(project_path);
    let cached = {
        let cache = unity_process_probe_cache().lock().await;
        cache.get(&key).cloned()
    };
    let previous = known_process
        .filter(|info| info.process_id.is_some())
        .or_else(|| cached.filter(|info| info.process_id.is_some()))?;
    let process_id = previous.process_id?;
    let checked_at_ms = unix_now_ms();

    let refreshed = match is_process_alive(process_id) {
        Ok(true) => UnityEditorProcessInfo {
            state: UnityEditorProcessState::Running,
            process_id: previous.process_id,
            executable_path: previous.executable_path,
            project_path: previous.project_path,
            checked_at_ms,
            last_error: None,
        },
        Ok(false) => UnityEditorProcessInfo::not_running(checked_at_ms),
        Err(error) => UnityEditorProcessInfo::unknown(checked_at_ms, error),
    };

    let mut cache = unity_process_probe_cache().lock().await;
    let effective = match cache.get(&key) {
        // A disconnect transition can finish after a replacement editor was
        // launched. The old PID still needs its exit bookkeeping, while its
        // liveness result must never overwrite the new project generation.
        Some(current) if cached_process_is_different_generation(current, process_id) => {
            current.clone()
        }
        _ => {
            ensure_exit_watch(&key, project_path, &refreshed);
            cache.insert(key, refreshed.clone());
            refreshed.clone()
        }
    };
    Some(UnityProcessLivenessRefresh {
        observed: refreshed,
        effective,
    })
}

#[cfg(target_os = "macos")]
fn is_process_alive(process_id: u32) -> Result<bool, String> {
    Ok(crate::process_util::macos_process_started_ms(process_id)?.is_some())
}

#[cfg(windows)]
fn is_process_alive(process_id: u32) -> Result<bool, String> {
    Ok(probe_native::query_process_facts(process_id)?.alive)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn is_process_alive(_process_id: u32) -> Result<bool, String> {
    Err("Unity process liveness detection is only supported on Windows".to_string())
}

fn classify_process_identity_liveness(
    alive: bool,
    actual_created_at_ms: Option<u64>,
    expected_created_at_ms: Option<u64>,
) -> UnityProcessIdentityLiveness {
    if !alive {
        return UnityProcessIdentityLiveness::Exited;
    }
    if matches!(
        (actual_created_at_ms, expected_created_at_ms),
        (Some(actual), Some(expected)) if actual != expected
    ) {
        return UnityProcessIdentityLiveness::Replaced;
    }
    UnityProcessIdentityLiveness::Alive
}

#[cfg(target_os = "macos")]
pub(crate) fn query_process_identity_liveness(
    process_id: u32,
    expected_created_at_ms: Option<u64>,
) -> Result<UnityProcessIdentityLiveness, String> {
    let started = crate::process_util::macos_process_started_ms(process_id)?;
    Ok(classify_process_identity_liveness(started.is_some(), started, expected_created_at_ms))
}

#[cfg(windows)]
pub(crate) fn query_process_identity_liveness(
    process_id: u32,
    expected_created_at_ms: Option<u64>,
) -> Result<UnityProcessIdentityLiveness, String> {
    let facts = probe_native::query_process_facts(process_id)?;
    Ok(classify_process_identity_liveness(
        facts.alive,
        facts.created_at_unix_ms,
        expected_created_at_ms,
    ))
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn query_process_identity_liveness(
    _process_id: u32,
    _expected_created_at_ms: Option<u64>,
) -> Result<UnityProcessIdentityLiveness, String> {
    Err("Unity process identity detection is only supported on Windows".to_string())
}

pub(super) fn normalize_project_identity(path: &str) -> Option<String> {
    let trimmed = strip_extended_path_prefix(path)
        .trim()
        .trim_matches('"')
        .trim();
    if trimmed.is_empty() {
        return None;
    }

    let normalized =
        dunce::canonicalize(trimmed).unwrap_or_else(|_| Path::new(trimmed).to_path_buf());
    let mut value = normalized.to_string_lossy().replace('/', "\\");
    while value.len() > 3 && value.ends_with('\\') {
        value.pop();
    }

    if value.is_empty() {
        return None;
    }

    #[cfg(windows)]
    {
        value = value.to_ascii_lowercase();
    }

    Some(value)
}

fn process_cache_key(project_path: &str) -> String {
    normalize_project_identity(project_path).unwrap_or_else(|| {
        strip_extended_path_prefix(project_path)
            .trim()
            .to_ascii_lowercase()
    })
}

pub async fn query_current_project_editor_process(project_path: &str) -> UnityEditorProcessInfo {
    let key = process_cache_key(project_path);
    let now = unix_now_ms();

    {
        let cache = unity_process_probe_cache().lock().await;
        if let Some(cached) = cache.get(&key) {
            if now.saturating_sub(cached.checked_at_ms) <= process_probe_cache_ttl_ms(cached)
                && cached_running_process_is_alive(cached)
            {
                return cached.clone();
            }
        }
    }

    let original_project_path = project_path;
    let project_path = project_path.to_string();
    let probe = match tokio::time::timeout(
        Duration::from_secs(UNITY_PROCESS_PROBE_TIMEOUT_SECS),
        tokio::task::spawn_blocking(move || {
            query_current_project_editor_process_uncached(project_path)
        }),
    )
    .await
    {
        Ok(Ok(info)) => info,
        Ok(Err(join_error)) => UnityEditorProcessInfo::unknown(
            unix_now_ms(),
            format!("Unity process probe task failed: {}", join_error),
        ),
        Err(_) => UnityEditorProcessInfo::unknown(
            unix_now_ms(),
            format!(
                "Unity process probe timed out after {}s",
                UNITY_PROCESS_PROBE_TIMEOUT_SECS
            ),
        ),
    };

    let mut cache = unity_process_probe_cache().lock().await;
    write_process_cache_if_fresh(&mut cache, key, original_project_path, probe)
}

/// Process creation time (ms since the Unix epoch) for `process_id`, used to
/// detect PID reuse across editor restarts and to derive "recently launched".
/// `None` when it cannot be read (process gone, access denied).
#[cfg(windows)]
pub(crate) fn process_created_at_unix_ms(process_id: u32) -> Option<u64> {
    probe_native::query_process_facts(process_id)
        .ok()
        .and_then(|facts| facts.created_at_unix_ms)
}

#[cfg(target_os = "macos")]
pub(crate) fn process_created_at_unix_ms(process_id: u32) -> Option<u64> {
    crate::process_util::macos_process_started_ms(process_id).ok().flatten()
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn process_created_at_unix_ms(_process_id: u32) -> Option<u64> {
    None
}

fn launch_mode_from_args(args: &[String]) -> super::UnityLaunchMode {
    if args.iter().any(|arg| {
        arg.eq_ignore_ascii_case("-batchmode") || arg.eq_ignore_ascii_case("-nographics")
    }) {
        super::UnityLaunchMode::Headless
    } else {
        super::UnityLaunchMode::Interactive
    }
}

#[cfg(windows)]
pub(super) async fn query_unity_editor_launch_mode(
    process_id: Option<u32>,
) -> Option<super::UnityLaunchMode> {
    let process_id = process_id?;
    tokio::task::spawn_blocking(move || {
        let command_line = probe_native::read_process_command_line(process_id).ok()?;
        Some(launch_mode_from_args(&split_windows_command_line(
            &command_line,
        )))
    })
    .await
    .ok()
    .flatten()
}

#[cfg(windows)]
pub(crate) fn explicit_editor_log_path(process_id: u32) -> Option<std::path::PathBuf> {
    let command_line = probe_native::read_process_command_line(process_id).ok()?;
    let args = split_windows_command_line(&command_line);
    let mut index = 0usize;
    while index < args.len() {
        let argument = args[index].trim();
        if argument.eq_ignore_ascii_case("-logFile") {
            let value = args.get(index + 1)?.trim();
            return (!value.is_empty() && value != "-").then(|| std::path::PathBuf::from(value));
        }
        if let Some((name, value)) = argument.split_once('=') {
            if name.eq_ignore_ascii_case("-logFile") {
                let value = value.trim();
                return (!value.is_empty() && value != "-")
                    .then(|| std::path::PathBuf::from(value));
            }
        }
        index += 1;
    }
    None
}

#[cfg(not(windows))]
pub(crate) fn explicit_editor_log_path(_process_id: u32) -> Option<std::path::PathBuf> {
    None
}

#[cfg(not(windows))]
pub(super) async fn query_unity_editor_launch_mode(
    _process_id: Option<u32>,
) -> Option<super::UnityLaunchMode> {
    None
}

pub(super) async fn cached_project_editor_process(
    project_path: &str,
) -> Option<UnityEditorProcessInfo> {
    let key = process_cache_key(project_path);
    let cache = unity_process_probe_cache().lock().await;
    cache.get(&key).cloned()
}

pub(super) async fn cache_project_editor_process(
    project_path: &str,
    process_info: UnityEditorProcessInfo,
) {
    let key = process_cache_key(project_path);
    let mut cache = unity_process_probe_cache().lock().await;
    write_process_cache_if_fresh(&mut cache, key, project_path, process_info);
}

#[cfg(windows)]
pub(crate) fn query_current_project_editor_process_uncached(project_path: String) -> UnityEditorProcessInfo {
    let checked_at_ms = unix_now_ms();
    let target = match normalize_project_identity(&project_path) {
        Some(value) => value,
        None => {
            return UnityEditorProcessInfo::unknown(
                checked_at_ms,
                "Current workspace path is empty",
            )
        }
    };

    // Fast path: trust the manifest the editor itself maintains inside the
    // project; it identifies the owning editor instance without touching any
    // other process on the machine.
    if let Some(info) = probe_editor_instance_manifest(&project_path, checked_at_ms) {
        return info;
    }

    // Fallback: enumerate Unity.exe processes and match their -projectPath
    // argument, mirroring the semantics of the previous WMI-based probe.
    let records = match query_unity_processes() {
        Ok(records) => records,
        Err(error) => return UnityEditorProcessInfo::unknown(checked_at_ms, error),
    };

    if records.is_empty() {
        return UnityEditorProcessInfo::not_running(checked_at_ms);
    }

    let mut missing_command_lines = 0usize;
    let mut readable_command_lines = 0usize;

    for process in records {
        let command_line = match process.command_line.as_deref() {
            Some(value) if !value.trim().is_empty() => value,
            _ => {
                missing_command_lines += 1;
                continue;
            }
        };

        readable_command_lines += 1;
        let args = split_windows_command_line(command_line);
        if unity_process_args_are_worker(&args) {
            continue;
        }
        let Some(project_arg) = project_path_from_args(&args) else {
            continue;
        };
        let Some(candidate) = normalize_project_identity(project_arg) else {
            continue;
        };

        if candidate == target {
            return UnityEditorProcessInfo::running(
                checked_at_ms,
                process,
                project_arg.to_string(),
            );
        }
    }

    if readable_command_lines == 0 && missing_command_lines > 0 {
        return UnityEditorProcessInfo::unknown(
            checked_at_ms,
            "Unity process command line is unavailable",
        );
    }

    UnityEditorProcessInfo::not_running(checked_at_ms)
}

#[cfg(windows)]
fn close_current_project_unity_processes_sync(
    project_path: &str,
    timeout: Duration,
    force_first: bool,
) -> Result<UnityProjectProcessCloseResult, String> {
    let processes = query_project_unity_processes(project_path)?;
    let process_ids = processes
        .iter()
        .map(|process| process.process_id)
        .collect::<Vec<_>>();
    if process_ids.is_empty() {
        return Ok(UnityProjectProcessCloseResult {
            process_ids,
            forced_process_ids: Vec::new(),
        });
    }

    if force_first {
        for process_id in &process_ids {
            let _ = request_taskkill(*process_id, true);
        }
        let remaining = wait_for_process_exit(&process_ids, timeout);
        if !remaining.is_empty() {
            return Err(format!(
                "Unity process(es) did not exit before plugin install: {}",
                remaining
                    .iter()
                    .map(|process_id| process_id.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        return Ok(UnityProjectProcessCloseResult {
            process_ids: process_ids.clone(),
            forced_process_ids: process_ids,
        });
    }

    check_project_close_dialog(project_path, &process_ids)?;
    for process_id in &process_ids {
        let _ = request_taskkill(*process_id, false);
    }

    let graceful_timeout = timeout.min(Duration::from_secs(20));
    let mut remaining = wait_for_graceful_process_exit(project_path, &process_ids, graceful_timeout)?;
    let mut forced_process_ids = Vec::new();
    if !remaining.is_empty() {
        forced_process_ids = remaining.clone();
        for process_id in &remaining {
            let _ = request_taskkill(*process_id, true);
        }
        let forced_timeout = timeout
            .saturating_sub(graceful_timeout)
            .max(Duration::from_secs(5));
        remaining = wait_for_process_exit(&remaining, forced_timeout);
    }

    if !remaining.is_empty() {
        return Err(format!(
            "Unity process(es) did not exit before plugin install: {}",
            remaining
                .iter()
                .map(|process_id| process_id.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    Ok(UnityProjectProcessCloseResult {
        process_ids,
        forced_process_ids,
    })
}

#[cfg(not(windows))]
fn close_current_project_unity_processes_sync(
    _project_path: &str,
    _timeout: Duration,
    _force_first: bool,
) -> Result<UnityProjectProcessCloseResult, String> {
    // Do not replace a loaded native plugin, or signal a potentially
    // unrelated PID based solely on a project-supplied manifest.
    #[cfg(target_os = "macos")]
    if query_current_project_editor_process_uncached(_project_path.to_string()).state
        != UnityEditorProcessState::NotRunning
    {
        return Err("Close this project in Unity before updating the Locus plugin on macOS.".into());
    }
    Ok(UnityProjectProcessCloseResult {
        process_ids: Vec::new(),
        forced_process_ids: Vec::new(),
    })
}

#[cfg(target_os = "macos")]
pub(crate) fn query_current_project_editor_process_uncached(project_path: String) -> UnityEditorProcessInfo {
    let now = unix_now_ms();
    if let Some(info) = probe_editor_instance_manifest(&project_path, now) {
        return info;
    }
    // During startup and shutdown the manifest may be missing. Retain the
    // project markers and plugin while the project lock is held.
    let lock = Path::new(&project_path).join("Temp/UnityLockfile");
    match std::fs::File::open(lock) {
        Ok(file) if file.try_lock().is_err() => {
            UnityEditorProcessInfo::unknown(now, "Unity still holds the project lock")
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            UnityEditorProcessInfo::unknown(now, e.to_string())
        }
        _ => UnityEditorProcessInfo::not_running(now),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn query_current_project_editor_process_uncached(_project_path: String) -> UnityEditorProcessInfo {
    UnityEditorProcessInfo::unknown(
        unix_now_ms(),
        "Unity editor process detection is only supported on Windows",
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn editor_instance_manifest_path(project_path: &str) -> std::path::PathBuf {
    Path::new(strip_extended_path_prefix(project_path))
        .join("Library")
        .join("EditorInstance.json")
}

/// Lower-cases and backslash-normalizes an executable path for comparison;
/// `EditorInstance.json` records forward slashes while Win32 APIs return
/// backslashes.
#[cfg(windows)]
fn normalize_executable_path(path: &str) -> String {
    strip_extended_path_prefix(path)
        .trim()
        .trim_matches('"')
        .replace('/', "\\")
        .to_ascii_lowercase()
}

/// Probes `Library/EditorInstance.json`. Returns `Some` only for a positively
/// verified running editor; every inconclusive outcome (missing or malformed
/// manifest, dead or unverifiable process) returns `None` so the caller falls
/// back to process enumeration.
#[cfg(any(windows, target_os = "macos"))]
fn probe_editor_instance_manifest(
    project_path: &str,
    checked_at_ms: u64,
) -> Option<UnityEditorProcessInfo> {
    const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
    // FAT volumes round mtimes to 2s granularity; allow that much skew before
    // deciding the probed process started after the manifest was written.
    const MANIFEST_MTIME_SLACK_MS: u64 = 2_000;

    let manifest_path = editor_instance_manifest_path(project_path);
    let metadata = std::fs::metadata(&manifest_path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    let manifest_modified_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64);

    let raw = std::fs::read_to_string(&manifest_path).ok()?;
    let manifest: EditorInstanceManifest = serde_json::from_str(&raw).ok()?;
    if manifest.process_id == 0 {
        return None;
    }

    #[cfg(windows)]
    let (image_path, created_at) = {
        let facts = probe_native::query_process_facts(manifest.process_id).ok()?;
        if !facts.alive {
            return None;
        }
        (facts.image_path?, facts.created_at_unix_ms)
    };
    #[cfg(target_os = "macos")]
    let (image_path, created_at) = {
        let created_at = process_created_at_unix_ms(manifest.process_id)?;
        let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: proc_pidpath is given a writable buffer of the specified size.
        let len = unsafe {
            libc::proc_pidpath(manifest.process_id as i32, path.as_mut_ptr().cast(), path.len() as u32)
        };
        let path = std::str::from_utf8(path.get(..usize::try_from(len).ok()?)?).ok()?;
        let path = path.trim_end_matches('\0');
        if !Path::new(path).ends_with("Contents/MacOS/Unity") {
            return None;
        }
        if let Some(app_path) = manifest.app_path.as_deref().filter(|p| !p.is_empty()) {
            let app = Path::new(app_path);
            let executable = if app.extension().is_some_and(|ext| ext == "app") {
                app.join("Contents/MacOS/Unity")
            } else {
                app.to_path_buf()
            };
            if dunce::canonicalize(executable).ok()? != dunce::canonicalize(path).ok()? {
                return None;
            }
        }
        (path.to_string(), Some(created_at))
    };

    // Guard against PID reuse after a crash left a stale manifest: the process
    // must still run the executable the editor recorded (or at least a Unity
    // editor binary), and it must not have started after the manifest was
    // written — the writer necessarily predates its own file.
    #[cfg(windows)]
    let normalized_image = normalize_executable_path(&image_path);
    #[cfg(windows)]
    match manifest
        .app_path
        .as_deref()
        .map(normalize_executable_path)
        .filter(|expected| !expected.is_empty())
    {
        Some(expected) if normalized_image != expected => return None,
        Some(_) => {}
        None if !crate::unity_bridge::flavor::path_ends_with_editor_exe(&normalized_image) => {
            return None
        }
        None => {}
    }
    if let (Some(created_ms), Some(modified_ms)) = (created_at, manifest_modified_ms)
    {
        if created_ms > modified_ms.saturating_add(MANIFEST_MTIME_SLACK_MS) {
            return None;
        }
    }

    Some(UnityEditorProcessInfo {
        state: UnityEditorProcessState::Running,
        process_id: Some(manifest.process_id),
        executable_path: Some(image_path),
        project_path: Some(strip_extended_path_prefix(project_path).trim().to_string()),
        checked_at_ms,
        last_error: None,
    })
}

/// In-process replacement for the previous `powershell.exe` + WMI query.
/// `command_line: None` (e.g. an elevated editor we cannot read) keeps the
/// caller's "command line unavailable" accounting identical to WMI returning
/// a NULL `CommandLine`.
#[cfg(windows)]
fn query_unity_processes() -> Result<Vec<Win32UnityProcess>, String> {
    let mut records = Vec::new();
    for process_id in probe_native::unity_editor_process_ids()? {
        // The process may exit between the snapshot and this query; skip it
        // then, as if it had never been enumerated.
        let Ok(facts) = probe_native::query_process_facts(process_id) else {
            continue;
        };
        if !facts.alive {
            continue;
        }
        records.push(Win32UnityProcess {
            process_id,
            executable_path: facts.image_path,
            command_line: probe_native::read_process_command_line(process_id).ok(),
        });
    }
    Ok(records)
}

#[cfg(windows)]
pub(super) fn editor_resources() -> Result<Vec<super::managed_editor::EditorResource>, String> {
    let processes = query_unity_processes()?;
    let candidates = processes.iter().filter_map(|process| {
        let args = split_windows_command_line(process.command_line.as_deref()?);
        let project = project_path_from_args(&args)?.to_string();
        let identity = normalize_project_identity(&project)?;
        Some((process, project, identity, args))
    }).collect::<Vec<_>>();
    let mut result = Vec::new();
    for (process, project, identity, args) in &candidates {
        if unity_process_args_are_worker(args) { continue; }
        let members = candidates.iter().filter(|(candidate, _, candidate_identity, candidate_args)| {
            candidate_identity == identity && (candidate.process_id == process.process_id || unity_process_args_are_worker(candidate_args))
        }).collect::<Vec<_>>();
        // Working sets include the main Editor and Unity's asset import
        // workers. Unknown measurements stay unknown, never a misleading 0.
        let bytes = members.iter().try_fold(0u64, |sum, (member, _, _, _)| {
            probe_native::working_set_bytes(member.process_id).and_then(|bytes| sum.checked_add(bytes))
        });
        result.push(super::managed_editor::EditorResource {
            project_path: project.clone(), process_id: process.process_id,
            mode: launch_mode_from_args(args), managed: false,
            working_set_bytes: bytes, import_worker_count: members.len().saturating_sub(1), last_error: None,
        });
    }
    result.sort_by(|a, b| a.project_path.cmp(&b.project_path).then(a.process_id.cmp(&b.process_id)));
    Ok(result)
}

#[cfg(not(windows))]
pub(super) fn editor_resources() -> Result<Vec<super::managed_editor::EditorResource>, String> {
    Err("Unity Editor process memory is currently available on Windows".into())
}

#[cfg(windows)]
fn query_project_unity_processes(project_path: &str) -> Result<Vec<Win32UnityProcess>, String> {
    let target = normalize_project_identity(project_path)
        .ok_or_else(|| "Current workspace path is empty".to_string())?;
    let mut records = Vec::new();
    let mut seen = std::collections::BTreeSet::new();

    if let Some(info) = probe_editor_instance_manifest(project_path, unix_now_ms()) {
        if let Some(process_id) = info.process_id {
            if seen.insert(process_id) {
                records.push(Win32UnityProcess {
                    process_id,
                    executable_path: info.executable_path,
                    command_line: None,
                });
            }
        }
    }

    for process in query_unity_processes()? {
        let Some(command_line) = process.command_line.as_deref() else {
            continue;
        };
        let args = split_windows_command_line(command_line);
        let Some(project_arg) = project_path_from_args(&args) else {
            continue;
        };
        let Some(candidate) = normalize_project_identity(project_arg) else {
            continue;
        };
        if candidate == target && seen.insert(process.process_id) {
            records.push(process);
        }
    }

    records.sort_by_key(|process| {
        let worker = process
            .command_line
            .as_deref()
            .map(|line| unity_process_args_are_worker(&split_windows_command_line(line)))
            .unwrap_or(false);
        if worker {
            0
        } else {
            1
        }
    });
    Ok(records)
}

#[cfg(windows)]
fn request_taskkill(process_id: u32, force: bool) -> Result<(), String> {
    let mut command = std::process::Command::new("taskkill");
    command
        .arg("/PID")
        .arg(process_id.to_string())
        .arg("/T")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if force {
        command.arg("/F");
    }

    let status = command.status().map_err(|error| {
        format!(
            "Failed to request Unity process {} close via taskkill: {}",
            process_id, error
        )
    })?;
    if status.success() || !is_process_alive(process_id).unwrap_or(false) {
        Ok(())
    } else {
        Err(format!(
            "taskkill returned {} for Unity process {}",
            status, process_id
        ))
    }
}

#[cfg(windows)]
fn wait_for_process_exit(process_ids: &[u32], timeout: Duration) -> Vec<u32> {
    let started = std::time::Instant::now();
    let mut remaining = process_ids.to_vec();
    loop {
        remaining.retain(|process_id| is_process_alive(*process_id).unwrap_or(true));
        if remaining.is_empty() || started.elapsed() >= timeout {
            return remaining;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(windows)]
fn check_project_close_dialog(project_path: &str, process_ids: &[u32]) -> Result<(), String> {
    for process_id in process_ids {
        if let Some(dialog) = super::dialog::current_dialog_for_process(project_path, *process_id, None) {
            return Err(super::dialog::format_blocked_error(&dialog, "editor_closing", None));
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn wait_for_graceful_process_exit(
    project_path: &str,
    process_ids: &[u32],
    timeout: Duration,
) -> Result<Vec<u32>, String> {
    let started = std::time::Instant::now();
    let mut remaining = process_ids.to_vec();
    loop {
        remaining.retain(|process_id| is_process_alive(*process_id).unwrap_or(true));
        // Check even at the deadline, before the caller can force-close Unity.
        check_project_close_dialog(project_path, &remaining)?;
        if remaining.is_empty() || started.elapsed() >= timeout {
            return Ok(remaining);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Minimal hand-rolled Win32/NT bindings for the Unity process probe,
/// following the FFI style of `unity_bridge::background_hook`.
#[cfg(windows)]
mod probe_native {
    use std::ffi::c_void;

    type Bool = i32;
    type Dword = u32;
    type Handle = *mut c_void;
    type NtStatus = i32;

    const FALSE: Bool = 0;
    const PROCESS_QUERY_LIMITED_INFORMATION: Dword = 0x1000;
    const PROCESS_QUERY_INFORMATION: Dword = 0x0400;
    const PROCESS_VM_READ: Dword = 0x0010;
    const STILL_ACTIVE: Dword = 259;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const ERROR_NO_MORE_FILES: i32 = 18;
    const TH32CS_SNAPPROCESS: Dword = 0x0000_0002;
    const PROCESS_BASIC_INFORMATION_CLASS: u32 = 0;
    /// Sized for `\\?\`-style long paths (in UTF-16 units).
    const IMAGE_PATH_CAPACITY: usize = 32_768;
    /// Milliseconds between the FILETIME epoch (1601-01-01) and the Unix epoch.
    const FILETIME_UNIX_EPOCH_DIFF_MS: u64 = 11_644_473_600_000;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: Dword,
        _cnt_usage: Dword,
        th32_process_id: Dword,
        _th32_default_heap_id: usize,
        _th32_module_id: Dword,
        _cnt_threads: Dword,
        _th32_parent_process_id: Dword,
        _pc_pri_class_base: i32,
        _dw_flags: Dword,
        sz_exe_file: [u16; 260],
    }

    #[repr(C)]
    struct Filetime {
        dw_low_date_time: Dword,
        dw_high_date_time: Dword,
    }

    #[repr(C)]
    struct ProcessMemoryCounters {
        cb: Dword,
        page_fault_count: Dword,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    /// `UNICODE_STRING` (winternl.h); `length` is in bytes.
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        _maximum_length: u16,
        buffer: *mut u16,
    }

    /// `PROCESS_BASIC_INFORMATION` (winternl.h).
    #[repr(C)]
    struct ProcessBasicInformation {
        _exit_status: NtStatus,
        peb_base_address: *mut c_void,
        _affinity_mask: usize,
        _base_priority: i32,
        _unique_process_id: usize,
        _inherited_from_unique_process_id: usize,
    }

    /// Leading fields of the `PEB` as documented in winternl.h; only
    /// `process_parameters` is read.
    #[repr(C)]
    struct PebPartial {
        _reserved1: [u8; 2],
        _being_debugged: u8,
        _reserved2: [u8; 1],
        _reserved3: [*mut c_void; 2],
        _ldr: *mut c_void,
        process_parameters: *mut c_void,
    }

    /// Leading fields of `RTL_USER_PROCESS_PARAMETERS` as documented in
    /// winternl.h.
    #[repr(C)]
    struct RtlUserProcessParametersPartial {
        _reserved1: [u8; 16],
        _reserved2: [*mut c_void; 10],
        _image_path_name: UnicodeString,
        command_line: UnicodeString,
    }

    unsafe extern "system" {
        fn CloseHandle(h_object: Handle) -> Bool;
        fn TerminateProcess(h_process: Handle, exit_code: u32) -> Bool;
        fn WaitForSingleObject(h_handle: Handle, milliseconds: Dword) -> Dword;
        fn OpenProcess(
            dw_desired_access: Dword,
            b_inherit_handle: Bool,
            dw_process_id: Dword,
        ) -> Handle;
        fn GetExitCodeProcess(h_process: Handle, lp_exit_code: *mut Dword) -> Bool;
        fn K32GetProcessMemoryInfo(h_process: Handle, counters: *mut ProcessMemoryCounters, cb: Dword) -> Bool;
        fn GetProcessTimes(
            h_process: Handle,
            lp_creation_time: *mut Filetime,
            lp_exit_time: *mut Filetime,
            lp_kernel_time: *mut Filetime,
            lp_user_time: *mut Filetime,
        ) -> Bool;
        fn QueryFullProcessImageNameW(
            h_process: Handle,
            dw_flags: Dword,
            lp_exe_name: *mut u16,
            lpdw_size: *mut Dword,
        ) -> Bool;
        fn CreateToolhelp32Snapshot(dw_flags: Dword, th32_process_id: Dword) -> Handle;
        fn Process32FirstW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> Bool;
        fn Process32NextW(h_snapshot: Handle, lppe: *mut ProcessEntry32W) -> Bool;
        fn ReadProcessMemory(
            h_process: Handle,
            lp_base_address: *const c_void,
            lp_buffer: *mut c_void,
            n_size: usize,
            lp_number_of_bytes_read: *mut usize,
        ) -> Bool;
    }

    // ntdll is not linked by default; raw-dylib avoids depending on a Windows
    // SDK import library.
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process_handle: Handle,
            process_information_class: u32,
            process_information: *mut c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> NtStatus;
    }

    struct OwnedHandle(Handle);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    pub(super) struct ProcessFacts {
        pub(super) alive: bool,
        pub(super) image_path: Option<String>,
        pub(super) created_at_unix_ms: Option<u64>,
    }

    pub(super) fn terminate_identity(process_id: u32, created_at_ms: u64, timeout: std::time::Duration) -> Result<(), String> {
        const PROCESS_TERMINATE: Dword = 0x0001;
        const SYNCHRONIZE: Dword = 0x0010_0000;
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | SYNCHRONIZE, FALSE, process_id) };
        if raw.is_null() { return Err(format!("Cannot open Unity process for restart: {}", std::io::Error::last_os_error())); }
        let handle = OwnedHandle(raw);
        // Compare and terminate through the same kernel handle: PID reuse
        // between validation and termination cannot target a new process.
        if query_creation_unix_ms(&handle) != Some(created_at_ms) {
            return Err("Unity process identity changed; restart was not performed".to_string());
        }
        if unsafe { TerminateProcess(handle.0, 1) } == 0 {
            return Err(format!("Failed to stop the unresponsive Unity Editor: {}", std::io::Error::last_os_error()));
        }
        if unsafe { WaitForSingleObject(handle.0, timeout.as_millis().min(u32::MAX as u128 - 1) as u32) } != 0 {
            return Err("Unity did not exit within the restart timeout".to_string());
        }
        Ok(())
    }

    /// Block until the process generation `process_id` (created at
    /// `expected_created_at_ms`, when known) has exited. A process that is
    /// already gone, or whose PID now names a newer process, counts as exited.
    pub(super) fn wait_for_identity_exit(
        process_id: u32,
        expected_created_at_ms: Option<u64>,
    ) -> Result<(), String> {
        const SYNCHRONIZE: Dword = 0x0010_0000;
        const INFINITE: Dword = 0xFFFF_FFFF;
        const WAIT_OBJECT_0: Dword = 0;
        let raw = unsafe {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, process_id)
        };
        if raw.is_null() {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
                return Ok(());
            }
            return Err(format!("cannot open process for an exit wait: {error}"));
        }
        let handle = OwnedHandle(raw);
        if let (Some(expected), Some(actual)) =
            (expected_created_at_ms, query_creation_unix_ms(&handle))
        {
            if actual != expected {
                return Ok(());
            }
        }
        match unsafe { WaitForSingleObject(handle.0, INFINITE) } {
            WAIT_OBJECT_0 => Ok(()),
            other => Err(format!(
                "exit wait returned {other}: {}",
                std::io::Error::last_os_error()
            )),
        }
    }

    #[cfg(test)]
    #[test]
    fn identity_exit_wait_returns_when_the_child_exits_or_the_pid_is_gone() {
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 2 127.0.0.1 >NUL"])
            .spawn()
            .expect("spawn child");
        let pid = child.id();
        let created = query_process_facts(pid).ok().and_then(|facts| facts.created_at_unix_ms);
        let started = std::time::Instant::now();
        wait_for_identity_exit(pid, created).expect("wait");
        assert!(started.elapsed() >= std::time::Duration::from_millis(300));
        let _ = child.wait();
        // A creation time from another generation is "already exited".
        let own = std::process::id();
        let started = std::time::Instant::now();
        wait_for_identity_exit(own, Some(1)).expect("reused pid");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    pub(super) fn working_set_bytes(process_id: u32) -> Option<u64> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, FALSE, process_id) };
        if handle.is_null() { return None; }
        let handle = OwnedHandle(handle);
        let mut counters: ProcessMemoryCounters = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of::<ProcessMemoryCounters>() as Dword;
        if unsafe { K32GetProcessMemoryInfo(handle.0, &mut counters, std::mem::size_of::<ProcessMemoryCounters>() as Dword) } == 0 { return None; }
        Some(counters.working_set_size as u64)
    }

    #[cfg(test)]
    #[test]
    fn process_memory_reports_real_bytes_and_preserves_unavailable() {
        assert!(working_set_bytes(std::process::id()).is_some_and(|bytes| bytes > 0));
        assert_eq!(working_set_bytes(u32::MAX), None);
    }

    #[cfg(test)]
    #[test]
    fn restart_refuses_a_reused_process_identity_before_termination() {
        let pid = std::process::id();
        assert!(terminate_identity(pid, 0, std::time::Duration::from_millis(1)).is_err());
        assert!(query_process_facts(pid).unwrap().alive);
    }

    /// Queries liveness, image path and creation time through a single
    /// `PROCESS_QUERY_LIMITED_INFORMATION` handle. A process id that no longer
    /// exists yields `alive: false` rather than an error.
    pub(super) fn query_process_facts(process_id: u32) -> Result<ProcessFacts, String> {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, process_id) };
        if handle.is_null() {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
                return Ok(ProcessFacts {
                    alive: false,
                    image_path: None,
                    created_at_unix_ms: None,
                });
            }
            return Err(format!(
                "Failed to open Unity process {} for probing: {}",
                process_id, error
            ));
        }
        let handle = OwnedHandle(handle);

        let mut exit_code: Dword = 0;
        if unsafe { GetExitCodeProcess(handle.0, &mut exit_code) } == 0 {
            return Err(format!(
                "Failed to query Unity process {} exit code: {}",
                process_id,
                std::io::Error::last_os_error()
            ));
        }
        if exit_code != STILL_ACTIVE {
            return Ok(ProcessFacts {
                alive: false,
                image_path: None,
                created_at_unix_ms: None,
            });
        }

        Ok(ProcessFacts {
            alive: true,
            image_path: query_image_path(&handle),
            created_at_unix_ms: query_creation_unix_ms(&handle),
        })
    }

    fn query_image_path(handle: &OwnedHandle) -> Option<String> {
        let mut buffer = vec![0u16; IMAGE_PATH_CAPACITY];
        let mut size = buffer.len() as Dword;
        if unsafe { QueryFullProcessImageNameW(handle.0, 0, buffer.as_mut_ptr(), &mut size) } == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buffer[..size as usize]))
    }

    fn query_creation_unix_ms(handle: &OwnedHandle) -> Option<u64> {
        let mut creation: Filetime = unsafe { std::mem::zeroed() };
        let mut exit: Filetime = unsafe { std::mem::zeroed() };
        let mut kernel: Filetime = unsafe { std::mem::zeroed() };
        let mut user: Filetime = unsafe { std::mem::zeroed() };
        if unsafe { GetProcessTimes(handle.0, &mut creation, &mut exit, &mut kernel, &mut user) }
            == 0
        {
            return None;
        }
        let ticks =
            (u64::from(creation.dw_high_date_time) << 32) | u64::from(creation.dw_low_date_time);
        (ticks / 10_000).checked_sub(FILETIME_UNIX_EPOCH_DIFF_MS)
    }

    /// Lists process ids whose executable name is a known editor image
    /// (`Unity.exe`, or Tuanjie's `Tuanjie.exe`).
    pub(super) fn unity_editor_process_ids() -> Result<Vec<u32>, String> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot as isize == -1 {
            return Err(format!(
                "Failed to snapshot processes for Unity probe: {}",
                std::io::Error::last_os_error()
            ));
        }
        let snapshot = OwnedHandle(snapshot);

        let mut entry: ProcessEntry32W = unsafe { std::mem::zeroed() };
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as Dword;

        let mut process_ids = Vec::new();
        if unsafe { Process32FirstW(snapshot.0, &mut entry) } == 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NO_MORE_FILES) {
                return Ok(process_ids);
            }
            return Err(format!("Failed to enumerate processes: {}", error));
        }

        loop {
            if crate::unity_bridge::flavor::is_editor_process_image(&wide_to_string(
                &entry.sz_exe_file,
            )) {
                process_ids.push(entry.th32_process_id);
            }
            if unsafe { Process32NextW(snapshot.0, &mut entry) } == 0 {
                break;
            }
        }
        Ok(process_ids)
    }

    /// Reads a process command line from its PEB
    /// (`PEB -> RTL_USER_PROCESS_PARAMETERS -> CommandLine`). Fails for
    /// processes we lack `PROCESS_VM_READ` access to, e.g. an elevated editor.
    pub(super) fn read_process_command_line(process_id: u32) -> Result<String, String> {
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_INFORMATION | PROCESS_VM_READ,
                FALSE,
                process_id,
            )
        };
        if handle.is_null() {
            return Err(format!(
                "Failed to open Unity process {} for command line read: {}",
                process_id,
                std::io::Error::last_os_error()
            ));
        }
        let handle = OwnedHandle(handle);

        let mut info: ProcessBasicInformation = unsafe { std::mem::zeroed() };
        let mut return_length: u32 = 0;
        let status = unsafe {
            NtQueryInformationProcess(
                handle.0,
                PROCESS_BASIC_INFORMATION_CLASS,
                &mut info as *mut ProcessBasicInformation as *mut c_void,
                std::mem::size_of::<ProcessBasicInformation>() as u32,
                &mut return_length,
            )
        };
        if status != 0 {
            return Err(format!(
                "NtQueryInformationProcess failed for Unity process {}: status 0x{:08X}",
                process_id, status as u32
            ));
        }
        if info.peb_base_address.is_null() {
            return Err(format!("Unity process {} reported no PEB", process_id));
        }

        let peb: PebPartial = read_remote(&handle, process_id, info.peb_base_address)?;
        if peb.process_parameters.is_null() {
            return Err(format!(
                "Unity process {} reported no process parameters",
                process_id
            ));
        }
        let parameters: RtlUserProcessParametersPartial =
            read_remote(&handle, process_id, peb.process_parameters)?;
        read_remote_unicode_string(&handle, process_id, &parameters.command_line)
    }

    fn read_remote<T>(
        handle: &OwnedHandle,
        process_id: u32,
        address: *const c_void,
    ) -> Result<T, String> {
        let mut value: T = unsafe { std::mem::zeroed() };
        let mut bytes_read = 0usize;
        let ok = unsafe {
            ReadProcessMemory(
                handle.0,
                address,
                &mut value as *mut T as *mut c_void,
                std::mem::size_of::<T>(),
                &mut bytes_read,
            )
        };
        if ok == 0 || bytes_read != std::mem::size_of::<T>() {
            return Err(format!(
                "Failed to read Unity process {} memory: {}",
                process_id,
                std::io::Error::last_os_error()
            ));
        }
        Ok(value)
    }

    fn read_remote_unicode_string(
        handle: &OwnedHandle,
        process_id: u32,
        value: &UnicodeString,
    ) -> Result<String, String> {
        let byte_len = usize::from(value.length) & !1usize;
        if byte_len == 0 {
            return Ok(String::new());
        }
        if value.buffer.is_null() {
            return Err(format!(
                "Unity process {} command line buffer is null",
                process_id
            ));
        }

        let mut buffer = vec![0u16; byte_len / 2];
        let mut bytes_read = 0usize;
        let ok = unsafe {
            ReadProcessMemory(
                handle.0,
                value.buffer as *const c_void,
                buffer.as_mut_ptr() as *mut c_void,
                byte_len,
                &mut bytes_read,
            )
        };
        if ok == 0 || bytes_read != byte_len {
            return Err(format!(
                "Failed to read Unity process {} command line: {}",
                process_id,
                std::io::Error::last_os_error()
            ));
        }
        Ok(String::from_utf16_lossy(&buffer))
    }

    fn wide_to_string(value: &[u16]) -> String {
        let length = value.iter().position(|&c| c == 0).unwrap_or(value.len());
        String::from_utf16_lossy(&value[..length])
    }
}

fn project_path_from_args(args: &[String]) -> Option<&str> {
    const PROJECT_PATH_ARG: &str = "-projectpath";

    for (index, arg) in args.iter().enumerate() {
        let lower = arg.to_ascii_lowercase();
        if lower == PROJECT_PATH_ARG {
            return args.get(index + 1).map(String::as_str);
        }

        if lower.starts_with("-projectpath=") {
            return arg.get(PROJECT_PATH_ARG.len() + 1..);
        }
    }

    None
}

fn unity_process_args_are_worker(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg.to_ascii_lowercase().contains("assetimportworker"))
}

fn split_windows_command_line(command_line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut backslashes = 0usize;
    let mut has_current = false;

    for ch in command_line.chars() {
        if ch == '\\' {
            backslashes += 1;
            has_current = true;
            continue;
        }

        if ch == '"' {
            current.extend(std::iter::repeat('\\').take(backslashes / 2));
            if backslashes % 2 == 0 {
                in_quotes = !in_quotes;
            } else {
                current.push('"');
            }
            backslashes = 0;
            has_current = true;
            continue;
        }

        if backslashes > 0 {
            current.extend(std::iter::repeat('\\').take(backslashes));
            backslashes = 0;
        }

        if ch.is_whitespace() && !in_quotes {
            if has_current {
                args.push(std::mem::take(&mut current));
                has_current = false;
            }
            continue;
        }

        current.push(ch);
        has_current = true;
    }

    if backslashes > 0 {
        current.extend(std::iter::repeat('\\').take(backslashes));
    }

    if has_current {
        args.push(current);
    }

    args
}

#[cfg(test)]
mod tests {
    use super::{
        cached_process_is_different_generation, cached_process_supersedes_candidate,
        classify_process_identity_liveness, launch_mode_from_args, normalize_project_identity,
        process_probe_cache_ttl_ms, project_path_from_args, split_windows_command_line,
        unity_process_args_are_worker, UnityEditorProcessInfo, UnityEditorProcessState,
        UnityProcessIdentityLiveness, UNITY_NON_RUNNING_PROCESS_PROBE_CACHE_TTL_MS,
        UNITY_RUNNING_PROCESS_PROBE_CACHE_TTL_MS,
    };

    fn process_info(
        state: UnityEditorProcessState,
        process_id: Option<u32>,
        checked_at_ms: u64,
    ) -> UnityEditorProcessInfo {
        UnityEditorProcessInfo {
            state,
            process_id,
            executable_path: None,
            project_path: Some(r"F:\Projects\Game".to_string()),
            checked_at_ms,
            last_error: None,
        }
    }

    #[test]
    fn non_running_process_cache_recovers_quickly() {
        let running = process_info(UnityEditorProcessState::Running, Some(42), 100);
        let not_running = process_info(UnityEditorProcessState::NotRunning, None, 100);
        let unknown = process_info(UnityEditorProcessState::Unknown, None, 100);

        assert_eq!(
            process_probe_cache_ttl_ms(&running),
            UNITY_RUNNING_PROCESS_PROBE_CACHE_TTL_MS
        );
        assert_eq!(
            process_probe_cache_ttl_ms(&not_running),
            UNITY_NON_RUNNING_PROCESS_PROBE_CACHE_TTL_MS
        );
        assert_eq!(
            process_probe_cache_ttl_ms(&unknown),
            UNITY_NON_RUNNING_PROCESS_PROBE_CACHE_TTL_MS
        );
    }

    #[test]
    fn newer_running_cache_rejects_late_absent_probe() {
        let cached = process_info(UnityEditorProcessState::Running, Some(5252), 200);
        let stale_absent = process_info(UnityEditorProcessState::NotRunning, None, 100);
        let equal_time_absent = process_info(UnityEditorProcessState::NotRunning, None, 200);
        let newer_running = process_info(UnityEditorProcessState::Running, Some(6262), 300);

        assert!(cached_process_supersedes_candidate(&cached, &stale_absent));
        assert!(cached_process_supersedes_candidate(
            &cached,
            &equal_time_absent
        ));
        assert!(!cached_process_supersedes_candidate(
            &cached,
            &newer_running
        ));
    }

    #[cfg(windows)]
    #[test]
    fn cached_running_entry_without_an_exit_wait_is_reverified() {
        let alive = process_info(UnityEditorProcessState::Running, Some(std::process::id()), 100);
        assert!(super::cached_running_process_is_alive(&alive));
        let mut child = std::process::Command::new("cmd").args(["/C", "exit 0"]).spawn().expect("child");
        let pid = child.id();
        child.wait().expect("child exit");
        drop(child);
        let exited = process_info(UnityEditorProcessState::Running, Some(pid), 100);
        assert!(!super::cached_running_process_is_alive(&exited));
        // Non-running entries keep their own short TTL.
        let absent = process_info(UnityEditorProcessState::NotRunning, None, 100);
        assert!(super::cached_running_process_is_alive(&absent));
    }

    #[test]
    fn old_pid_liveness_cannot_replace_new_project_generation() {
        let new_generation = process_info(UnityEditorProcessState::Running, Some(5252), 200);

        assert!(cached_process_is_different_generation(
            &new_generation,
            4242
        ));
        assert!(!cached_process_is_different_generation(
            &new_generation,
            5252
        ));
    }

    #[test]
    fn process_identity_requires_pid_creation_generation_match() {
        assert_eq!(
            classify_process_identity_liveness(false, None, Some(100)),
            UnityProcessIdentityLiveness::Exited
        );
        assert_eq!(
            classify_process_identity_liveness(true, Some(100), Some(100)),
            UnityProcessIdentityLiveness::Alive
        );
        assert_eq!(
            classify_process_identity_liveness(true, Some(101), Some(100)),
            UnityProcessIdentityLiveness::Replaced
        );
        assert_eq!(
            classify_process_identity_liveness(true, None, Some(100)),
            UnityProcessIdentityLiveness::Alive
        );
    }

    #[test]
    fn parses_unity_hub_project_path_argument_case_insensitively() {
        let args = split_windows_command_line(
            r#"E:\2022.3.58f1\Editor\Unity.exe -projectpath "J:\My project (2)" -useHub -hubIPC"#,
        );

        assert_eq!(project_path_from_args(&args), Some(r#"J:\My project (2)"#));
    }

    #[test]
    fn parses_locus_project_path_argument() {
        let args = split_windows_command_line(
            r#""C:\Program Files\Unity\Editor\Unity.exe" -projectPath D:\Projects\Game -batchmode"#,
        );

        assert_eq!(project_path_from_args(&args), Some(r#"D:\Projects\Game"#));
    }

    #[test]
    fn detects_headless_launch_flags() {
        let headless = split_windows_command_line(
            r#"Unity.exe -projectPath D:\Projects\Game -batchmode -nographics"#,
        );
        let interactive = split_windows_command_line(r#"Unity.exe -projectPath D:\Projects\Game"#);

        assert_eq!(
            launch_mode_from_args(&headless),
            super::super::UnityLaunchMode::Headless
        );
        assert_eq!(
            launch_mode_from_args(&interactive),
            super::super::UnityLaunchMode::Interactive
        );
    }

    #[test]
    fn parses_project_path_equals_form() {
        let args =
            split_windows_command_line(r#"Unity.exe -projectPath="D:\Projects\Game With Spaces""#);

        assert_eq!(
            project_path_from_args(&args),
            Some(r#"D:\Projects\Game With Spaces"#)
        );
    }

    #[test]
    fn detects_unity_asset_import_worker_processes() {
        let worker_args = split_windows_command_line(
            r#""C:\Unity\2022.3.47f1\Editor\Unity.exe" "-adb2" "-batchMode" "-noUpm" "-name" "AssetImportWorker1" "-projectPath" "D:/Projects/Game""#,
        );
        let editor_args = split_windows_command_line(
            r#"C:\Unity\2022.3.47f1\Editor\Unity.exe -projectpath "D:\Projects\Game" -useHub -hubIPC"#,
        );

        assert!(unity_process_args_are_worker(&worker_args));
        assert!(!unity_process_args_are_worker(&editor_args));
    }

    #[test]
    fn normalizes_extended_path_prefixes() {
        let normalized = normalize_project_identity(r#"\\?\D:\Projects\Game\"#).unwrap();

        #[cfg(windows)]
        assert_eq!(normalized, r#"d:\projects\game"#);

        #[cfg(not(windows))]
        assert_eq!(normalized, r#"D:\Projects\Game"#);
    }

    #[cfg(windows)]
    mod windows_probe {
        use super::super::{normalize_executable_path, probe_native, EditorInstanceManifest};

        #[test]
        fn parses_editor_instance_manifest_sample() {
            let raw = r#"{
	"process_id" : 571648,
	"version" : "2022.3.47f1",
	"app_path" : "E:/2022.3.47f1/Editor/Unity.exe",
	"app_contents_path" : "E:/2022.3.47f1/Editor/Data"
}"#;

            let manifest: EditorInstanceManifest = serde_json::from_str(raw).unwrap();

            assert_eq!(manifest.process_id, 571648);
            assert_eq!(
                manifest.app_path.as_deref(),
                Some("E:/2022.3.47f1/Editor/Unity.exe")
            );
        }

        #[test]
        fn editor_instance_manifest_tolerates_missing_app_path() {
            let manifest: EditorInstanceManifest =
                serde_json::from_str(r#"{"process_id": 42}"#).unwrap();

            assert_eq!(manifest.process_id, 42);
            assert!(manifest.app_path.is_none());
        }

        #[test]
        fn normalizes_executable_paths_across_slash_and_case() {
            assert_eq!(
                normalize_executable_path("E:/2022.3.47f1/Editor/Unity.exe"),
                normalize_executable_path(r"e:\2022.3.47f1\editor\UNITY.EXE")
            );
        }

        #[test]
        fn query_process_facts_reports_current_process_alive() {
            let facts = probe_native::query_process_facts(std::process::id()).unwrap();

            assert!(facts.alive);

            let image_path = facts.image_path.expect("image path should be readable");
            let current_exe_name = std::env::current_exe()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_ascii_lowercase();
            assert!(
                normalize_executable_path(&image_path).ends_with(&current_exe_name),
                "image path {:?} should end with {:?}",
                image_path,
                current_exe_name
            );

            let created_at = facts
                .created_at_unix_ms
                .expect("creation time should be readable");
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64;
            assert!(created_at <= now_ms);
        }

        #[test]
        fn reads_current_process_command_line() {
            let command_line = probe_native::read_process_command_line(std::process::id()).unwrap();

            let current_exe_name = std::env::current_exe()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_ascii_lowercase();
            assert!(
                command_line
                    .to_ascii_lowercase()
                    .contains(&current_exe_name),
                "command line {:?} should mention {:?}",
                command_line,
                current_exe_name
            );
        }

        #[test]
        fn enumerates_unity_process_ids_without_error() {
            probe_native::unity_editor_process_ids().unwrap();
        }
    }
}

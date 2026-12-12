use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

const CONFIG_FILE: &str = "python_runtime_config.json";
const MANAGED_RESOURCE_DIR: &str = "managed-python";
const LOCUS_SDK_RESOURCE_DIR: &str = "locus-python-sdk";
const MANAGED_WINDOWS_X64_ID: &str = "managed:windows-x64";
const MANAGED_PIP_ZIPAPP: &str = "pip.pyz";
const PY_LAUNCHER_TIMEOUT: Duration = Duration::from_millis(1500);
const PY_RUNTIME_PROBE_TIMEOUT: Duration = Duration::from_millis(2200);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PythonRuntimeSource {
    Managed,
    System,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PythonRuntimeInfo {
    pub id: String,
    pub label: String,
    pub path: String,
    pub version: Option<String>,
    pub source: PythonRuntimeSource,
    pub selected: bool,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PythonRuntimeState {
    pub runtimes: Vec<PythonRuntimeInfo>,
    pub selected_id: Option<String>,
    pub effective: Option<PythonRuntimeInfo>,
    pub missing_selected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PythonRuntimeConfig {
    #[serde(default)]
    selected_id: Option<String>,
    #[serde(default)]
    selected_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedPythonRuntime {
    pub path: PathBuf,
    pub version: Option<String>,
    pub source: PythonRuntimeSource,
    pub home: Option<PathBuf>,
    pub package_dir: Option<PathBuf>,
    pub pip_zipapp: Option<PathBuf>,
    /// Directory placed on PYTHONPATH that contains the bundled `locus`
    /// package. Available to both managed and selected system runtimes.
    pub sdk_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct SkillPythonModuleRegistration {
    pub package_id: String,
    pub module: String,
    pub import_root: PathBuf,
    pub source_path: PathBuf,
}

#[derive(Debug, Clone)]
struct LocusSdkConnection {
    url: String,
    token: String,
}

fn locus_sdk_connection() -> &'static RwLock<Option<LocusSdkConnection>> {
    static CONNECTION: OnceLock<RwLock<Option<LocusSdkConnection>>> = OnceLock::new();
    CONNECTION.get_or_init(|| RwLock::new(None))
}

pub fn set_locus_sdk_connection(url: String, token: String) {
    let mut connection = locus_sdk_connection()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *connection = Some(LocusSdkConnection { url, token });
}

pub fn clear_locus_sdk_connection() {
    let mut connection = locus_sdk_connection()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *connection = None;
}

pub fn locus_sdk_invocation_env() -> Vec<(String, String)> {
    let connection = locus_sdk_connection()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    connection
        .map(|connection| {
            vec![
                ("LOCUS_SDK_URL".to_string(), connection.url),
                ("LOCUS_SDK_TOKEN".to_string(), connection.token),
            ]
        })
        .unwrap_or_default()
}

type PythonRuntimeDiscoveryCache = Option<Vec<PythonRuntimeInfo>>;

pub fn config_file_name() -> &'static str {
    CONFIG_FILE
}

pub fn python_runtime_state(app_handle: Option<&AppHandle>) -> Result<PythonRuntimeState, String> {
    python_runtime_state_with_refresh(app_handle, false)
}

pub fn python_runtime_state_with_refresh(
    app_handle: Option<&AppHandle>,
    refresh: bool,
) -> Result<PythonRuntimeState, String> {
    python_runtime_state_with_options(app_handle, refresh, true)
}

pub fn python_runtime_state_with_options(
    app_handle: Option<&AppHandle>,
    refresh: bool,
    discover: bool,
) -> Result<PythonRuntimeState, String> {
    if !discover {
        return current_python_runtime_state(app_handle);
    }

    let config = load_config().unwrap_or_default();
    let mut runtimes = discover_python_runtimes_cached(app_handle, refresh);

    if let Some(path) = config
        .selected_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
    {
        let already_listed = runtimes
            .iter()
            .any(|runtime| same_path_str(&runtime.path, &path));
        if !already_listed {
            if let Some(info) = probe_python_runtime(
                runtime_id_for_path(&path),
                runtime_label(PythonRuntimeSource::System, None),
                PythonRuntimeSource::System,
                path,
            ) {
                runtimes.push(info);
            }
        }
    }

    let selected_id = config.selected_id.clone();
    let effective_id = selected_id
        .as_deref()
        .and_then(|id| {
            runtimes
                .iter()
                .find(|runtime| runtime.available && runtime.id == id)
                .map(|runtime| runtime.id.clone())
        })
        .or_else(|| {
            runtimes
                .iter()
                .find(|runtime| runtime.available && runtime.source == PythonRuntimeSource::Managed)
                .map(|runtime| runtime.id.clone())
        })
        .or_else(|| {
            runtimes
                .iter()
                .find(|runtime| runtime.available)
                .map(|runtime| runtime.id.clone())
        });

    let missing_selected = selected_id
        .as_deref()
        .map(|id| {
            !runtimes
                .iter()
                .any(|runtime| runtime.available && runtime.id == id)
        })
        .unwrap_or(false);

    for runtime in &mut runtimes {
        runtime.selected = effective_id
            .as_deref()
            .map(|id| runtime.id == id)
            .unwrap_or(false);
    }

    let effective = effective_id
        .as_deref()
        .and_then(|id| runtimes.iter().find(|runtime| runtime.id == id))
        .cloned();

    Ok(PythonRuntimeState {
        runtimes,
        selected_id: effective_id,
        effective,
        missing_selected,
    })
}

fn current_python_runtime_state(
    app_handle: Option<&AppHandle>,
) -> Result<PythonRuntimeState, String> {
    let config = load_config().unwrap_or_default();
    let mut runtimes = Vec::new();
    let managed_path = managed_python_executable_path(app_handle);

    if let Some(path) = config
        .selected_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
    {
        let source = if config.selected_id.as_deref() == Some(MANAGED_WINDOWS_X64_ID)
            || managed_path
                .as_ref()
                .is_some_and(|managed| same_path_str(&path.display().to_string(), managed))
        {
            PythonRuntimeSource::Managed
        } else {
            PythonRuntimeSource::System
        };
        runtimes.push(lightweight_runtime_info(
            config
                .selected_id
                .clone()
                .unwrap_or_else(|| runtime_id_for_path(&path)),
            source,
            path,
        ));
        if let Some(managed) = managed_path {
            let already_listed = runtimes
                .iter()
                .any(|runtime| same_path_str(&runtime.path, &managed));
            if !already_listed {
                runtimes.push(lightweight_runtime_info(
                    MANAGED_WINDOWS_X64_ID.to_string(),
                    PythonRuntimeSource::Managed,
                    managed,
                ));
            }
        }
    } else if let Some(path) = managed_path {
        runtimes.push(lightweight_runtime_info(
            MANAGED_WINDOWS_X64_ID.to_string(),
            PythonRuntimeSource::Managed,
            path,
        ));
    }

    let selected_id = config.selected_id.clone();
    let effective_id = selected_id
        .as_deref()
        .and_then(|id| {
            runtimes
                .iter()
                .find(|runtime| runtime.available && runtime.id == id)
                .map(|runtime| runtime.id.clone())
        })
        .or_else(|| {
            runtimes
                .iter()
                .find(|runtime| runtime.available && runtime.source == PythonRuntimeSource::Managed)
                .map(|runtime| runtime.id.clone())
        })
        .or_else(|| {
            runtimes
                .iter()
                .find(|runtime| runtime.available)
                .map(|runtime| runtime.id.clone())
        });

    let missing_selected = selected_id
        .as_deref()
        .map(|id| {
            !runtimes
                .iter()
                .any(|runtime| runtime.available && runtime.id == id)
        })
        .unwrap_or(false);

    for runtime in &mut runtimes {
        runtime.selected = effective_id
            .as_deref()
            .map(|id| runtime.id == id)
            .unwrap_or(false);
    }

    let effective = effective_id
        .as_deref()
        .and_then(|id| runtimes.iter().find(|runtime| runtime.id == id))
        .cloned();

    Ok(PythonRuntimeState {
        runtimes,
        selected_id: effective_id,
        effective,
        missing_selected,
    })
}

fn lightweight_runtime_info(
    id: String,
    source: PythonRuntimeSource,
    path: PathBuf,
) -> PythonRuntimeInfo {
    let available = path.is_file();
    let canonical = dunce::canonicalize(&path).unwrap_or(path);
    PythonRuntimeInfo {
        id,
        label: runtime_label(source.clone(), None),
        path: canonical.display().to_string(),
        version: None,
        source,
        selected: false,
        available,
    }
}

pub fn save_python_runtime_selection(
    selected_id: &str,
    app_handle: Option<&AppHandle>,
) -> Result<PythonRuntimeState, String> {
    let trimmed = selected_id.trim();
    if trimmed.is_empty() {
        return Err("Python runtime selection cannot be empty".to_string());
    }

    let state = python_runtime_state(app_handle)?;
    let Some(selected) = state
        .runtimes
        .iter()
        .find(|runtime| runtime.id == trimmed && runtime.available)
    else {
        return Err("Selected Python runtime is unavailable".to_string());
    };

    let config = PythonRuntimeConfig {
        selected_id: Some(selected.id.clone()),
        selected_path: Some(selected.path.clone()),
    };
    save_config(&config)?;

    python_runtime_state_with_refresh(app_handle, false)
}

pub fn resolve_effective_python(app_handle: Option<&AppHandle>) -> Option<ResolvedPythonRuntime> {
    let state = python_runtime_state(app_handle).ok()?;
    let effective = state.effective?;
    if !effective.available {
        return None;
    }
    let source = effective.source;
    let path = PathBuf::from(effective.path);
    let version = effective.version;
    let home = if source == PythonRuntimeSource::Managed {
        path.parent().map(Path::to_path_buf)
    } else {
        None
    };
    let package_dir = if source == PythonRuntimeSource::Managed {
        managed_python_package_dir(app_handle, version.as_deref())
    } else {
        None
    };
    let pip_zipapp = if source == PythonRuntimeSource::Managed {
        managed_python_pip_zipapp_path(app_handle)
    } else {
        None
    };
    let sdk_dir = locus_python_sdk_dir(app_handle);
    Some(ResolvedPythonRuntime {
        path,
        version,
        source,
        home,
        package_dir,
        pip_zipapp,
        sdk_dir,
    })
}

pub fn python_prompt_display(app_handle: Option<&AppHandle>) -> String {
    match resolve_effective_python(app_handle) {
        Some(runtime) => {
            let source = match runtime.source {
                PythonRuntimeSource::Managed => "managed",
                PythonRuntimeSource::System => "system",
            };
            let version = runtime.version.unwrap_or_else(|| "unknown".to_string());
            format!("{} Python {} ({})", source, version, runtime.path.display())
        }
        None => "unavailable".to_string(),
    }
}

/// Resolve at prompt construction so switching runtimes updates every tool surface.
pub fn render_python_tool_description(description: &str) -> String {
    if !description.contains("{python_runtime}")
        && !description.contains("{python_sdk_documentation}")
    {
        return description.to_string();
    }
    let runtime = resolve_effective_python(None);
    let docs_dir = locus_python_sdk_docs_dir(None);
    render_python_tool_description_with_context(description, runtime.as_ref(), docs_dir.as_deref())
}

fn render_python_tool_description_with_context(
    description: &str,
    runtime: Option<&ResolvedPythonRuntime>,
    docs_dir: Option<&Path>,
) -> String {
    let runtime = match runtime {
        Some(runtime) => format!(
            "Python {}",
            runtime.version.as_deref().unwrap_or("(version unknown)")
        ),
        None => "Python (runtime unavailable)".to_string(),
    };
    let documentation = match docs_dir {
        Some(path) => format!(
            "Read Locus SDK documentation as needed from `{}/`.",
            path.to_string_lossy()
                .replace('\\', "/")
                .trim_end_matches('/')
        ),
        None => "Locus SDK documentation is unavailable.".to_string(),
    };
    description
        .replace("{python_runtime}", &runtime)
        .replace("{python_sdk_documentation}", &documentation)
}

/// Env assignments that let the selected runtime locate its own stdlib and
/// package dir. Scoped to individual python/pip invocations (shell function
/// prefix, PATH shims) instead of the whole shell environment so unrelated
/// Python distributions (uvx, venv, conda, tool-bundled interpreters) never
/// inherit a foreign PYTHONHOME/PYTHONPATH and crash on startup.
fn python_invocation_env(runtime: &ResolvedPythonRuntime) -> Vec<(&'static str, String)> {
    let mut env = Vec::new();
    if let Some(home) = &runtime.home {
        env.push(("PYTHONHOME", home.display().to_string()));
    }
    if matches!(runtime.source, PythonRuntimeSource::Managed) {
        env.push(("PYTHONNOUSERSITE", "1".to_string()));
        env.push(("PIP_DISABLE_PIP_VERSION_CHECK", "1".to_string()));
        env.push(("PIP_NO_WARN_SCRIPT_LOCATION", "1".to_string()));
        if let Some(package_dir) = &runtime.package_dir {
            env.push(("PIP_TARGET", package_dir.display().to_string()));
        }
    }
    for (key, value) in locus_sdk_invocation_env() {
        let key = match key.as_str() {
            "LOCUS_SDK_URL" => "LOCUS_SDK_URL",
            "LOCUS_SDK_TOKEN" => "LOCUS_SDK_TOKEN",
            _ => continue,
        };
        env.push((key, value));
    }
    env
}

fn managed_package_dir(runtime: &ResolvedPythonRuntime) -> Option<&PathBuf> {
    if matches!(runtime.source, PythonRuntimeSource::Managed) {
        runtime.package_dir.as_ref()
    } else {
        None
    }
}

fn active_skill_python_modules() -> &'static RwLock<BTreeMap<String, SkillPythonModuleRegistration>>
{
    static MODULES: OnceLock<RwLock<BTreeMap<String, SkillPythonModuleRegistration>>> =
        OnceLock::new();
    MODULES.get_or_init(|| RwLock::new(BTreeMap::new()))
}

pub fn register_skill_python_modules(
    modules: impl IntoIterator<Item = SkillPythonModuleRegistration>,
) -> Result<(), String> {
    let mut registered = active_skill_python_modules()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut pending = BTreeMap::<String, SkillPythonModuleRegistration>::new();
    for registration in modules {
        if let Some(existing) = registered
            .get(&registration.module)
            .or_else(|| pending.get(&registration.module))
        {
            if normalize_path_key(&existing.source_path)
                != normalize_path_key(&registration.source_path)
            {
                return Err(format!(
                    "Python module '{}' from Skill package '{}' conflicts with active package '{}' ({} vs {})",
                    registration.module,
                    registration.package_id,
                    existing.package_id,
                    registration.source_path.display(),
                    existing.source_path.display()
                ));
            }
            continue;
        }
        pending.insert(registration.module.clone(), registration);
    }
    registered.extend(pending);
    Ok(())
}

fn python_path_dirs(runtime: &ResolvedPythonRuntime) -> Vec<PathBuf> {
    let modules = active_skill_python_modules()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    for registration in modules.values() {
        if seen.insert(normalize_path_key(&registration.import_root)) {
            dirs.push(registration.import_root.clone());
        }
    }
    drop(modules);
    if let Some(sdk_dir) = runtime.sdk_dir.as_ref() {
        if seen.insert(normalize_path_key(sdk_dir)) {
            dirs.push(sdk_dir.clone());
        }
    }
    if let Some(package_dir) = managed_package_dir(runtime) {
        if seen.insert(normalize_path_key(package_dir)) {
            dirs.push(package_dir.clone());
        }
    }
    dirs
}

/// `VAR='value' ` assignment prefix for sh function bodies and shim scripts.
/// PYTHONPATH prepends active Skill modules, the Locus SDK, and the managed
/// package dir while preserving a caller PYTHONPATH.
fn sh_python_env_assignments(runtime: &ResolvedPythonRuntime) -> String {
    let mut assigns = String::new();
    for (key, value) in python_invocation_env(runtime) {
        assigns.push_str(key);
        assigns.push('=');
        assigns.push_str(&shell_quote_posix(&value.replace('\\', "/")));
        assigns.push(' ');
    }
    let python_path = python_path_dirs(runtime);
    if !python_path.is_empty() {
        let joined = std::env::join_paths(&python_path)
            .ok()
            .map(|value| value.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let quoted = shell_quote_posix(&joined);
        let sep = if cfg!(target_os = "windows") {
            ';'
        } else {
            ':'
        };
        assigns.push_str(&format!(
            "PYTHONPATH={quoted}\"${{PYTHONPATH:+{sep}$PYTHONPATH}}\" "
        ));
    }
    assigns
}

pub fn ensure_python_shim_dir(runtime: &ResolvedPythonRuntime) -> Option<PathBuf> {
    let dir = crate::commands::persistent_config_dir()
        .ok()?
        .join("runtime-shims")
        .join("python");
    std::fs::create_dir_all(&dir).ok()?;

    #[cfg(target_os = "windows")]
    {
        let target = runtime.path.display().to_string();
        // The shim is its own cmd.exe process, so `set` stays local to one
        // python/pip invocation and nothing leaks into the caller.
        let mut env_lines = String::new();
        for (key, value) in python_invocation_env(runtime) {
            env_lines.push_str(&format!("set \"{}={}\"\r\n", key, value));
        }
        let python_path = python_path_dirs(runtime);
        if !python_path.is_empty() {
            let pkg = std::env::join_paths(&python_path)
                .ok()?
                .to_string_lossy()
                .to_string();
            env_lines.push_str(&format!(
                "if defined PYTHONPATH (set \"PYTHONPATH={pkg};%PYTHONPATH%\") else (set \"PYTHONPATH={pkg}\")\r\n"
            ));
        }
        let shim = format!("@echo off\r\n{}\"{}\" %*\r\n", env_lines, target);
        let pip_shim = format!("@echo off\r\n{}\"{}\" -m pip %*\r\n", env_lines, target);
        std::fs::write(dir.join("python.cmd"), &shim).ok()?;
        std::fs::write(dir.join("python3.cmd"), shim).ok()?;
        std::fs::write(dir.join("pip.cmd"), &pip_shim).ok()?;
        std::fs::write(dir.join("pip3.cmd"), pip_shim).ok()?;
    }

    #[cfg(not(target_os = "windows"))]
    {
        let target = shell_quote_posix(&runtime.path.display().to_string());
        let assigns = sh_python_env_assignments(runtime);
        let shim = format!("#!/bin/sh\n{}exec {} \"$@\"\n", assigns, target);
        let pip_shim = format!("#!/bin/sh\n{}exec {} -m pip \"$@\"\n", assigns, target);
        let python = dir.join("python");
        let python3 = dir.join("python3");
        let pip = dir.join("pip");
        let pip3 = dir.join("pip3");
        std::fs::write(&python, &shim).ok()?;
        std::fs::write(&python3, &shim).ok()?;
        std::fs::write(&pip, &pip_shim).ok()?;
        std::fs::write(&pip3, &pip_shim).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o755);
            let _ = std::fs::set_permissions(&python, mode.clone());
            let _ = std::fs::set_permissions(&python3, mode.clone());
            let _ = std::fs::set_permissions(&pip, mode.clone());
            let _ = std::fs::set_permissions(&pip3, mode);
        }
    }

    Some(dir)
}

pub fn prepend_python_to_path(
    current_path: Option<OsString>,
    runtime: &ResolvedPythonRuntime,
) -> Option<OsString> {
    let mut paths = Vec::new();
    if let Some(shim_dir) = ensure_python_shim_dir(runtime) {
        paths.push(shim_dir);
    }
    if let Some(parent) = runtime.path.parent() {
        paths.push(parent.to_path_buf());
    }

    crate::process_util::prepend_paths(current_path, paths)
}

pub fn sh_python_function_prefix(runtime: &ResolvedPythonRuntime) -> String {
    let executable = shell_quote_posix(&runtime.path.display().to_string().replace('\\', "/"));
    let assigns = sh_python_env_assignments(runtime);
    format!(
        "python() {{ {assigns}{exe} \"$@\"; }}\npython3() {{ {assigns}{exe} \"$@\"; }}\npip() {{ {assigns}{exe} -m pip \"$@\"; }}\npip3() {{ {assigns}{exe} -m pip \"$@\"; }}\n",
        assigns = assigns,
        exe = executable
    )
}

pub fn ensure_runtime_package_environment(runtime: &ResolvedPythonRuntime) -> Result<(), String> {
    if !matches!(&runtime.source, PythonRuntimeSource::Managed) {
        return Ok(());
    }

    let Some(package_dir) = runtime.package_dir.as_ref() else {
        return Ok(());
    };

    std::fs::create_dir_all(package_dir).map_err(|e| {
        format!(
            "Failed to create managed Python package dir '{}': {}",
            package_dir.display(),
            e
        )
    })?;

    if let Some(pip_zipapp) = runtime.pip_zipapp.as_ref().filter(|path| path.is_file()) {
        write_pip_module_shim(package_dir, pip_zipapp)?;
    }

    Ok(())
}

pub fn managed_python_path_env(
    current_path: Option<OsString>,
    runtime: &ResolvedPythonRuntime,
) -> Option<OsString> {
    let dirs = python_path_dirs(runtime);
    if dirs.is_empty() {
        return current_path;
    }
    crate::process_util::prepend_paths(current_path, dirs)
}

/// Complete environment for launching the selected interpreter directly.
/// Unlike the shell-wide environment, this is scoped to a Python child, so
/// managed-runtime PYTHONHOME/PYTHONPATH values cannot leak into unrelated
/// executables.
pub fn python_process_env(runtime: &ResolvedPythonRuntime) -> Vec<(String, OsString)> {
    let mut env = python_invocation_env(runtime)
        .into_iter()
        .map(|(key, value)| (key.to_string(), OsString::from(value)))
        .collect::<Vec<_>>();
    env.push(("PYTHONIOENCODING".to_string(), OsString::from("utf-8")));
    env.push(("PYTHONUTF8".to_string(), OsString::from("1")));

    if let Some(python_path) = managed_python_path_env(std::env::var_os("PYTHONPATH"), runtime) {
        env.push(("PYTHONPATH".to_string(), python_path));
    }
    if let Some(path) = prepend_python_to_path(std::env::var_os("PATH"), runtime) {
        env.push(("PATH".to_string(), path));
    }
    env
}

/// The selection lives in settings (`runtimes.python.*`); empty means unset.
fn load_config() -> Result<PythonRuntimeConfig, String> {
    let store = crate::settings::global::global();
    let text = |key: crate::settings::Key<String>| {
        Some(store.get(key)).filter(|value| !value.trim().is_empty())
    };
    Ok(PythonRuntimeConfig {
        selected_id: text(crate::settings::RUNTIMES_PYTHON_SELECTED_ID),
        selected_path: text(crate::settings::RUNTIMES_PYTHON_SELECTED_PATH),
    })
}

fn save_config(config: &PythonRuntimeConfig) -> Result<(), String> {
    let value = |text: &Option<String>| serde_json::Value::from(text.clone().unwrap_or_default());
    crate::settings::global::global()
        .set_values(&[
            (
                crate::settings::RUNTIMES_PYTHON_SELECTED_ID.index(),
                value(&config.selected_id),
            ),
            (
                crate::settings::RUNTIMES_PYTHON_SELECTED_PATH.index(),
                value(&config.selected_path),
            ),
        ])
        .map(|_| ())
        .map_err(|error| format!("Failed to save Python runtime selection: {error}"))
}

fn discover_python_runtimes(app_handle: Option<&AppHandle>) -> Vec<PythonRuntimeInfo> {
    let mut runtimes = Vec::new();
    if let Some(managed) = managed_python_runtime(app_handle) {
        runtimes.push(managed);
    }

    let mut seen = HashSet::new();
    for path in system_python_candidates() {
        let key = normalize_path_key(&path);
        if !seen.insert(key) {
            continue;
        }
        if let Some(info) = probe_python_runtime(
            runtime_id_for_path(&path),
            runtime_label(PythonRuntimeSource::System, None),
            PythonRuntimeSource::System,
            path,
        ) {
            runtimes.push(info);
        }
    }

    runtimes
}

fn discover_python_runtimes_cached(
    app_handle: Option<&AppHandle>,
    refresh: bool,
) -> Vec<PythonRuntimeInfo> {
    let cache = python_runtime_discovery_cache();
    if !refresh {
        if let Some(cached) = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .cloned()
        {
            return cached;
        }
    }

    let runtimes = discover_python_runtimes(app_handle);
    let mut cached = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *cached = Some(runtimes.clone());
    runtimes
}

fn python_runtime_discovery_cache() -> &'static Mutex<PythonRuntimeDiscoveryCache> {
    static CACHE: OnceLock<Mutex<PythonRuntimeDiscoveryCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn managed_python_runtime(app_handle: Option<&AppHandle>) -> Option<PythonRuntimeInfo> {
    let path = managed_python_executable_path(app_handle)?;
    if let Some(mut info) = probe_python_runtime(
        MANAGED_WINDOWS_X64_ID.to_string(),
        runtime_label(PythonRuntimeSource::Managed, None),
        PythonRuntimeSource::Managed,
        path.clone(),
    ) {
        info.id = MANAGED_WINDOWS_X64_ID.to_string();
        return Some(info);
    }

    Some(PythonRuntimeInfo {
        id: MANAGED_WINDOWS_X64_ID.to_string(),
        label: runtime_label(PythonRuntimeSource::Managed, None),
        path: path.display().to_string(),
        version: None,
        source: PythonRuntimeSource::Managed,
        selected: false,
        available: false,
    })
}

fn managed_python_roots(app_handle: Option<&AppHandle>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(app) = app_handle {
        if let Ok(resource_dir) = app.path().resource_dir() {
            roots.push(resource_dir);
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            roots.push(exe_dir.to_path_buf());
            roots.push(exe_dir.join("resources"));
        }
    }

    #[cfg(debug_assertions)]
    roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("gen"));
    roots
}

fn managed_python_executable_path(app_handle: Option<&AppHandle>) -> Option<PathBuf> {
    find_managed_python_executable(&managed_python_roots(app_handle))
}

fn managed_python_pip_zipapp_path(app_handle: Option<&AppHandle>) -> Option<PathBuf> {
    managed_python_roots(app_handle)
        .into_iter()
        .map(|root| root.join(MANAGED_RESOURCE_DIR).join(MANAGED_PIP_ZIPAPP))
        .find(|candidate| candidate.is_file())
}

fn locus_python_sdk_roots(app_handle: Option<&AppHandle>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(app) = app_handle {
        if let Ok(resource_dir) = app.path().resource_dir() {
            candidates.push(resource_dir.join(LOCUS_SDK_RESOURCE_DIR));
        }
    }
    // Prompt generation resolves the SDK without a Tauri AppHandle.
    #[cfg(target_os = "macos")]
    if candidates.is_empty() {
        if let Some(resources) = crate::process_util::macos_resource_dir() {
            candidates.push(resources.join(LOCUS_SDK_RESOURCE_DIR));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join(LOCUS_SDK_RESOURCE_DIR));
            candidates.push(exe_dir.join("resources").join(LOCUS_SDK_RESOURCE_DIR));
        }
    }
    candidates
}

pub(crate) fn locus_python_sdk_dir(app_handle: Option<&AppHandle>) -> Option<PathBuf> {
    let mut candidates = locus_python_sdk_roots(app_handle);
    #[cfg(debug_assertions)]
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../python"));
    candidates
        .into_iter()
        .find(|root| root.join("locus").join("__init__.py").is_file())
}

pub(crate) fn locus_python_sdk_docs_dir(app_handle: Option<&AppHandle>) -> Option<PathBuf> {
    let mut candidates = locus_python_sdk_roots(app_handle)
        .into_iter()
        .map(|root| root.join("docs"))
        .collect::<Vec<_>>();
    #[cfg(debug_assertions)]
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../prompt/python-sdk"));
    candidates
        .into_iter()
        .find(|root| root.join("overview.md").is_file())
        .map(|root| dunce::canonicalize(&root).unwrap_or(root))
}

fn find_managed_python_executable(roots: &[PathBuf]) -> Option<PathBuf> {
    roots
        .iter()
        .map(|root| managed_python_executable_under(root))
        .find(|candidate| candidate.is_file())
}

fn managed_python_executable_under(root: &Path) -> PathBuf {
    let base = root.join(MANAGED_RESOURCE_DIR).join("windows-x64");
    if cfg!(target_os = "windows") {
        base.join("python.exe")
    } else {
        base.join("bin").join("python3")
    }
}

fn managed_python_package_dir(
    app_handle: Option<&AppHandle>,
    version: Option<&str>,
) -> Option<PathBuf> {
    let data_dir = if let Some(app) = app_handle {
        crate::commands::resolve_runtime_storage_dir(app).ok()
    } else {
        crate::commands::packaged_runtime_storage_dir()
            .ok()
            .flatten()
    }?;
    Some(
        data_dir
            .join(MANAGED_RESOURCE_DIR)
            .join(managed_python_platform_id())
            .join(managed_python_version_tag(version))
            .join("site-packages"),
    )
}

fn managed_python_platform_id() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows-x64"
    } else {
        "default"
    }
}

fn managed_python_version_tag(version: Option<&str>) -> String {
    let Some(version) = version.map(str::trim).filter(|value| !value.is_empty()) else {
        return "python".to_string();
    };
    let mut parts = version.split('.');
    let Some(major) = parts.next().filter(|value| !value.is_empty()) else {
        return "python".to_string();
    };
    let Some(minor) = parts.next().filter(|value| !value.is_empty()) else {
        return format!("python-{}", major);
    };
    format!("python-{}.{}", major, minor)
}

fn write_pip_module_shim(package_dir: &Path, pip_zipapp: &Path) -> Result<(), String> {
    let pip_dir = package_dir.join("pip");
    std::fs::create_dir_all(&pip_dir).map_err(|e| {
        format!(
            "Failed to create pip shim dir '{}': {}",
            pip_dir.display(),
            e
        )
    })?;

    let zipapp_literal = serde_json::to_string(&pip_zipapp.display().to_string())
        .map_err(|e| format!("Failed to serialize pip zipapp path: {}", e))?;
    let init_path = pip_dir.join("__init__.py");
    if !init_path.is_file() {
        std::fs::write(&init_path, "# Locus managed Python pip shim.\n")
            .map_err(|e| format!("Failed to write pip shim '{}': {}", init_path.display(), e))?;
    }

    let main = format!(
        "import os\nimport runpy\nimport sys\n\nPIP_ZIPAPP = {zipapp_literal}\nSTUB_ROOT = os.path.dirname(os.path.dirname(__file__))\nSTUB_ROOT_KEY = os.path.normcase(os.path.normpath(STUB_ROOT))\nsys.path = [entry for entry in sys.path if os.path.normcase(os.path.normpath(entry or os.curdir)) != STUB_ROOT_KEY]\nfor name in list(sys.modules):\n    if name == 'pip' or name.startswith('pip.'):\n        del sys.modules[name]\nif PIP_ZIPAPP not in sys.path:\n    sys.path.insert(0, PIP_ZIPAPP)\nsys.argv[0] = PIP_ZIPAPP\nrunpy.run_path(PIP_ZIPAPP, run_name='__main__')\n"
    );
    let main_path = pip_dir.join("__main__.py");
    std::fs::write(&main_path, main)
        .map_err(|e| format!("Failed to write pip shim '{}': {}", main_path.display(), e))
}

fn system_python_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Ok(value) = std::env::var("LOCUS_PYTHON_PATH") {
        let trimmed = value.trim().trim_matches('"');
        if !trimmed.is_empty() {
            candidates.push(PathBuf::from(trimmed));
        }
    }

    candidates.extend(py_launcher_candidates());

    #[cfg(target_os = "windows")]
    let names: &[&str] = &["python.exe", "python3.exe"];
    #[cfg(not(target_os = "windows"))]
    let names: &[&str] = &["python3", "python"];

    candidates.extend(find_programs_in_path(names));
    candidates
}

fn find_programs_in_path(names: &[&str]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(path_var) = std::env::var_os("PATH") else {
        return out;
    };
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                out.push(candidate);
            }
        }
    }
    out
}

#[cfg(target_os = "windows")]
fn py_launcher_candidates() -> Vec<PathBuf> {
    let launcher = find_programs_in_path(&["py.exe", "py"]).into_iter().next();
    let Some(launcher) = launcher else {
        return Vec::new();
    };
    let mut command = Command::new(launcher);
    command.arg("-0p");
    let output = command_output_with_timeout(command, PY_LAUNCHER_TIMEOUT);
    let Ok(output) = output else {
        return Vec::new();
    };
    let Some(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_py_launcher_paths(&text)
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

#[cfg(not(target_os = "windows"))]
fn py_launcher_candidates() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(target_os = "windows")]
fn parse_py_launcher_paths(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let bytes = trimmed.as_bytes();
            for index in 0..bytes.len().saturating_sub(2) {
                if bytes[index].is_ascii_alphabetic()
                    && bytes[index + 1] == b':'
                    && matches!(bytes[index + 2], b'\\' | b'/')
                {
                    return Some(trimmed[index..].trim().to_string());
                }
            }
            None
        })
        .collect()
}

fn probe_python_runtime(
    id: String,
    fallback_label: String,
    source: PythonRuntimeSource,
    candidate: PathBuf,
) -> Option<PythonRuntimeInfo> {
    if !candidate.is_file() {
        return None;
    }

    let mut command = Command::new(&candidate);
    if source == PythonRuntimeSource::Managed {
        if let Some(home) = candidate.parent() {
            command.env("PYTHONHOME", home);
            command.env("PYTHONNOUSERSITE", "1");
        }
        command.env_remove("PYTHONPATH");
    }
    command
        .arg("-c")
        .arg("import sys; print('{}.{}.{}'.format(*sys.version_info[:3])); print(sys.executable)");
    let output = command_output_with_timeout(command, PY_RUNTIME_PROBE_TIMEOUT)
        .ok()
        .flatten()?;

    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let version = lines.next().map(str::to_string);
    let executable = lines
        .next()
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .unwrap_or(candidate);
    let path = dunce::canonicalize(&executable).unwrap_or(executable);
    let label = runtime_label(source.clone(), version.as_deref());

    Some(PythonRuntimeInfo {
        id,
        label: if label.is_empty() {
            fallback_label
        } else {
            label
        },
        path: path.display().to_string(),
        version,
        source,
        selected: false,
        available: true,
    })
}

fn command_output_with_timeout(
    mut command: Command,
    timeout: Duration,
) -> std::io::Result<Option<Output>> {
    crate::process_util::suppress_command_window(&mut command);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn()?;
    let started_at = Instant::now();

    loop {
        if child.try_wait()?.is_some() {
            return child.wait_with_output().map(Some);
        }

        if started_at.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }

        std::thread::sleep(Duration::from_millis(25));
    }
}

fn runtime_label(source: PythonRuntimeSource, version: Option<&str>) -> String {
    let source_label = match source {
        PythonRuntimeSource::Managed => "Managed Python",
        PythonRuntimeSource::System => "System Python",
    };
    match version {
        Some(version) if !version.trim().is_empty() => format!("{} {}", source_label, version),
        _ => source_label.to_string(),
    }
}

fn runtime_id_for_path(path: &Path) -> String {
    format!("system:{}", normalize_path_key(path))
}

fn normalize_path_key(path: &Path) -> String {
    let raw = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = raw.display().to_string().replace('\\', "/");
    if cfg!(target_os = "windows") {
        text.to_ascii_lowercase()
    } else {
        text
    }
}

fn same_path_str(left: &str, right: &Path) -> bool {
    let left_key = normalize_path_key(Path::new(left));
    let right_key = normalize_path_key(right);
    left_key == right_key
}

fn shell_quote_posix(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::{
        find_managed_python_executable, managed_python_executable_under,
        managed_python_version_tag, sh_python_function_prefix,
    };

    #[cfg(target_os = "windows")]
    #[test]
    fn parses_py_launcher_paths_with_spaces() {
        use super::parse_py_launcher_paths;

        let output = r#"
 -V:3.13 *        C:\Users\Test User\AppData\Local\Programs\Python\Python313\python.exe
 -V:3.12          C:\Python312\python.exe
"#;
        assert_eq!(
            parse_py_launcher_paths(output),
            vec![
                r"C:\Users\Test User\AppData\Local\Programs\Python\Python313\python.exe",
                r"C:\Python312\python.exe"
            ]
        );
    }

    fn system_runtime(path: &str) -> super::ResolvedPythonRuntime {
        super::ResolvedPythonRuntime {
            path: std::path::PathBuf::from(path),
            version: None,
            source: super::PythonRuntimeSource::System,
            home: None,
            package_dir: None,
            pip_zipapp: None,
            sdk_dir: None,
        }
    }

    fn managed_runtime(path: &str) -> super::ResolvedPythonRuntime {
        let path = std::path::PathBuf::from(path);
        super::ResolvedPythonRuntime {
            home: path.parent().map(std::path::Path::to_path_buf),
            package_dir: Some(std::path::PathBuf::from("E:/data/managed/site-packages")),
            path,
            version: Some("3.13.12".to_string()),
            source: super::PythonRuntimeSource::Managed,
            pip_zipapp: None,
            sdk_dir: None,
        }
    }

    #[test]
    fn python_tool_description_shows_runtime_version_and_docs_directory_only() {
        let prompt = crate::prompt::parse_tool_prompt(crate::prompt::tools::PYTHON);
        let docs = std::path::Path::new("C:/Locus Resources/locus-python-sdk/docs");
        let managed = super::render_python_tool_description_with_context(
            &prompt.description,
            Some(&managed_runtime("C:/Python/python.exe")),
            Some(docs),
        );
        assert_eq!(managed, "Run Python 3.13.12 code. Read Locus SDK documentation as needed from `C:/Locus Resources/locus-python-sdk/docs/`.");
        let mut system = system_runtime("C:/System/python.exe");
        system.version = Some("3.14.1".to_string());
        let selected = super::render_python_tool_description_with_context(
            &prompt.description,
            Some(&system),
            Some(docs),
        );
        assert!(selected.starts_with("Run Python 3.14.1 code."));
        assert!(!selected.contains("3.13.12"));
        assert!(!selected.contains("overview.md"));
        let missing =
            super::render_python_tool_description_with_context(&prompt.description, None, None);
        assert_eq!(
            missing,
            "Run Python (runtime unavailable) code. Locus SDK documentation is unavailable."
        );
    }

    #[test]
    fn python_sdk_docs_can_be_read_without_an_index_request() {
        let docs = super::locus_python_sdk_docs_dir(None).expect("SDK docs directory");
        assert!(docs.is_absolute());
        for topic in [
            "agents",
            "sessions",
            "tools",
            "tasks",
            "unity",
            "assets",
            "worktrees",
            "merges",
            "callbacks",
        ] {
            let content = std::fs::read_to_string(docs.join(format!("{topic}.md")))
                .expect("read topic directly");
            assert!(content.starts_with("# "), "{topic}");
            assert!(!content.contains("action=help"), "{topic}");
        }
    }

    #[test]
    fn sh_prefix_defines_python_and_python3_functions() {
        let prefix = sh_python_function_prefix(&system_runtime("C:/Tools/Python/python.exe"));
        assert!(prefix.contains("python()"));
        assert!(prefix.contains("python3()"));
        assert!(prefix.contains("pip()"));
        assert!(prefix.contains("pip3()"));
        assert!(prefix.contains("'C:/Tools/Python/python.exe'"));
    }

    #[test]
    fn sh_prefix_scopes_runtime_env_to_the_invocation() {
        let prefix = sh_python_function_prefix(&managed_runtime("F:\\gen\\python\\python.exe"));
        // Self-location env rides inside the function bodies as per-invocation
        // assignment prefixes, never as standalone exports.
        assert!(prefix.contains("PYTHONHOME='F:/gen/python'"));
        assert!(prefix.contains("PYTHONPATH='E:/data/managed/site-packages'"));
        assert!(prefix.contains("PIP_TARGET='E:/data/managed/site-packages'"));
        assert!(prefix.contains("${PYTHONPATH:+"));
        assert!(!prefix.contains("export"));
        for line in prefix.lines() {
            assert!(
                line.starts_with("python() {")
                    || line.starts_with("python3() {")
                    || line.starts_with("pip() {")
                    || line.starts_with("pip3() {"),
                "unexpected top-level line: {line}"
            );
        }
    }

    #[test]
    fn sh_prefix_for_system_python_has_no_runtime_env() {
        let prefix = sh_python_function_prefix(&system_runtime("/usr/bin/python3"));
        assert!(!prefix.contains("PYTHONHOME"));
        assert!(!prefix.contains("PYTHONPATH"));
        assert!(!prefix.contains("PIP_TARGET"));
    }

    #[test]
    fn managed_python_version_tag_uses_major_minor() {
        assert_eq!(managed_python_version_tag(Some("3.13.12")), "python-3.13");
        assert_eq!(managed_python_version_tag(Some("3")), "python-3");
        assert_eq!(managed_python_version_tag(None), "python");
    }

    #[test]
    fn managed_python_lookup_ignores_missing_runtime() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("gen");
        std::fs::create_dir_all(&root).expect("create root");

        assert_eq!(find_managed_python_executable(&[root]), None);
    }

    #[test]
    fn managed_python_lookup_returns_existing_runtime() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().to_path_buf();
        let expected = managed_python_executable_under(&root);
        std::fs::create_dir_all(expected.parent().expect("runtime parent"))
            .expect("create runtime parent");
        std::fs::write(&expected, b"").expect("write runtime marker");

        assert_eq!(find_managed_python_executable(&[root]), Some(expected));
    }
}

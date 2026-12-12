use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use super::misc::truncate_utf8_middle;
use super::{make_exec, ToolDef, ToolResult};
use crate::process_util::{
    async_command, augment_path_with_git, augment_path_with_github_cli, command, spawn_managed,
    ManagedChild, ProcessOwner,
};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
// Interactive commands wait for a human to finish typing in a terminal window,
// so the default budget is much larger than the regular one.
const INTERACTIVE_DEFAULT_TIMEOUT_MS: u64 = 600_000;
const INTERACTIVE_POLL_INTERVAL_MS: u64 = 300;
/// Git for Windows' `sh.exe` silently cuts its `-c` argument at 8186 bytes (read
/// back through `$BASH_EXECUTION_STRING`), so a long heredoc loses its closing
/// delimiter and everything after it.
const WINDOWS_SH_C_ARGUMENT_LIMIT_BYTES: usize = 8_186;
/// Scripts longer than this (Locus's function prefix counts too) run from a
/// temporary script file instead, leaving a margin below the cut-off.
const WINDOWS_SH_MAX_INLINE_SCRIPT_BYTES: usize = 6_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Sh,  // sh / Git Bash
    Cmd, // cmd.exe
}

pub fn detect_shell() -> ShellKind {
    static SHELL: OnceLock<ShellKind> = OnceLock::new();
    *SHELL.get_or_init(|| {
        if cfg!(target_os = "windows") {
            let mut probe = command("sh");
            probe
                .arg("-c")
                .arg("echo ok")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            if let Some(path) = augment_path_with_git(std::env::var_os("PATH")) {
                probe.env("PATH", path);
            }
            let ok = probe.status().map(|s| s.success()).unwrap_or(false);
            if ok {
                ShellKind::Sh
            } else {
                ShellKind::Cmd
            }
        } else {
            ShellKind::Sh
        }
    })
}

pub fn shell_display_name() -> &'static str {
    match detect_shell() {
        ShellKind::Sh => {
            if cfg!(target_os = "windows") {
                "sh (Git Bash)"
            } else {
                "sh"
            }
        }
        ShellKind::Cmd => "cmd.exe",
    }
}

#[cfg(target_os = "windows")]
fn find_pwsh_in_path(path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path = path?;
    for directory in std::env::split_paths(path) {
        let candidate = directory.join("pwsh.exe");
        if candidate.is_file() {
            return Some(dunce::canonicalize(&candidate).unwrap_or(candidate));
        }
    }
    None
}

#[cfg(target_os = "windows")]
fn detect_pwsh_path() -> Option<PathBuf> {
    // Match the bash tool's effective PATH: a PowerShell installation added
    // to the machine/user registry after Locus started should be visible to
    // both command execution and the environment prompt without a restart.
    let path = crate::process_util::augment_path_with_registry_paths(std::env::var_os("PATH"))
        .or_else(|| std::env::var_os("PATH"));
    find_pwsh_in_path(path.as_deref())
}

#[cfg(not(target_os = "windows"))]
fn detect_pwsh_path() -> Option<PathBuf> {
    None
}

#[cfg(target_os = "windows")]
fn prepend_pwsh_directory_to_path(
    current_path: Option<OsString>,
    pwsh_path: &Path,
) -> Option<OsString> {
    let directory = pwsh_path.parent()?.to_path_buf();
    let directory_key = directory.to_string_lossy().to_ascii_lowercase();
    let original_path = current_path.clone();
    let mut paths: Vec<PathBuf> = current_path
        .as_ref()
        .map(|value| std::env::split_paths(value).collect())
        .unwrap_or_default();
    paths.retain(|entry| entry.to_string_lossy().to_ascii_lowercase() != directory_key);
    paths.insert(0, directory);
    std::env::join_paths(paths).ok().or(original_path)
}

fn render_powershell_runtime_env_prompt(pwsh_path: Option<&Path>) -> String {
    match pwsh_path {
        Some(path) => {
            let display_path = path.to_string_lossy().replace('\\', "/");
            format!(
                "## PowerShell Runtime\n\n`pwsh` is available on the bash `PATH`. Invoke it directly as `pwsh`; the resolved executable is `{display_path}`. Use `pwsh` for PowerShell scripts and UTF-8 text. Use `powershell.exe` only when Windows PowerShell 5.1 compatibility is required."
            )
        }
        None => "## PowerShell Runtime\n\n`pwsh` is unavailable. Use `powershell.exe` for PowerShell tasks. When reading UTF-8 files, pass `-Encoding UTF8`; keep non-ASCII `.ps1` source ASCII-only or save it with a UTF-8 BOM."
            .to_string(),
    }
}

/// Windows-only runtime fact and execution guidance injected directly into
/// every agent's rendered env prompt. This stays dynamic instead of living in
/// an agent env.md so project/plugin agents receive the same machine state.
pub fn powershell_runtime_env_prompt() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        return Some(render_powershell_runtime_env_prompt(
            detect_pwsh_path().as_deref(),
        ));
    }

    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// Windows-only friction rules appended to the bash tool description when the
/// shell is Git Bash. Kept out of tools/bash.json so macOS/Linux sessions
/// never see them.
const WINDOWS_SH_GUIDANCE: &str = "\n\nWindows (Git Bash) rules:\n\
- Write paths with forward slashes ('F:/Proj/File.cs'); inside double quotes a backslash is an escape character, so \"F:\\dir\\\" swallows the closing quote\n\
- Native tools may end lines with \\r: strip captured values with `tr -d '\\r'` before reusing them\n\
- When embedding powershell.exe -Command, single-quote the whole command so bash does not expand $vars first; PowerShell error text can arrive garbled from legacy-codepage tools - prefer pure bash or the read/write/edit tools\n\
- For content with nested quotes or backslashes (JSON, sed programs), write a python heredoc (python - <<'PY' ... PY) instead of stacking shell escape layers";

/// Decode child-process output. Native Windows tools (PowerShell 5.1 cmdlets
/// among others) emit legacy ANSI-codepage bytes (e.g. GBK on zh-CN systems);
/// lossy UTF-8 alone turns their diagnostics into unreadable U+FFFD soup.
pub(super) fn decode_console_bytes(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => {
            let lossy = String::from_utf8_lossy(bytes);
            // A mostly-valid UTF-8 stream with sparse invalid bytes is UTF-8
            // with noise, not ANSI text; reinterpreting it as the ANSI
            // codepage would garble the valid majority.
            let replacements = lossy.matches('\u{FFFD}').count();
            if replacements * 64 < lossy.chars().count() {
                return lossy.into_owned();
            }
            decode_ansi_codepage(bytes).unwrap_or_else(|| lossy.into_owned())
        }
    }
}

#[cfg(target_os = "windows")]
fn decode_ansi_codepage(bytes: &[u8]) -> Option<String> {
    use windows::Win32::Globalization::{GetACP, MultiByteToWideChar, MB_ERR_INVALID_CHARS};

    let codepage = unsafe { GetACP() };
    if codepage == 65001 {
        // System codepage is UTF-8; the strict parse above already failed.
        return None;
    }
    unsafe {
        let needed = MultiByteToWideChar(codepage, MB_ERR_INVALID_CHARS, bytes, None);
        if needed <= 0 {
            return None;
        }
        let mut wide = vec![0u16; needed as usize];
        let written = MultiByteToWideChar(codepage, MB_ERR_INVALID_CHARS, bytes, Some(&mut wide));
        if written <= 0 {
            return None;
        }
        wide.truncate(written as usize);
        String::from_utf16(&wide).ok()
    }
}

#[cfg(not(target_os = "windows"))]
fn decode_ansi_codepage(_bytes: &[u8]) -> Option<String> {
    None
}

pub(super) fn bash() -> ToolDef {
    let prompt = crate::prompt::parse_tool_prompt(crate::prompt::tools::BASH);
    let mut description = prompt.description;
    if cfg!(target_os = "windows") && detect_shell() == ShellKind::Sh {
        description.push_str(WINDOWS_SH_GUIDANCE);
    }
    ToolDef {
        name: "bash".to_string(),
        description,
        parameters: prompt.parameters,
        // Arbitrary shell commands can touch anything in the workspace.
        mutates_workspace: true,
        execute: make_exec(|args, ctx| {
            Box::pin(async move {
                let mut cancel_rx = ctx.cancel_rx.clone();
                let progress = ctx.progress.clone();
                let output_reporter = ctx.output.clone();
                let background = ctx.background;
                let command = match args.get("command").and_then(|v| v.as_str()) {
                    Some(c) => c.to_string(),
                    None => {
                        return ToolResult {
                            output: "Missing required parameter: command".to_string(),
                            is_error: true,
                        };
                    }
                };
                let _desc = args
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let interactive = args
                    .get("interactive")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let timeout_ms =
                    args.get("timeout")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(if interactive {
                            INTERACTIVE_DEFAULT_TIMEOUT_MS
                        } else {
                            DEFAULT_TIMEOUT_MS
                        });
                let workdir = args
                    .get("workdir")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let workdir = match workdir {
                    Some(dir) => match super::filesystem::resolve_context_path(&ctx, &dir) {
                        Ok(path) => path,
                        Err(result) => return result,
                    },
                    None => return ToolResult {
                        output: "Missing required parameter: workdir".to_string(),
                        is_error: true,
                    },
                };
                let process_owner = ctx.process_owner.clone().unwrap_or_else(|| ProcessOwner {
                    working_dir: Some(workdir.clone()),
                    ..Default::default()
                });

                let python =
                    crate::python_runtime::resolve_effective_python(ctx.app_handle.as_ref());
                if let Some(ref python) = python {
                    if let Err(error) =
                        crate::python_runtime::ensure_runtime_package_environment(python)
                    {
                        return ToolResult {
                            output: error,
                            is_error: true,
                        };
                    }
                }

                let pwsh = detect_pwsh_path();
                let sh_command = || {
                    let mut prefix = String::new();
                    if let Some(ref python) = python {
                        prefix.push_str(&crate::python_runtime::sh_python_function_prefix(python));
                    }
                    if let Some(ref pwsh) = pwsh {
                        prefix.push_str(&sh_pwsh_function_prefix(pwsh));
                    }
                    prefix.push_str(&command);
                    prefix
                };

                let envs = collect_shell_env(python.as_ref(), pwsh.as_deref());

                if interactive {
                    if let Some(report) = progress.as_ref() {
                        report(format!("Interactive command running: {}", command));
                    }
                    let interactive_sh_command = sh_command();
                    let run = run_interactive_command(
                        &command,
                        &interactive_sh_command,
                        &workdir,
                        &envs,
                        (!background).then_some(timeout_ms),
                        process_owner,
                    );
                    return if let Some(ref mut cancel_rx) = cancel_rx {
                        tokio::select! {
                            result = run => result,
                            _ = cancel_rx.changed() => ToolResult {
                                output: "Command cancelled.".to_string(),
                                is_error: true,
                            },
                        }
                    } else {
                        run.await
                    };
                }

                // Held until the command finishes; dropping it deletes the script file.
                let script_file;
                let mut cmd = if cfg!(target_os = "windows") && detect_shell() == ShellKind::Cmd {
                    let wrapped = format!("chcp 65001 >nul && {}", command);
                    let mut c = async_command("cmd");
                    c.arg("/S").arg("/C").arg(&wrapped);
                    script_file = None;
                    c
                } else {
                    let script = sh_command();
                    // The helper functions sit before the command, so `sh` line
                    // numbers are offset by their line count.
                    let prefix_lines = script
                        .matches('\n')
                        .count()
                        .saturating_sub(command.matches('\n').count());
                    match sh_script_command(script, prefix_lines) {
                        Ok((c, file)) => {
                            script_file = file;
                            c
                        }
                        Err(message) => {
                            return ToolResult {
                                output: message,
                                is_error: true,
                            };
                        }
                    }
                };
                cmd.stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped());
                cmd.kill_on_drop(true);

                for (key, value) in &envs {
                    cmd.env(key, value);
                }

                cmd.current_dir(&workdir);

                if let Some(report) = progress.as_ref() {
                    report(format!("Command running: {}", command));
                }
                let execution = run_captured_command_with_input(
                    cmd,
                    None,
                    output_reporter,
                    process_owner,
                    ctx.output_path.clone(),
                );
                let result = if background {
                    if let Some(ref mut cancel_rx) = cancel_rx {
                        tokio::select! {
                            result = execution => result,
                            _ = cancel_rx.changed() => {
                                return ToolResult {
                                    output: "Command cancelled.".to_string(),
                                    is_error: true,
                                };
                            }
                        }
                    } else {
                        execution.await
                    }
                } else {
                    let execution = tokio::time::timeout(
                        std::time::Duration::from_millis(timeout_ms),
                        execution,
                    );
                    let timed = if let Some(ref mut cancel_rx) = cancel_rx {
                        tokio::select! {
                            result = execution => result,
                            _ = cancel_rx.changed() => {
                                return ToolResult {
                                    output: "Command cancelled.".to_string(),
                                    is_error: true,
                                };
                            }
                        }
                    } else {
                        execution.await
                    };
                    match timed {
                        Ok(result) => result,
                        Err(_) => {
                            return ToolResult {
                                output: format!(
                                    "Command timed out after {}ms: {}",
                                    timeout_ms, command
                                ),
                                is_error: true,
                            };
                        }
                    }
                };

                match result {
                    Ok(output) => {
                        let mut out = decode_console_bytes(&output.bytes);
                        if let Some(file) = &script_file {
                            out = file.mask_path(&out);
                        }

                        if out.len() > 50_000 {
                            let total_bytes = out.len();
                            out = format!(
                                "{}\n\n(output truncated, {} bytes total)",
                                truncate_utf8_middle(&out, 50_000),
                                total_bytes
                            );
                        }

                        if out.is_empty() {
                            out = "(no output)".to_string();
                        }

                        let exit_code = output.status.code().unwrap_or(-1);
                        if exit_code != 0 {
                            if let Some(file) = &script_file {
                                out.push_str(&file.failure_note());
                            }
                        }
                        ToolResult {
                            output: format!("Exit code: {}\n{}", exit_code, out),
                            is_error: exit_code != 0,
                        }
                    }
                    Err(e) => ToolResult {
                        output: format!("Failed to execute command: {}", e),
                        is_error: true,
                    },
                }
            })
        }),
    }
}

/// A script file for a command too long to pass through `sh -c`. Deleted on drop.
struct TempShellScript {
    path: PathBuf,
    bytes: usize,
    /// Lines of Locus helper functions that precede the model's command.
    prefix_lines: usize,
}

impl TempShellScript {
    fn write(script: &str, prefix_lines: usize) -> Result<Self, String> {
        Self::write_in(
            &std::env::temp_dir().join("locus-shell"),
            script,
            prefix_lines,
        )
    }

    /// The error is what the model reads: the command did not run, and why.
    fn write_in(dir: &Path, script: &str, prefix_lines: usize) -> Result<Self, String> {
        let path = dir.join(format!("locus-bash-{}.sh", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir)
            .and_then(|_| std::fs::write(&path, script))
            .map_err(|error| {
                format!(
                    "The command was not run. Its script is {} bytes (the command plus Locus's own \
                     shell helper functions), and Git for Windows' `sh -c` silently cuts scripts \
                     longer than {} bytes, so Locus tried to run it from a temporary script file. \
                     Writing {} failed: {}. Run a shorter command, or save the script with the \
                     write tool and run that file.",
                    script.len(),
                    WINDOWS_SH_C_ARGUMENT_LIMIT_BYTES,
                    path.display(),
                    error
                )
            })?;
        Ok(Self {
            path,
            bytes: script.len(),
            prefix_lines,
        })
    }

    /// Forward slashes: `sh` takes them on Windows.
    fn shell_path(&self) -> String {
        self.path.display().to_string().replace('\\', "/")
    }

    /// `sh` names the script file in its own messages (`<file>: line 7: ...`).
    /// Show it as `sh`, as for an inline command, so no temporary path leaks.
    fn mask_path(&self, output: &str) -> String {
        output
            .replace(&self.shell_path(), "sh")
            .replace(&self.path.display().to_string(), "sh")
    }

    /// Appended to a failed command's output, so the model can read `sh` line
    /// numbers and knows why the command looked different to the shell.
    fn failure_note(&self) -> String {
        format!(
            "\n\n(Locus note: this command's script is {} bytes, more than Git for Windows' \
             `sh -c` passes through, so it ran from a temporary script file that is now \
             deleted. Line numbers in `sh` messages count from the start of that script, \
             which begins with {} lines of Locus shell helper functions before your command.)",
            self.bytes, self.prefix_lines
        )
    }
}

impl Drop for TempShellScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Builds `sh` for `script`: `sh -c <script>`, or on Windows, when the script
/// would exceed what Git for Windows passes through (see
/// `WINDOWS_SH_MAX_INLINE_SCRIPT_BYTES`), `sh <temporary script file>`. The
/// file keeps stdin free for the command, unlike feeding the script through it.
/// `prefix_lines` is the number of helper-function lines before the command.
/// The error is a message for the model.
fn sh_script_command(
    script: String,
    prefix_lines: usize,
) -> Result<(tokio::process::Command, Option<TempShellScript>), String> {
    let mut c = async_command("sh");
    if cfg!(target_os = "windows") && script.len() > WINDOWS_SH_MAX_INLINE_SCRIPT_BYTES {
        let file = TempShellScript::write(&script, prefix_lines)?;
        c.arg(file.shell_path());
        Ok((c, Some(file)))
    } else {
        c.arg("-c").arg(script);
        Ok((c, None))
    }
}

pub(super) struct CapturedCommandOutput {
    pub(super) status: std::process::ExitStatus,
    pub(super) bytes: Vec<u8>,
}

async fn forward_captured_pipe<R>(mut pipe: R, sender: tokio::sync::mpsc::Sender<Vec<u8>>)
where
    R: AsyncRead + Unpin,
{
    let mut buffer = vec![0u8; 8_192];
    loop {
        match pipe.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                if sender.send(buffer[..read].to_vec()).await.is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

pub(super) async fn run_captured_command_with_input(
    command: tokio::process::Command,
    input: Option<Vec<u8>>,
    output_reporter: Option<crate::async_tasks::TaskOutputReporter>,
    process_owner: ProcessOwner,
    output_path: Option<std::path::PathBuf>,
) -> std::io::Result<CapturedCommandOutput> {
    let mut log = output_path
        .as_ref()
        .map(std::fs::File::create)
        .transpose()?;
    let mut child = spawn_managed(command, process_owner)?;
    if let Some(input) = input {
        let Some(mut stdin) = child.take_stdin() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "child stdin is unavailable",
            ));
        };
        tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        });
    }
    let stdout = child.take_stdout();
    let stderr = child.take_stderr();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(32);
    if let Some(stdout) = stdout {
        tokio::spawn(forward_captured_pipe(stdout, sender.clone()));
    }
    if let Some(stderr) = stderr {
        tokio::spawn(forward_captured_pipe(stderr, sender.clone()));
    }
    drop(sender);

    let mut wait = Box::pin(child.wait());
    let mut status = None;
    let mut pipes_open = true;
    let mut bytes = Vec::new();
    let mut truncated = false;
    while status.is_none() || pipes_open {
        tokio::select! {
            result = &mut wait, if status.is_none() => {
                status = Some(result?);
            }
            chunk = receiver.recv(), if pipes_open => {
                match chunk {
                    Some(chunk) => {
                        if let Some(log) = log.as_mut() {
                            std::io::Write::write_all(log, &chunk)?;
                        }
                        if let Some(report) = output_reporter.as_ref() {
                            report(decode_console_bytes(&chunk));
                        }
                        bytes.extend_from_slice(&chunk);
                        if log.is_some() && bytes.len() > 50_000 {
                            truncated = true;
                            let tail_start = bytes.len() - 25_000;
                            bytes.drain(25_000..tail_start);
                        }
                    }
                    None => pipes_open = false,
                }
            }
        }
    }

    if let Some(log) = log.as_mut() {
        std::io::Write::flush(log)?;
    }
    if truncated {
        bytes.splice(
            25_000..25_000,
            b"\n[output omitted; see the full task log]\n"
                .iter()
                .copied(),
        );
    }
    Ok(CapturedCommandOutput {
        status: status.expect("child wait completed"),
        bytes,
    })
}

fn collect_shell_env(
    python: Option<&crate::python_runtime::ResolvedPythonRuntime>,
    pwsh: Option<&Path>,
) -> Vec<(String, OsString)> {
    let mut envs: Vec<(String, OsString)> = Vec::new();

    // Fill in system (registry) variables missing from the process snapshot,
    // e.g. JAVA_HOME registered by a tool installed after Locus started.
    // Gap-fill only: session/launcher values are never overridden, and the
    // Locus-managed keys below win because later env() calls take precedence.
    #[cfg(target_os = "windows")]
    for (key, value) in crate::process_util::read_registry_env_entries() {
        if std::env::var_os(&key).is_none() {
            envs.push((key, value.into()));
        }
    }

    envs.push(("PYTHONIOENCODING".to_string(), OsString::from("utf-8")));
    envs.push(("PYTHONUTF8".to_string(), OsString::from("1")));
    for (key, value) in crate::python_runtime::locus_sdk_invocation_env() {
        envs.push((key, OsString::from(value)));
    }
    // Non-interactive agent session: no pagers, no ANSI color noise.
    envs.push(("PAGER".to_string(), OsString::from("cat")));
    envs.push(("GIT_PAGER".to_string(), OsString::from("cat")));
    envs.push(("GH_PAGER".to_string(), OsString::from("cat")));
    envs.push(("NO_COLOR".to_string(), OsString::from("1")));
    // The managed runtime's PYTHONHOME/PYTHONPATH/PIP_* ride inside the
    // python()/pip() function prefix and the PATH shims (per invocation), NOT
    // here: a global export leaks into every child Python (uvx, venv, conda)
    // and crashes it on startup with a foreign stdlib location.
    if let Some(python) = python {
        envs.push((
            "LOCUS_PYTHON".to_string(),
            python.path.clone().into_os_string(),
        ));
    }
    if let Some(pwsh) = pwsh {
        envs.push((
            "LOCUS_PWSH".to_string(),
            pwsh.to_path_buf().into_os_string(),
        ));
    }

    #[cfg(target_os = "windows")]
    {
        envs.push(("GIT_CONFIG_COUNT".to_string(), OsString::from("1")));
        envs.push((
            "GIT_CONFIG_KEY_0".to_string(),
            OsString::from("core.quotePath"),
        ));
        envs.push(("GIT_CONFIG_VALUE_0".to_string(), OsString::from("false")));
    }

    // Merge in registry PATH entries first (appended), then prepend the
    // Locus-managed runtimes so they take precedence over machine installs.
    let mut path = crate::process_util::augment_path_with_registry_paths(std::env::var_os("PATH"))
        .or_else(|| std::env::var_os("PATH"));
    path = augment_path_with_git(path.clone()).or(path);
    path = augment_path_with_github_cli(path.clone()).or(path);
    if let Some(python) = python {
        path = crate::python_runtime::prepend_python_to_path(path, python);
    }
    #[cfg(target_os = "windows")]
    if let Some(pwsh_path) = pwsh {
        path = prepend_pwsh_directory_to_path(path, pwsh_path);
    }
    if let Some(path) = path {
        envs.push(("PATH".to_string(), path));
    }

    envs
}

async fn run_interactive_command(
    raw_command: &str,
    sh_command: &str,
    workdir: &str,
    envs: &[(String, OsString)],
    timeout_ms: Option<u64>,
    process_owner: ProcessOwner,
) -> ToolResult {
    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let temp_dir = std::env::temp_dir();
    let marker_path = temp_dir.join(format!("locus-interactive-{}.exit", run_id));

    let use_cmd_script = cfg!(target_os = "windows") && detect_shell() == ShellKind::Cmd;
    let (script_path, script_content) = if use_cmd_script {
        (
            temp_dir.join(format!("locus-interactive-{}.cmd", run_id)),
            build_interactive_cmd_script(raw_command, workdir, &marker_path),
        )
    } else {
        // On Windows the terminal inherits our env through the launcher, and
        // MSYS converts the Windows-format PATH to POSIX form on shell
        // startup; exporting the Windows-format values inside the script
        // would clobber that conversion and break all command lookup (127).
        // macOS/Linux terminal apps do not inherit our env, so the script
        // must export it there.
        let script_envs: &[(String, OsString)] = if cfg!(target_os = "windows") {
            &[]
        } else {
            envs
        };
        // Runs before the user's command and never affects its exit status;
        // only conhost needs it, other platforms handle ANSI natively.
        let sh_command_with_vt;
        let sh_command = if cfg!(target_os = "windows") {
            sh_command_with_vt = format!("{}\n{}", vt_enable_sh_line(), sh_command);
            sh_command_with_vt.as_str()
        } else {
            sh_command
        };
        (
            temp_dir.join(format!("locus-interactive-{}.sh", run_id)),
            build_interactive_sh_script(sh_command, workdir, script_envs, &marker_path),
        )
    };
    #[cfg(target_os = "macos")]
    let script_path = script_path.with_extension("command");
    if let Err(error) = write_interactive_script(&script_path, &script_content) {
        return ToolResult {
            output: format!(
                "Failed to prepare the interactive command script: {}",
                error
            ),
            is_error: true,
        };
    }
    let mut temp_files = InteractiveTempFiles(vec![script_path.clone(), marker_path.clone()]);
    let (child, launcher_path) = match spawn_interactive_terminal(
        &script_path,
        use_cmd_script,
        workdir,
        envs,
        &temp_dir,
        &run_id,
        process_owner,
    )
    .await
    {
        Ok(spawned) => spawned,
        Err(message) => {
            return ToolResult {
                output: message,
                is_error: true,
            };
        }
    };
    if let Some(path) = launcher_path {
        temp_files.0.push(path);
    }

    wait_for_interactive_exit(&marker_path, timeout_ms, child, raw_command).await
}

fn write_interactive_script(path: &Path, script: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Terminal.app launches .command files directly. Only the current
        // user should be able to read the exported command environment.
        options.mode(if cfg!(target_os = "macos") { 0o700 } else { 0o600 });
    }
    let mut file = options.open(path)?;
    if let Err(error) = file.write_all(script.as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

struct InteractiveTempFiles(Vec<PathBuf>);

impl Drop for InteractiveTempFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn wait_for_interactive_exit(
    marker_path: &Path,
    timeout_ms: Option<u64>,
    mut child: Option<ManagedChild>,
    command: &str,
) -> ToolResult {
    let started = std::time::Instant::now();
    let mut terminal_gone_at: Option<std::time::Instant> = None;
    loop {
        if let Some(exit_code) = read_interactive_exit_code(marker_path) {
            let mut output = format!(
                "Interactive command finished with exit code {}.\nOutput was shown only in the terminal window and was not captured; verify the outcome with a non-interactive follow-up command if needed.",
                exit_code
            );
            if exit_code != 0 {
                output.push('\n');
                output.push_str(interactive_failure_hint(exit_code));
            }
            return ToolResult {
                output,
                is_error: exit_code != 0,
            };
        }

        if let Some(ref mut child) = child {
            if matches!(child.try_wait(), Ok(Some(_))) && terminal_gone_at.is_none() {
                terminal_gone_at = Some(std::time::Instant::now());
            }
        }
        // On a normal finish the marker is written before the window closes,
        // so give it a grace period after the terminal process ends.
        if let Some(gone_at) = terminal_gone_at {
            if gone_at.elapsed() >= std::time::Duration::from_millis(1_000) {
                return ToolResult {
                    output: "The interactive terminal window was closed before the command finished; no exit status was recorded.".to_string(),
                    is_error: true,
                };
            }
        }

        if timeout_ms.is_some_and(|timeout_ms| {
            started.elapsed() >= std::time::Duration::from_millis(timeout_ms)
        }) {
            if let Some(mut child) = child.take() {
                let _ = child.terminate_tree();
            }
            return ToolResult {
                output: format!(
                    "Interactive command timed out after {}ms: {}\nThe terminal window may still be open; the user should close it manually.",
                    timeout_ms.unwrap_or_default(), command
                ),
                is_error: true,
            };
        }

        tokio::time::sleep(std::time::Duration::from_millis(
            INTERACTIVE_POLL_INTERVAL_MS,
        ))
        .await;
    }
}

// The terminal's output cannot be captured without a PTY, so on failure the
// model needs a path to the error text: reproducing the failure in capture
// mode. Startup errors fail identically in both modes.
fn interactive_failure_hint(exit_code: i32) -> &'static str {
    match exit_code {
        127 => "Exit code 127 means a program in the command was not found on PATH (or the working directory could not be entered) before any interaction happened. Rerun the same command with interactive=false to capture the exact error output, fix the command, then retry interactively.",
        126 => "Exit code 126 means a program in the command was found but could not be executed. Rerun the same command with interactive=false to capture the exact error output.",
        _ => "If the failure happened before any user input was needed (e.g. a startup error), rerun the same command with interactive=false to capture its error output, fix it, and retry interactively.",
    }
}

fn read_interactive_exit_code(marker_path: &Path) -> Option<i32> {
    let content = std::fs::read_to_string(marker_path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        // The marker exists but the status has not been flushed yet.
        return None;
    }
    Some(trimmed.parse::<i32>().unwrap_or(-1))
}

#[cfg(target_os = "windows")]
async fn spawn_interactive_terminal(
    script_path: &Path,
    use_cmd_script: bool,
    workdir: &str,
    envs: &[(String, OsString)],
    temp_dir: &Path,
    run_id: &str,
    process_owner: ProcessOwner,
) -> Result<(Option<ManagedChild>, Option<PathBuf>), String> {
    // `start` treats its first quoted argument as the window title, so the
    // program path can be quoted safely. Routing `start` through a launcher
    // script avoids the quoting pitfalls of passing it via `cmd /C` arguments.
    let launch_line = if use_cmd_script {
        format!(
            "@start \"Locus Interactive\" /WAIT cmd /C \"{}\"\r\n",
            script_path.display()
        )
    } else {
        let sh_path = find_sh_for_interactive(envs).ok_or_else(|| {
            "Failed to locate sh (Git Bash) for the interactive terminal.".to_string()
        })?;
        format!(
            "@start \"Locus Interactive\" /WAIT \"{}\" \"{}\"\r\n",
            sh_path.display(),
            script_path.display()
        )
    };
    let launcher_path = temp_dir.join(format!("locus-interactive-{}-launch.cmd", run_id));
    if let Err(error) = std::fs::write(&launcher_path, launch_line) {
        return Err(format!(
            "Failed to prepare the interactive terminal launcher: {}",
            error
        ));
    }

    let mut cmd = async_command("cmd");
    cmd.arg("/C").arg(&launcher_path);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.current_dir(workdir);
    // The launcher lives for as long as the terminal window; killing it on
    // cancellation stops the wait without leaving the helper process behind.
    match spawn_managed(cmd, process_owner) {
        Ok(child) => Ok((Some(child), Some(launcher_path))),
        Err(error) => {
            let _ = std::fs::remove_file(&launcher_path);
            Err(format!(
                "Failed to open the interactive terminal: {}",
                error
            ))
        }
    }
}

#[cfg(target_os = "macos")]
async fn spawn_interactive_terminal(
    script_path: &Path,
    _use_cmd_script: bool,
    _workdir: &str,
    _envs: &[(String, OsString)],
    _temp_dir: &Path,
    _run_id: &str,
    _process_owner: ProcessOwner,
) -> Result<(Option<ManagedChild>, Option<PathBuf>), String> {
    // Pass the path to Launch Services verbatim. This handles quoted paths
    // and requires no permission to automate Terminal using Apple Events.
    let output = async_command("/usr/bin/open")
        .args(["-a", "Terminal"])
        .arg(script_path)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("Failed to open Terminal: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Failed to open Terminal: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    // open exits once Terminal starts. The script writes the exit marker.
    Ok((None, None))
}

#[cfg(target_os = "linux")]
async fn spawn_interactive_terminal(
    script_path: &Path,
    _use_cmd_script: bool,
    _workdir: &str,
    _envs: &[(String, OsString)],
    _temp_dir: &Path,
    _run_id: &str,
    _process_owner: ProcessOwner,
) -> Result<(Option<ManagedChild>, Option<PathBuf>), String> {
    let script = script_path.display().to_string();
    let attempts: [(&str, &[&str]); 4] = [
        ("x-terminal-emulator", &["-e", "sh"]),
        ("gnome-terminal", &["--", "sh"]),
        ("konsole", &["-e", "sh"]),
        ("xterm", &["-e", "sh"]),
    ];
    for (program, args) in attempts {
        let mut cmd = async_command(program);
        cmd.args(args).arg(&script);
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if cmd.spawn().is_ok() {
            // Terminal emulators may daemonize immediately; completion is
            // tracked through the exit marker instead of the child process.
            return Ok((None, None));
        }
    }
    Err(
        "No terminal emulator found for the interactive command (tried x-terminal-emulator, gnome-terminal, konsole, xterm)."
            .to_string(),
    )
}

#[cfg(target_os = "windows")]
fn find_sh_for_interactive(envs: &[(String, OsString)]) -> Option<PathBuf> {
    let path_var = envs
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var_os("PATH"))?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("sh.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

// Classic conhost windows (opened via `start`) do not process ANSI escapes
// by default, so TUI prompts re-render as appended duplicates instead of
// redrawing in place. VT processing is a property of the console screen
// buffer: enabling it once before the user's command makes every later write
// in that window render correctly. The PowerShell snippet is passed as
// -EncodedCommand (base64 of UTF-16LE) to stay immune to sh/cmd quoting.
fn vt_enable_encoded_command() -> &'static str {
    static ENCODED: OnceLock<String> = OnceLock::new();
    ENCODED.get_or_init(|| {
        use base64::Engine;
        const SOURCE: &str = concat!(
            "try{$sig='[DllImport(\"kernel32.dll\")]public static extern IntPtr GetStdHandle(int n);",
            "[DllImport(\"kernel32.dll\")]public static extern bool GetConsoleMode(IntPtr h,out uint m);",
            "[DllImport(\"kernel32.dll\")]public static extern bool SetConsoleMode(IntPtr h,uint m);';",
            "$k=Add-Type -MemberDefinition $sig -Name Vt -Namespace LocusConsole -PassThru;",
            "foreach($n in @(-11,-12)){$h=$k::GetStdHandle($n);$m=0;",
            "if($k::GetConsoleMode($h,[ref]$m)){[void]$k::SetConsoleMode($h,$m -bor 4)}}}catch{}",
        );
        let utf16: Vec<u8> = SOURCE
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        base64::engine::general_purpose::STANDARD.encode(utf16)
    })
}

fn vt_enable_sh_line() -> String {
    format!(
        "powershell.exe -NoProfile -NonInteractive -EncodedCommand {} >/dev/null 2>&1 || true",
        vt_enable_encoded_command()
    )
}

fn sh_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn sh_pwsh_function_prefix(pwsh_path: &Path) -> String {
    let executable = sh_single_quote(&pwsh_path.display().to_string().replace('\\', "/"));
    format!("pwsh() {{ {executable} \"$@\"; }}\n")
}

fn build_interactive_sh_script(
    command: &str,
    workdir: &str,
    envs: &[(String, OsString)],
    marker_path: &Path,
) -> String {
    let marker = sh_single_quote(&marker_path.display().to_string());
    let mut script = String::from("#!/bin/sh\n");
    for (key, value) in envs {
        script.push_str("export ");
        script.push_str(key);
        script.push('=');
        script.push_str(&sh_single_quote(&value.to_string_lossy()));
        script.push('\n');
    }
    script.push_str(&format!(
        "cd {} || {{ echo \"[Locus] Failed to enter the working directory.\"; echo 127 > {}; read __locus_unused; exit 127; }}\n",
        sh_single_quote(workdir),
        marker
    ));
    script.push_str(command);
    script.push('\n');
    script.push_str("__locus_status=$?\n");
    script.push_str(&format!("echo \"$__locus_status\" > {}\n", marker));
    script.push_str("echo\n");
    script.push_str(
        "echo \"[Locus] Command finished with exit code $__locus_status. You can close this window and return to Locus.\"\n",
    );
    script.push_str("read __locus_unused\n");
    script.push_str("exit \"$__locus_status\"\n");
    script
}

fn build_interactive_cmd_script(command: &str, workdir: &str, marker_path: &Path) -> String {
    let marker = marker_path.display();
    format!(
        concat!(
            "@echo off\r\n",
            "chcp 65001 >nul\r\n",
            "powershell.exe -NoProfile -NonInteractive -EncodedCommand {vt} >nul 2>&1\r\n",
            "cd /d \"{workdir}\"\r\n",
            "if errorlevel 1 (\r\n",
            "  echo [Locus] Failed to enter the working directory.\r\n",
            "  >\"{marker}\" echo 127\r\n",
            "  pause >nul\r\n",
            "  exit /b 127\r\n",
            ")\r\n",
            "{command}\r\n",
            "set \"__LOCUS_STATUS=%ERRORLEVEL%\"\r\n",
            ">\"{marker}\" echo %__LOCUS_STATUS%\r\n",
            "echo.\r\n",
            "echo [Locus] Command finished with exit code %__LOCUS_STATUS%. You can close this window and return to Locus.\r\n",
            "pause >nul\r\n",
            "exit /b %__LOCUS_STATUS%\r\n",
        ),
        workdir = workdir,
        marker = marker,
        command = command,
        vt = vt_enable_encoded_command(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn workspace_path_regression_bash_runs_in_relative_workdir() {
        let root = tempfile::tempdir().unwrap();
        let nested = root.path().join("nested folder");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(root.path().join("marker.txt"), "root_marker").unwrap();
        std::fs::write(nested.join("marker.txt"), "nested_marker").unwrap();
        let command = match detect_shell() {
            ShellKind::Sh => "cat marker.txt",
            ShellKind::Cmd => "type marker.txt",
        };
        for (workdir, marker) in [(".", "root_marker"), ("nested folder", "nested_marker")] {
            let result = (bash().execute)(serde_json::json!({
                "workdir":workdir, "command":command, "readonly":true, "timeout":10000
            }), crate::tool::ToolExecutionContext {
                working_dir: Some(root.path().to_string_lossy().into_owned()),
                ..Default::default()
            }).await;
            assert!(!result.is_error, "{}", result.output);
            assert!(result.output.contains(marker), "{}", result.output);
        }
    }

    #[tokio::test]
    async fn long_bash_command_is_not_truncated() {
        if detect_shell() != ShellKind::Sh {
            return;
        }
        // About 28 KB: far beyond the 8186 bytes Git for Windows' sh passes via `-c`.
        let mut command = String::from("cat <<'EOF' | tail -n 1\n");
        for line in 0..400 {
            command.push_str(&format!("LINE_{line:04} {}\n", "x".repeat(60)));
        }
        command.push_str("EOF\necho TAIL_OK\nexit 3\n");
        let root = tempfile::tempdir().unwrap();
        let result = (bash().execute)(serde_json::json!({
            "workdir": ".", "command": command, "readonly": true, "timeout": 20000
        }), crate::tool::ToolExecutionContext {
            working_dir: Some(root.path().to_string_lossy().into_owned()),
            ..Default::default()
        }).await;
        assert!(result.output.contains("LINE_0399"), "{}", result.output);
        assert!(result.output.contains("TAIL_OK"), "{}", result.output);
        assert!(result.output.starts_with("Exit code: 3"), "{}", result.output);
    }

    #[tokio::test]
    async fn failed_long_bash_command_explains_the_script_file() {
        if detect_shell() != ShellKind::Sh {
            return;
        }
        let command = format!(
            "# {}\nlocus_no_such_command_xyz\n",
            "x".repeat(WINDOWS_SH_MAX_INLINE_SCRIPT_BYTES)
        );
        let root = tempfile::tempdir().unwrap();
        let result = (bash().execute)(serde_json::json!({
            "workdir": ".", "command": command, "readonly": true, "timeout": 20000
        }), crate::tool::ToolExecutionContext {
            working_dir: Some(root.path().to_string_lossy().into_owned()),
            ..Default::default()
        }).await;
        assert!(result.is_error, "{}", result.output);
        assert!(result.output.contains("locus_no_such_command_xyz"), "{}", result.output);
        assert!(!result.output.contains("locus-bash-"), "{}", result.output);
        // Only Windows runs a long script from a file, and only then is there a note.
        assert_eq!(
            result.output.contains("Locus note"),
            cfg!(target_os = "windows"),
            "{}",
            result.output
        );
    }

    #[test]
    fn sh_script_command_uses_a_file_only_for_long_windows_scripts() {
        let (_, short) = sh_script_command("echo hi".to_string(), 5).unwrap();
        assert!(short.is_none());
        let long = format!(
            "echo hi\n# {}\n",
            "x".repeat(WINDOWS_SH_MAX_INLINE_SCRIPT_BYTES)
        );
        let (_, file) = sh_script_command(long.clone(), 5).unwrap();
        if cfg!(target_os = "windows") {
            let file = file.expect("a long script runs from a file");
            let path = file.path.clone();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), long);
            drop(file);
            assert!(!path.exists(), "the script file is deleted on drop");
        } else {
            assert!(file.is_none());
        }
    }

    #[test]
    fn script_file_output_hides_the_temp_path_and_is_explained() {
        let dir = tempfile::tempdir().unwrap();
        let file = TempShellScript::write_in(dir.path(), "echo hi\n", 5).unwrap();
        let raw = format!(
            "{}: line 7: oops: command not found\nalso {}",
            file.shell_path(),
            file.path.display()
        );
        let masked = file.mask_path(&raw);
        assert!(masked.starts_with("sh: line 7: oops"), "{masked}");
        assert!(!masked.contains("locus-bash-"), "{masked}");
        let note = file.failure_note();
        assert!(note.contains("8 bytes"), "{note}");
        assert!(note.contains("5 lines"), "{note}");
    }

    #[test]
    fn script_file_write_failure_tells_the_model_what_happened() {
        let dir = tempfile::tempdir().unwrap();
        // A regular file where the directory should be: create_dir_all fails.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "").unwrap();
        let error = match TempShellScript::write_in(&blocker.join("sub"), "echo hi\n", 5) {
            Ok(_) => panic!("writing under a regular file must fail"),
            Err(message) => message,
        };
        assert!(error.starts_with("The command was not run."), "{error}");
        assert!(error.contains("8186"), "{error}");
        assert!(error.contains("write tool"), "{error}");
    }

    #[test]
    fn powershell_runtime_prompt_prefers_detected_pwsh() {
        let prompt = render_powershell_runtime_env_prompt(Some(Path::new(
            "C:\\Program Files\\PowerShell\\7\\pwsh.exe",
        )));
        assert!(prompt.contains("`pwsh` is available on the bash `PATH`"));
        assert!(prompt.contains("Invoke it directly as `pwsh`"));
        assert!(prompt.contains("C:/Program Files/PowerShell/7/pwsh.exe"));
        assert!(prompt.contains("Use `pwsh` for PowerShell scripts and UTF-8 text"));
    }

    #[test]
    fn powershell_runtime_prompt_explains_windows_powershell_fallback() {
        let prompt = render_powershell_runtime_env_prompt(None);
        assert!(prompt.contains("`pwsh` is unavailable"));
        assert!(prompt.contains("`-Encoding UTF8`"));
        assert!(prompt.contains("UTF-8 BOM"));
    }

    #[test]
    fn sh_pwsh_prefix_defines_direct_command_for_paths_with_spaces() {
        let prefix =
            sh_pwsh_function_prefix(Path::new("C:\\Program Files\\PowerShell\\7\\pwsh.exe"));
        assert_eq!(
            prefix,
            "pwsh() { 'C:/Program Files/PowerShell/7/pwsh.exe' \"$@\"; }\n"
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn find_pwsh_in_path_returns_the_resolved_executable() {
        let temp = tempfile::tempdir().expect("temp dir");
        let executable = temp.path().join("pwsh.exe");
        std::fs::write(&executable, b"test").expect("write fake pwsh");
        let path = std::env::join_paths([temp.path()]).expect("join PATH");

        let resolved = find_pwsh_in_path(Some(path.as_os_str())).expect("find pwsh");
        assert_eq!(
            resolved,
            dunce::canonicalize(executable).expect("canonical pwsh path")
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn prepend_pwsh_directory_to_path_makes_it_the_first_entry() {
        let existing = std::env::join_paths([
            Path::new("C:\\Windows\\System32"),
            Path::new("C:\\Program Files\\PowerShell\\7"),
            Path::new("C:\\Tools"),
        ])
        .expect("join existing PATH");
        let updated = prepend_pwsh_directory_to_path(
            Some(existing),
            Path::new("C:\\Program Files\\PowerShell\\7\\pwsh.exe"),
        )
        .expect("updated PATH");
        let entries: Vec<PathBuf> = std::env::split_paths(&updated).collect();

        assert_eq!(
            entries.first(),
            Some(&PathBuf::from("C:\\Program Files\\PowerShell\\7"))
        );
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry
                    .to_string_lossy()
                    .eq_ignore_ascii_case("C:\\Program Files\\PowerShell\\7"))
                .count(),
            1
        );
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn collect_shell_env_exposes_locus_pwsh_and_prioritizes_its_directory() {
        let pwsh = Path::new("C:\\Program Files\\PowerShell\\7\\pwsh.exe");
        let envs = collect_shell_env(None, Some(pwsh));
        let locus_pwsh = envs
            .iter()
            .find(|(key, _)| key == "LOCUS_PWSH")
            .map(|(_, value)| value);
        let path = envs
            .iter()
            .find(|(key, _)| key == "PATH")
            .map(|(_, value)| value)
            .expect("bash PATH");
        let path_entries: Vec<PathBuf> = std::env::split_paths(path).collect();

        assert_eq!(
            locus_pwsh,
            Some(&OsString::from(
                "C:\\Program Files\\PowerShell\\7\\pwsh.exe"
            ))
        );
        assert_eq!(
            path_entries.first(),
            Some(&PathBuf::from("C:\\Program Files\\PowerShell\\7"))
        );
    }

    #[test]
    fn sh_single_quote_escapes_embedded_quotes() {
        assert_eq!(sh_single_quote("plain"), "'plain'");
        assert_eq!(sh_single_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn decode_console_bytes_passes_utf8_through() {
        assert_eq!(decode_console_bytes("中文 ok".as_bytes()), "中文 ok");
    }

    #[test]
    fn decode_console_bytes_keeps_mostly_utf8_streams_lossy() {
        // A UTF-8 stream with one stray invalid byte must not be
        // reinterpreted as ANSI text wholesale.
        let mut bytes = "long valid utf-8 text with 中文 and more text"
            .as_bytes()
            .to_vec();
        bytes.push(0xFF);
        let decoded = decode_console_bytes(&bytes);
        assert!(decoded.contains("long valid utf-8 text"));
        assert!(decoded.contains('中'));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn decode_console_bytes_recovers_ansi_codepage_text() {
        use windows::Win32::Globalization::GetACP;
        // "无法将" in GBK — the classic garbled PowerShell 5.1 error prefix.
        let gbk: &[u8] = &[0xCE, 0xDE, 0xB7, 0xA8, 0xBD, 0xAB];
        let decoded = decode_console_bytes(gbk);
        if unsafe { GetACP() } == 936 {
            assert_eq!(decoded, "无法将");
        } else {
            // On non-GBK systems the bytes may decode differently or fall
            // back to lossy; the call must simply not panic.
            assert!(!decoded.is_empty());
        }
    }

    #[cfg(unix)]
    #[test]
    fn interactive_script_is_private_and_launchable_by_terminal_on_macos() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("Locus user's script.command");
        write_interactive_script(&script, "#!/bin/sh\nexit 0\n").unwrap();
        let mode = script.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
        if cfg!(target_os = "macos") {
            assert_ne!(mode & 0o100, 0);
        }
        assert!(write_interactive_script(&script, "replacement").is_err());
    }

    #[test]
    fn interactive_sh_script_exports_env_and_records_exit_code() {
        let envs = vec![("PATH".to_string(), OsString::from("/usr/bin"))];
        let script = build_interactive_sh_script(
            "gh auth login",
            "/work dir",
            &envs,
            Path::new("/tmp/marker.exit"),
        );
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("export PATH='/usr/bin'\n"));
        assert!(script.contains("cd '/work dir' ||"));
        assert!(script.contains("gh auth login\n"));
        assert!(script.contains("echo \"$__locus_status\" > '/tmp/marker.exit'\n"));
        assert!(script.contains("read __locus_unused\n"));
    }

    #[test]
    fn interactive_failure_hint_points_to_capture_mode() {
        assert!(interactive_failure_hint(127).contains("interactive=false"));
        assert!(interactive_failure_hint(126).contains("interactive=false"));
        assert!(interactive_failure_hint(1).contains("interactive=false"));
    }

    #[test]
    fn interactive_cmd_script_redirects_before_echoing_status() {
        let script = build_interactive_cmd_script(
            "gh auth login",
            "C:\\work",
            Path::new("C:\\temp\\marker.exit"),
        );
        assert!(script.contains("cd /d \"C:\\work\"\r\n"));
        assert!(script.contains("gh auth login\r\n"));
        // The redirection must come first: a digit at the end of the echoed
        // text would otherwise be parsed as a file-descriptor redirection.
        assert!(script.contains(">\"C:\\temp\\marker.exit\" echo %__LOCUS_STATUS%\r\n"));
        assert!(script.contains("pause >nul\r\n"));
        assert!(script.contains("-EncodedCommand"));
    }

    #[test]
    fn vt_enable_line_is_quoting_safe_and_never_fails() {
        let line = vt_enable_sh_line();
        assert!(line.contains("-EncodedCommand"));
        assert!(line.ends_with("|| true"));
        // base64 payload must not need any shell quoting
        let encoded = vt_enable_encoded_command();
        assert!(!encoded.is_empty());
        assert!(encoded
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/' || c == '='));
    }

    #[tokio::test]
    async fn bash_stops_waiting_when_the_execution_context_is_cancelled() {
        let definition = bash();
        let (cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
        let temp = tempfile::tempdir().expect("temp dir");
        let marker = temp.path().join("cancelled-child-survived.txt");
        let command = match detect_shell() {
            ShellKind::Sh => format!(
                "(sleep 1; printf survived > '{}') & wait",
                marker.to_string_lossy().replace('\\', "/").replace('\'', "'\\''")
            ),
            ShellKind::Cmd => format!(
                "powershell.exe -NoProfile -Command \"Start-Sleep -Milliseconds 1000; Set-Content -LiteralPath '{}' -Value survived\"",
                marker.to_string_lossy().replace('\'', "''")
            ),
        };
        let context = crate::tool::ToolExecutionContext {
            working_dir: Some(
                std::env::current_dir()
                    .unwrap()
                    .to_string_lossy()
                    .to_string(),
            ),
            cancel_rx: Some(cancel_rx),
            ..Default::default()
        };
        let execution = (definition.execute)(
            serde_json::json!({
                "command": command,
                "workdir": context.working_dir.clone().unwrap(),
                "timeout": 60_000
            }),
            context,
        );
        tokio::pin!(execution);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        cancel_tx.send_replace(true);

        let result = tokio::time::timeout(std::time::Duration::from_secs(3), execution)
            .await
            .expect("cancelled command should return promptly");
        assert!(result.is_error);
        assert_eq!(result.output, "Command cancelled.");
        tokio::time::sleep(std::time::Duration::from_millis(1_300)).await;
        assert!(
            !marker.exists(),
            "the cancelled shell's descendant process survived and wrote {}",
            marker.display()
        );
    }

    #[tokio::test]
    async fn background_bash_ignores_timeout_and_streams_output() {
        let definition = bash();
        let streamed = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let streamed_output = streamed.clone();
        let reporter: crate::async_tasks::TaskOutputReporter = std::sync::Arc::new(move |chunk| {
            streamed_output
                .lock()
                .expect("lock streamed output")
                .push_str(&chunk);
        });
        let command = match detect_shell() {
            ShellKind::Sh => "printf 'first\\n'; sleep 0.2; printf 'second\\n'",
            ShellKind::Cmd => "echo first & ping -n 2 127.0.0.1 >nul & echo second",
        };
        let context = crate::tool::ToolExecutionContext {
            working_dir: Some(
                std::env::current_dir()
                    .expect("current directory")
                    .to_string_lossy()
                    .to_string(),
            ),
            output: Some(reporter),
            background: true,
            ..Default::default()
        };

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            (definition.execute)(
                serde_json::json!({
                    "command": command,
                    "description": "verify async shell streaming",
                    "workdir": context.working_dir.clone().expect("working directory"),
                    "timeout": 25
                }),
                context,
            ),
        )
        .await
        .expect("background command should complete");

        assert!(!result.is_error, "{}", result.output);
        assert!(result.output.contains("first"));
        assert!(result.output.contains("second"));
        let streamed = streamed.lock().expect("lock streamed output");
        assert!(streamed.contains("first"));
        assert!(streamed.contains("second"));
    }

    #[tokio::test]
    async fn async_capture_persists_untruncated_log_with_bounded_memory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("capture.log");
        let mut command = if cfg!(windows) {
            let mut cmd = async_command("cmd.exe");
            cmd.args([
                "/D",
                "/C",
                "for /L %i in (1,1,12000) do @echo async-capture-line-%i",
            ]);
            cmd
        } else {
            let mut cmd = async_command("sh");
            cmd.args([
                "-c",
                "i=1; while [ $i -le 12000 ]; do echo async-capture-line-$i; i=$((i+1)); done",
            ]);
            cmd
        };
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let captured = super::run_captured_command_with_input(
            command,
            None,
            None,
            ProcessOwner::default(),
            Some(path.clone()),
        )
        .await
        .unwrap();
        assert!(captured.status.success());
        let log = std::fs::read_to_string(path).unwrap();
        assert!(log.contains("async-capture-line-6000"));
        assert_eq!(log.lines().count(), 12000);
        assert!(captured.bytes.len() < 51_000);
        let preview = String::from_utf8_lossy(&captured.bytes);
        assert!(preview.contains("output omitted"));
        assert!(preview.contains("async-capture-line-12000"));
    }
}

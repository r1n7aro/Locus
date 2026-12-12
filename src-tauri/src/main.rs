// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    #[cfg(target_os = "macos")]
    add_macos_tool_paths();
    locus_lib::run()
}

/// Finder starts apps with a minimal PATH. Keep any explicit CLI preferences
/// and make Homebrew and user-installed tools visible before starting threads.
#[cfg(target_os = "macos")]
fn add_macos_tool_paths() {
    use std::{env, path::PathBuf};
    let mut paths: Vec<_> = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect())
        .unwrap_or_default();
    let mut extra = vec![PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")];
    if let Some(home) = dirs::home_dir() {
        extra.extend([home.join(".local/bin"), home.join(".bun/bin"), home.join(".cargo/bin")]);
    }
    for dir in extra {
        if dir.is_dir() && !paths.contains(&dir) {
            paths.push(dir);
        }
    }
    if let Ok(path) = env::join_paths(paths) {
        env::set_var("PATH", path);
    }
}

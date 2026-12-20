//! Editor invocation table for the TUI (architecture §9).
//!
//! `$VISUAL` wins over `$EDITOR`; the first whitespace token is the program
//! and any extra tokens are kept as leading arguments. The program basename
//! selects the line/column syntax; unknown programs receive only the file.
//! Without `$VISUAL`/`$EDITOR` the platform opener is used.

use std::env;
use std::io;
use std::path::Path;
use std::process::{Command as ProcessCommand, ExitStatus, Stdio};

/// Platform family used for the no-editor fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
    Windows,
    Other,
}

/// Platform of the running binary.
pub fn current_platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::MacOs
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else if cfg!(target_os = "linux") {
        Platform::Linux
    } else {
        Platform::Other
    }
}

/// Resolve the editor invocation for `path` from the environment.
///
/// Returns `(program, args)`.
pub fn editor_command(path: &Path, line: Option<u64>, col: Option<u64>) -> (String, Vec<String>) {
    let visual = env::var("VISUAL").ok();
    let editor = env::var("EDITOR").ok();
    editor_command_resolved(
        visual.as_deref(),
        editor.as_deref(),
        current_platform(),
        path,
        line,
        col,
    )
}

/// Pure resolution helper: `$VISUAL`/`$EDITOR` values and platform are explicit.
pub fn editor_command_resolved(
    visual: Option<&str>,
    editor: Option<&str>,
    platform: Platform,
    path: &Path,
    line: Option<u64>,
    col: Option<u64>,
) -> (String, Vec<String>) {
    let spec = [visual, editor]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty());
    match spec {
        Some(spec) => command_from_spec(spec, path, line, col),
        None => fallback_opener(platform, path),
    }
}

/// Build the `(program, args)` pair for an explicit editor spec such as
/// `"code --wait"` or `"/usr/bin/vim"`.
pub fn command_from_spec(
    spec: &str,
    path: &Path,
    line: Option<u64>,
    col: Option<u64>,
) -> (String, Vec<String>) {
    let mut tokens = spec.split_whitespace();
    let program = tokens.next().unwrap_or("").to_string();
    let mut args: Vec<String> = tokens.map(str::to_string).collect();
    let raw_basename = Path::new(&program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program.as_str());
    let basename = raw_basename.to_ascii_lowercase();
    let basename = basename.strip_suffix(".exe").unwrap_or(&basename);
    let file = path.to_string_lossy().into_owned();

    match basename {
        "vim" | "vi" | "nvim" | "nano" | "micro" => {
            if let Some(line) = line {
                args.push(format!("+{line}"));
            }
            args.push(file);
        }
        "emacs" => {
            if let Some(line) = line {
                match col {
                    Some(col) => args.push(format!("+{line}:{col}")),
                    None => args.push(format!("+{line}")),
                }
            }
            args.push(file);
        }
        "hx" | "helix" | "subl" | "zed" | "zeditor" => {
            args.push(position_suffix(file, line, col));
        }
        "code" | "cursor" | "codium" if line.is_some() => {
            args.push("--goto".to_string());
            args.push(position_suffix(file, line, col));
        }
        "code" | "cursor" | "codium" => {
            args.push(file);
        }
        _ => {
            args.push(file);
        }
    }
    (program, args)
}

fn position_suffix(file: String, line: Option<u64>, col: Option<u64>) -> String {
    match (line, col) {
        (Some(line), Some(col)) => format!("{file}:{line}:{col}"),
        (Some(line), None) => format!("{file}:{line}"),
        (None, _) => file,
    }
}

/// Platform opener used when neither `$VISUAL` nor `$EDITOR` is set.
pub fn fallback_opener(platform: Platform, path: &Path) -> (String, Vec<String>) {
    let file = path.to_string_lossy().into_owned();
    match platform {
        Platform::MacOs => ("open".to_string(), vec!["-t".to_string(), file]),
        Platform::Linux => ("xdg-open".to_string(), vec![file]),
        Platform::Windows => (
            "cmd".to_string(),
            vec!["/C".to_string(), "start".to_string(), String::new(), file],
        ),
        Platform::Other => ("xdg-open".to_string(), vec![file]),
    }
}

/// Spawn the editor with inherited stdio and wait for it to exit.
pub fn run_editor(path: &Path, line: Option<u64>, col: Option<u64>) -> io::Result<ExitStatus> {
    let (program, args) = editor_command(path, line, col);
    ProcessCommand::new(&program)
        .args(&args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
}

//! Native file picker helpers (zero extra crates).
//!
//! Uses `kdialog` or `zenity` on Linux/Unix and `System.Windows.Forms` via
//! PowerShell (hidden window, `-STA`) on Windows.
//!
//! The dialog runs on a short-lived helper thread so the emulation worker and
//! egui repaint loop never block while the user browses for a `.bin` file.

use eframe::egui;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver};

#[derive(Clone, Debug, Default)]
pub struct DialogResult {
    pub path: Option<PathBuf>,
    pub error: Option<String>,
}

/// Result of a native picker that may return zero or more paths.
#[derive(Clone, Debug, Default)]
pub struct DialogPathsResult {
    pub paths: Vec<PathBuf>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
enum PickSpec {
    ImageFile,
    SaveImage { suggested_name: String },
    KeymapFile,
    SaveKeymap { suggested_name: String },
    Directory { title: String },
    MultipleFiles,
}

/// Launch a non-blocking native open dialog filtered to `*.json` / `*.toml`.
pub fn pick_keymap_file_async(
    ctx: egui::Context,
    start_dir: Option<PathBuf>,
) -> Receiver<DialogPathsResult> {
    spawn_paths_pick(ctx, start_dir, PickSpec::KeymapFile)
}

/// Launch a non-blocking native save dialog for a custom keymap file.
pub fn pick_save_keymap_async(
    ctx: egui::Context,
    start_dir: Option<PathBuf>,
    suggested_name: impl Into<String>,
) -> Receiver<DialogPathsResult> {
    spawn_paths_pick(
        ctx,
        start_dir,
        PickSpec::SaveKeymap {
            suggested_name: suggested_name.into(),
        },
    )
}

/// Launch a non-blocking native open dialog filtered to `*.img`.
pub fn pick_image_file_async(
    ctx: egui::Context,
    start_dir: Option<PathBuf>,
) -> Receiver<DialogPathsResult> {
    spawn_paths_pick(ctx, start_dir, PickSpec::ImageFile)
}

/// Launch a non-blocking native save dialog with a suggested `.img` name.
pub fn pick_save_image_async(
    ctx: egui::Context,
    start_dir: Option<PathBuf>,
    suggested_name: impl Into<String>,
) -> Receiver<DialogPathsResult> {
    spawn_paths_pick(
        ctx,
        start_dir,
        PickSpec::SaveImage {
            suggested_name: suggested_name.into(),
        },
    )
}

/// Launch a non-blocking native directory picker.
pub fn pick_directory_async(
    ctx: egui::Context,
    start_dir: Option<PathBuf>,
    title: impl Into<String>,
) -> Receiver<DialogPathsResult> {
    spawn_paths_pick(
        ctx,
        start_dir,
        PickSpec::Directory {
            title: title.into(),
        },
    )
}

/// Launch a non-blocking multi-file picker.
pub fn pick_files_async(
    ctx: egui::Context,
    start_dir: Option<PathBuf>,
) -> Receiver<DialogPathsResult> {
    spawn_paths_pick(ctx, start_dir, PickSpec::MultipleFiles)
}

fn spawn_paths_pick(
    ctx: egui::Context,
    start_dir: Option<PathBuf>,
    spec: PickSpec,
) -> Receiver<DialogPathsResult> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = pick_paths_blocking(start_dir.as_deref(), &spec);
        if tx.send(result).is_ok() {
            ctx.request_repaint();
        }
    });
    rx
}

fn pick_paths_blocking(start_dir: Option<&Path>, spec: &PickSpec) -> DialogPathsResult {
    #[cfg(target_os = "windows")]
    {
        return match try_windows_dialog_paths(start_dir, spec) {
            Ok(paths) => DialogPathsResult { paths, error: None },
            Err(err) => DialogPathsResult {
                paths: Vec::new(),
                error: Some(format!("File dialog unavailable ({err})")),
            },
        };
    }
    #[cfg(not(target_os = "windows"))]
    {
        match try_kdialog_paths(start_dir, spec) {
            Ok(paths) => DialogPathsResult { paths, error: None },
            Err(kdialog_err) => match try_zenity_paths(start_dir, spec) {
                Ok(paths) => DialogPathsResult { paths, error: None },
                Err(zenity_err) => DialogPathsResult {
                    paths: Vec::new(),
                    error: Some(format!(
                        "File dialog unavailable (kdialog: {kdialog_err}; zenity: {zenity_err})"
                    )),
                },
            },
        }
    }
}

fn paths_dialog_title(spec: &PickSpec) -> &str {
    match spec {
        PickSpec::ImageFile => "Select FAT32 .img image",
        PickSpec::SaveImage { .. } => "Save FAT32 SD image as",
        PickSpec::KeymapFile => "Load custom keymap (.toml / .json)",
        PickSpec::SaveKeymap { .. } => "Save custom keymap as",
        PickSpec::Directory { title } => title,
        PickSpec::MultipleFiles => "Add files to SD image",
    }
}

#[cfg(not(target_os = "windows"))]
fn start_with_slash(start: &Path) -> String {
    let mut dir = start.to_string_lossy().into_owned();
    if !dir.ends_with('/') {
        dir.push('/');
    }
    dir
}

#[cfg(any(test, not(target_os = "windows")))]
fn sanitize_kdialog_path(path: &Path) -> std::ffi::OsString {
    if let Some(s) = path.to_str()
        && path.is_relative()
        && s.starts_with('-')
    {
        return Path::new(".").join(path).into_os_string();
    }
    path.as_os_str().to_os_string()
}

fn run_command_with_timeout(
    mut cmd: Command,
    timeout: std::time::Duration,
) -> io::Result<std::process::Output> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Instant;

    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr_pipe {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "file dialog timed out",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(std::process::Output {
        status,
        stdout,
        stderr,
    })
}

const DIALOG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

#[cfg(not(target_os = "windows"))]
fn try_kdialog_paths(start_dir: Option<&Path>, spec: &PickSpec) -> Result<Vec<PathBuf>, String> {
    let start = dialog_start(start_dir);
    let mut cmd = Command::new("kdialog");
    cmd.arg("--title").arg(paths_dialog_title(spec));
    match spec {
        PickSpec::ImageFile => {
            cmd.arg("--getopenfilename")
                .arg(sanitize_kdialog_path(&start))
                .arg("*.img|SD card images (*.img)");
        }
        PickSpec::SaveImage { suggested_name } => {
            let mut suggested = start.clone();
            suggested.push(suggested_name);
            cmd.arg("--getsavefilename")
                .arg(sanitize_kdialog_path(&suggested))
                .arg("*.img|SD card images (*.img)");
        }
        PickSpec::KeymapFile => {
            cmd.arg("--getopenfilename")
                .arg(sanitize_kdialog_path(&start))
                .arg("*.toml *.json|Keymap files (*.toml *.json)");
        }
        PickSpec::SaveKeymap { suggested_name } => {
            let mut suggested = start.clone();
            suggested.push(suggested_name);
            cmd.arg("--getsavefilename")
                .arg(sanitize_kdialog_path(&suggested))
                .arg("*.toml *.json|Keymap files (*.toml *.json)");
        }
        PickSpec::Directory { .. } => {
            cmd.arg("--getexistingdirectory")
                .arg(sanitize_kdialog_path(&start));
        }
        PickSpec::MultipleFiles => {
            cmd.arg("--multiple")
                .arg("--separate-output")
                .arg("--getopenfilename")
                .arg(sanitize_kdialog_path(&start))
                .arg("*|All files (*)");
        }
    }
    interpret_paths("kdialog", run_command_with_timeout(cmd, DIALOG_TIMEOUT), b'\n')
}

#[cfg(not(target_os = "windows"))]
fn try_zenity_paths(start_dir: Option<&Path>, spec: &PickSpec) -> Result<Vec<PathBuf>, String> {
    let start = dialog_start(start_dir);
    let mut cmd = Command::new("zenity");
    cmd.arg("--file-selection")
        .arg(format!("--title={}", paths_dialog_title(spec)));
    match spec {
        PickSpec::ImageFile => {
            cmd.arg("--file-filter=SD card images (*.img) | *.img");
            cmd.arg(format!("--filename={}", start_with_slash(&start)));
        }
        PickSpec::SaveImage { suggested_name } => {
            let suggested = start.join(suggested_name);
            cmd.arg("--save")
                .arg("--confirm-overwrite")
                .arg("--file-filter=SD card images (*.img) | *.img");
            cmd.arg(format!("--filename={}", suggested.display()));
        }
        PickSpec::KeymapFile => {
            cmd.arg("--file-filter=Keymap files (*.toml, *.json) | *.toml *.json");
            cmd.arg(format!("--filename={}", start_with_slash(&start)));
        }
        PickSpec::SaveKeymap { suggested_name } => {
            let suggested = start.join(suggested_name);
            cmd.arg("--save")
                .arg("--confirm-overwrite")
                .arg("--file-filter=Keymap files (*.toml, *.json) | *.toml *.json");
            cmd.arg(format!("--filename={}", suggested.display()));
        }
        PickSpec::Directory { .. } => {
            cmd.arg("--directory");
            cmd.arg(format!("--filename={}", start_with_slash(&start)));
        }
        PickSpec::MultipleFiles => {
            cmd.arg("--multiple")
                .arg("--separator=\0")
                .arg("--file-filter=All files | *");
            cmd.arg(format!("--filename={}", start_with_slash(&start)));
        }
    }
    let sep = if matches!(spec, PickSpec::MultipleFiles) {
        b'\0'
    } else {
        b'\n'
    };
    interpret_paths("zenity", run_command_with_timeout(cmd, DIALOG_TIMEOUT), sep)
}

fn bytes_to_path(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(OsString::from_vec(bytes.to_vec()))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn parse_path_bytes(bytes: &[u8], sep: u8) -> Vec<PathBuf> {
    bytes
        .split(|&b| b == sep)
        .filter_map(|part| {
            let part = if sep == b'\n' {
                part.strip_suffix(b"\r").unwrap_or(part)
            } else {
                part
            };
            if part.is_empty() || part.iter().all(|b| b.is_ascii_whitespace()) {
                None
            } else {
                Some(bytes_to_path(part))
            }
        })
        .collect()
}

#[cfg(test)]
fn parse_path_lines(text: &str) -> Vec<PathBuf> {
    parse_path_bytes(text.as_bytes(), b'\n')
}

fn interpret_paths(
    program: &str,
    output: io::Result<std::process::Output>,
    sep: u8,
) -> Result<Vec<PathBuf>, String> {
    let output = output.map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            "not installed".to_string()
        } else {
            e.to_string()
        }
    })?;
    if output.status.success() {
        Ok(parse_path_bytes(&output.stdout, sep))
    } else if output.status.code() == Some(1) {
        // Standard cancel/escape exit code for both kdialog and zenity.
        Ok(Vec::new())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        if msg.is_empty() {
            Err(format!("{program} exited with {}", output.status))
        } else {
            Err(msg.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_path_lines_handles_single_multiple_and_blank_output() {
        assert_eq!(parse_path_lines(""), Vec::<PathBuf>::new());
        assert_eq!(parse_path_lines("  \n\n"), Vec::<PathBuf>::new());
        assert_eq!(
            parse_path_lines("/tmp/one.img\n"),
            vec![PathBuf::from("/tmp/one.img")]
        );
        assert_eq!(
            parse_path_lines("/tmp/a b.bin\n/tmp/c d.bin\n\n"),
            vec![
                PathBuf::from("/tmp/a b.bin"),
                PathBuf::from("/tmp/c d.bin")
            ]
        );
    }

    #[test]
    fn parse_path_bytes_preserves_spaces_newlines_and_dash_guard() {
        assert_eq!(
            parse_path_bytes(b"/tmp/ lead.bin\n/tmp/trail.bin \n", b'\n'),
            vec![
                PathBuf::from("/tmp/ lead.bin"),
                PathBuf::from("/tmp/trail.bin "),
            ]
        );
        assert_eq!(
            parse_path_bytes(b"/tmp/a\nb.bin\0/tmp/c.bin\0", b'\0'),
            vec![PathBuf::from("/tmp/a\nb.bin"), PathBuf::from("/tmp/c.bin")]
        );
        assert_eq!(
            sanitize_kdialog_path(Path::new("-weird.bin")),
            std::ffi::OsString::from("./-weird.bin")
        );
    }
}

/// Launch a non-blocking native open dialog filtered to `*.bin` / `*.img`.
pub fn pick_bin_file_async(
    ctx: egui::Context,
    start_dir: Option<PathBuf>,
) -> Receiver<DialogResult> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = pick_bin_file_blocking(start_dir.as_deref());
        if tx.send(result).is_ok() {
            ctx.request_repaint();
        }
    });
    rx
}

fn pick_bin_file_blocking(start_dir: Option<&Path>) -> DialogResult {
    #[cfg(target_os = "windows")]
    {
        let (path, error) = match try_windows_bin_dialog(start_dir) {
            Ok(path) => (path, None),
            Err(err) => (None, Some(format!("File dialog unavailable ({err})"))),
        };
        return DialogResult { path, error };
    }
    #[cfg(not(target_os = "windows"))]
    {
        let (path, error) = match try_kdialog(start_dir) {
            Ok(path) => (path, None),
            Err(kdialog_err) => match try_zenity(start_dir) {
                Ok(path) => (path, None),
                Err(zenity_err) => (
                    None,
                    Some(format!(
                        "File dialog unavailable (kdialog: {kdialog_err}; zenity: {zenity_err})"
                    )),
                ),
            },
        };
        DialogResult { path, error }
    }
}

fn dialog_start(start_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = start_dir {
        if dir.is_dir() {
            return dir.to_path_buf();
        }
        if let Some(parent) = dir.parent()
            && parent.is_dir()
        {
            return parent.to_path_buf();
        }
    }
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(not(target_os = "windows"))]
fn try_kdialog(start_dir: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let start = dialog_start(start_dir);
    let mut cmd = Command::new("kdialog");
    cmd.arg("--title")
        .arg("Select .bin or .img file")
        .arg("--getopenfilename")
        .arg(sanitize_kdialog_path(&start))
        .arg("*.bin *.img|Binary files (*.bin *.img)");
    interpret_output("kdialog", run_command_with_timeout(cmd, DIALOG_TIMEOUT))
}

#[cfg(not(target_os = "windows"))]
fn try_zenity(start_dir: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let start = dialog_start(start_dir);
    let mut cmd = Command::new("zenity");
    cmd.arg("--file-selection")
        .arg("--title=Select .bin or .img file")
        .arg("--file-filter=Binary files (*.bin *.img) | *.bin *.img");
    let mut dir = start.to_string_lossy().into_owned();
    if !dir.ends_with('/') {
        dir.push('/');
    }
    cmd.arg(format!("--filename={dir}"));
    interpret_output("zenity", run_command_with_timeout(cmd, DIALOG_TIMEOUT))
}

#[cfg(not(target_os = "windows"))]
fn interpret_output(
    program: &str,
    output: io::Result<std::process::Output>,
) -> Result<Option<PathBuf>, String> {
    let output = output.map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            "not installed".to_string()
        } else {
            e.to_string()
        }
    })?;
    if output.status.success() {
        Ok(parse_path_bytes(&output.stdout, b'\n').into_iter().next())
    } else if output.status.code() == Some(1) {
        // Standard cancel/escape exit code for both kdialog and zenity.
        Ok(None)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let msg = stderr.trim();
        if msg.is_empty() {
            Err(format!("{program} exited with {}", output.status))
        } else {
            Err(msg.to_string())
        }
    }
}

#[cfg(target_os = "windows")]
fn windows_dialog_script() -> &'static str {
    r#"
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
Add-Type -AssemblyName System.Windows.Forms
$kind = $env:SC6531_DLG_KIND
$title = $env:SC6531_DLG_TITLE
$dir = $env:SC6531_DLG_DIR
$name = $env:SC6531_DLG_NAME
$filter = $env:SC6531_DLG_FILTER
if ($kind -eq 'dir') {
    $dlg = New-Object System.Windows.Forms.FolderBrowserDialog
    $dlg.Description = $title
    if ($dir) { $dlg.SelectedPath = $dir }
    $dlg.ShowNewFolderButton = $true
    if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
        [Console]::Out.Write($dlg.SelectedPath)
        exit 0
    }
    exit 1
} elseif ($kind -eq 'save') {
    $dlg = New-Object System.Windows.Forms.SaveFileDialog
    $dlg.Title = $title
    if ($dir) { $dlg.InitialDirectory = $dir }
    if ($name) { $dlg.FileName = $name }
    if ($filter) { $dlg.Filter = $filter }
    $dlg.OverwritePrompt = $true
    if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
        [Console]::Out.Write($dlg.FileName)
        exit 0
    }
    exit 1
} else {
    $dlg = New-Object System.Windows.Forms.OpenFileDialog
    $dlg.Title = $title
    if ($dir) { $dlg.InitialDirectory = $dir }
    if ($filter) { $dlg.Filter = $filter }
    if ($kind -eq 'multi') { $dlg.Multiselect = $true }
    if ($dlg.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) {
        if ($kind -eq 'multi') {
            [Console]::Out.Write(($dlg.FileNames -join [char]0))
        } else {
            [Console]::Out.Write($dlg.FileName)
        }
        exit 0
    }
    exit 1
}
"#
}

#[cfg(target_os = "windows")]
fn run_windows_dialog(
    kind: &str,
    title: &str,
    start: &Path,
    name: &str,
    filter: &str,
    sep: u8,
) -> Result<Vec<PathBuf>, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-STA",
        "-Command",
        windows_dialog_script(),
    ])
    .env("SC6531_DLG_KIND", kind)
    .env("SC6531_DLG_TITLE", title)
    .env("SC6531_DLG_DIR", start.as_os_str())
    .env("SC6531_DLG_NAME", name)
    .env("SC6531_DLG_FILTER", filter)
    .creation_flags(CREATE_NO_WINDOW);

    interpret_paths(
        "powershell.exe",
        run_command_with_timeout(cmd, DIALOG_TIMEOUT),
        sep,
    )
}

#[cfg(target_os = "windows")]
fn try_windows_dialog_paths(
    start_dir: Option<&Path>,
    spec: &PickSpec,
) -> Result<Vec<PathBuf>, String> {
    let start = dialog_start(start_dir);
    let title = paths_dialog_title(spec);
    match spec {
        PickSpec::ImageFile => run_windows_dialog(
            "open",
            title,
            &start,
            "",
            "SD card images (*.img)|*.img|All files (*.*)|*.*",
            b'\n',
        ),
        PickSpec::SaveImage { suggested_name } => run_windows_dialog(
            "save",
            title,
            &start,
            suggested_name,
            "SD card images (*.img)|*.img|All files (*.*)|*.*",
            b'\n',
        ),
        PickSpec::KeymapFile => run_windows_dialog(
            "open",
            title,
            &start,
            "",
            "Keymap files (*.toml;*.json)|*.toml;*.json|All files (*.*)|*.*",
            b'\n',
        ),
        PickSpec::SaveKeymap { suggested_name } => run_windows_dialog(
            "save",
            title,
            &start,
            suggested_name,
            "Keymap files (*.toml;*.json)|*.toml;*.json|All files (*.*)|*.*",
            b'\n',
        ),
        PickSpec::Directory { .. } => run_windows_dialog("dir", title, &start, "", "", b'\n'),
        PickSpec::MultipleFiles => {
            run_windows_dialog("multi", title, &start, "", "All files (*.*)|*.*", b'\0')
        }
    }
}

#[cfg(target_os = "windows")]
fn try_windows_bin_dialog(start_dir: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let start = dialog_start(start_dir);
    let paths = run_windows_dialog(
        "open",
        "Select .bin or .img file",
        &start,
        "",
        "Binary files (*.bin;*.img)|*.bin;*.img|All files (*.*)|*.*",
        b'\n',
    )?;
    Ok(paths.into_iter().next())
}

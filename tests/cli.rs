//! Checks the `cmarkfmt` command.
#![cfg(feature = "cli")]

use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run(args: &[&str], directory: &Path, stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_cmarkfmt"))
        .args(args)
        .current_dir(directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The command can exit before it reads the input.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

#[test]
fn formats_standard_input() {
    let directory = tempfile::tempdir().unwrap();
    let output = run(
        &["--wrap=7", "--bullet", "plus"],
        directory.path(),
        "* aa bb cc",
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "+ aa bb\n  cc\n");
}

#[test]
fn bare_wrap_defaults_to_80_columns() {
    let directory = tempfile::tempdir().unwrap();
    let long_line = format!("{} end\n", "word ".repeat(16).trim_end());
    fs::write(directory.path().join("notes.md"), &long_line).unwrap();
    let output = run(&["--wrap", "notes.md"], directory.path(), "");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{}\nend\n", "word ".repeat(16).trim_end())
    );
}

#[test]
fn check_reports_files_without_changes() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(directory.path().join("good.md"), "# A\n").unwrap();
    fs::write(directory.path().join("bad.md"), "A\n=").unwrap();
    let output = run(&["--check", "good.md", "bad.md"], directory.path(), "");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "bad.md\n");
    let bad = fs::read_to_string(directory.path().join("bad.md")).unwrap();
    assert_eq!(bad, "A\n=");
}

#[test]
fn write_continues_after_an_error() {
    let directory = tempfile::tempdir().unwrap();
    let too_deep = "> ".repeat(500);
    fs::write(directory.path().join("deep.md"), &too_deep).unwrap();
    fs::write(directory.path().join("bad.md"), "A\n=").unwrap();
    let output = run(
        &["-w", "missing.md", "deep.md", "bad.md"],
        directory.path(),
        "",
    );
    assert_eq!(output.status.code(), Some(2));
    let read = |name: &str| fs::read_to_string(directory.path().join(name)).unwrap();
    assert_eq!(read("bad.md"), "# A\n");
    assert_eq!(read("deep.md"), too_deep);
    // There are no temporary files.
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[cfg(unix)]
#[test]
fn write_keeps_links_and_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("file.md");
    let link = directory.path().join("link.md");
    fs::write(&file, "A\n=").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
    symlink(&file, &link).unwrap();
    let output = run(&["-w", "link.md"], directory.path(), "");
    assert_eq!(output.status.code(), Some(0));
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&file).unwrap(), "# A\n");
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o640);
}

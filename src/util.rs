#[cfg(test)]
use crate::store::atomic_write;
#[cfg(test)]
use crate::test_support;
use anyhow::{Context, Result};
use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, NaiveDateTime, Utc};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Command;
use std::{env, fs};

pub(crate) fn executable() -> Result<Utf8PathBuf> {
    utf8_path(env::current_exe()?, "niles executable")
}

/// Clears repository-routing environment variables while retaining operator credential config.
pub(crate) fn git_command() -> Command {
    let mut command = Command::new("git");
    // Git 2.50.1 Documentation/githooks.adoc: repository-local environment
    // overrides cwd. Clear repository paths, retaining operator credential config.
    for name in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_GRAFT_FILE",
        "GIT_SHALLOW_FILE",
        "GIT_PREFIX",
        "GIT_INTERNAL_SUPER_PREFIX",
    ] {
        command.env_remove(name);
    }
    command
}

/// All home-scoped paths share one boundary, including the isolated unit-test home.
pub(crate) fn home_dir() -> Result<Utf8PathBuf> {
    #[cfg(test)]
    let home = test_support::home_dir().to_owned();
    #[cfg(not(test))]
    let home = Utf8PathBuf::from(env::var("HOME").context("HOME is missing")?);
    anyhow::ensure!(home.is_absolute(), "HOME must be absolute: {home}");
    Ok(home)
}

pub fn timestamp_id(now: &DateTime<Utc>) -> String {
    format!(
        "{}{:09}Z",
        now.format("%Y%m%dT%H%M%S"),
        now.timestamp_subsec_nanos()
    )
}

#[expect(
    clippy::disallowed_methods,
    reason = "metadata discovery skips names that are not timestamp IDs"
)]
pub(crate) fn parse_timestamp_id(value: &str) -> Option<DateTime<Utc>> {
    let timestamp = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S%fZ").ok()?;
    Some(DateTime::from_naive_utc_and_offset(timestamp, Utc))
}

pub(crate) fn utf8_path(path: PathBuf, description: &str) -> Result<Utf8PathBuf> {
    Utf8PathBuf::from_path_buf(path)
        .map_err(|path| anyhow::anyhow!("{description} is not UTF-8: {}", path.display()))
}

pub fn current_dir_utf8() -> Result<Utf8PathBuf> {
    utf8_path(
        env::current_dir().context("failed to read current directory")?,
        "current directory",
    )
}

pub(crate) fn find_on_path(binary: &str) -> Option<Utf8PathBuf> {
    let executable = |path: &Utf8Path| {
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(_) => return None,
        };
        (metadata.is_file() && metadata.permissions().mode() & 0o111 != 0).then(|| path.to_owned())
    };
    if binary.contains('/') {
        return executable(Utf8Path::new(binary));
    }
    env::split_paths(&env::var_os("PATH")?)
        .flat_map(Utf8PathBuf::from_path_buf)
        .find_map(|dir| executable(&dir.join(binary)))
}

pub(crate) fn print_structured_rows<const COLUMNS: usize>(
    name: &str,
    fields: [&str; COLUMNS],
    rows: &[[String; COLUMNS]],
) {
    println!("{name}[{}]{{{}}}:", rows.len(), fields.join(","));
    for row in rows {
        println!("  {}", row.join(","));
    }
}

pub(crate) fn read_dir_utf8_paths(dir: &Utf8Path) -> Result<Vec<Utf8PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("failed to read {dir}")),
    };

    let mut paths = entries
        .map(|entry| {
            let entry = entry.with_context(|| format!("failed to read entry in {dir}"))?;
            utf8_path(entry.path(), "directory entry path")
        })
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

pub(crate) fn escape_controls(line: &str) -> String {
    let mut rendered = String::with_capacity(line.len());
    for character in line.chars() {
        if character.is_control() {
            rendered.extend(character.escape_debug());
        } else {
            rendered.push(character);
        }
    }
    rendered
}

// String::truncate requires a character boundary on Rust 1.89.
// https://doc.rust-lang.org/1.89.0/std/string/struct.String.html#method.truncate
pub(crate) fn truncate_utf8(text: &mut String, mut bytes: usize) {
    bytes = bytes.min(text.len());
    while !text.is_char_boundary(bytes) {
        bytes = bytes.saturating_sub(1);
    }
    text.truncate(bytes);
}

pub(crate) fn open_regular_file(path: &Utf8Path) -> Result<fs::File> {
    let file = fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("failed to open {path}"))?;
    anyhow::ensure!(file.metadata()?.is_file(), "not a regular file: {path}");
    Ok(file)
}

/// The file's text, or `None` when there is no file.
pub(crate) fn read_optional_string(path: &Utf8Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(body) => Ok(Some(body)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("failed to read {path}")),
    }
}

/// The directories in `dir` whose names `parse` reads a timestamp from.
pub(crate) fn dated_directories(
    dir: &Utf8Path,
    parse: fn(&str) -> Option<DateTime<Utc>>,
) -> Result<Vec<(DateTime<Utc>, Utf8PathBuf)>> {
    let mut directories = Vec::new();
    for path in read_dir_utf8_paths(dir)? {
        let name = path.file_name().context("metadata entry has no name")?;
        if let Some(timestamp) = parse(name) {
            let metadata =
                fs::symlink_metadata(&path).with_context(|| format!("failed to inspect {path}"))?;
            if metadata.is_dir() {
                directories.push((timestamp, path));
            }
        }
    }
    Ok(directories)
}

fn append_record(path: &Utf8Path, line: &str) -> Result<(fs::File, String)> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    // O_APPEND chooses the end at write time. Keep it stable from the
    // newline and capacity checks through the write, including teardown.
    // https://doc.rust-lang.org/1.89.0/std/fs/struct.File.html#method.lock
    file.lock()?;
    let mut record = format!("{line}\n");
    if needs_leading_newline(&mut file)? {
        record.insert(0, '\n');
    }
    Ok((file, record))
}

pub fn append_line(path: &Utf8Path, line: &str) -> Result<()> {
    let context = || format!("failed to append to {path}");
    let (mut file, record) = append_record(path, line).with_context(context)?;
    file.write_all(record.as_bytes()).with_context(context)
}

// A live log is append-only. Even temporary padding changes the offsets
// used by wait and the watcher. Probe growth at the same offset on the
// same volume without copying the log or touching its readers and writers.
// https://docs.rs/tempfile/3.27.0/tempfile/fn.tempfile_in.html
pub(crate) fn append_on_success<T>(
    path: &Utf8Path,
    line: &str,
    action: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let context = || format!("failed to append to {path}");
    let (mut file, record) = append_record(path, line).with_context(context)?;
    let dir = path.parent().context("log has no parent directory")?;
    let mut probe = tempfile::tempfile_in(dir).with_context(context)?;
    probe.seek(SeekFrom::Start(file.metadata()?.len()))?;
    probe.write_all(record.as_bytes()).with_context(context)?;
    probe.sync_data().with_context(context)?;
    let value = action()?;
    drop(probe);
    file.write_all(record.as_bytes()).with_context(context)?;
    Ok(value)
}

pub fn render_template(template: &str, replacements: &[(&str, &str)]) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut rest = template;

    while let Some((prefix, candidate)) = rest.split_once('{') {
        rendered.push_str(prefix);
        let Some((name, tail)) = candidate.split_once('}') else {
            rendered.push('{');
            rendered.push_str(candidate);
            return rendered;
        };
        let placeholder = format!("{{{name}}}");
        if let Some((_, value)) = replacements.iter().find(|(key, _)| *key == placeholder) {
            rendered.push_str(value);
        } else {
            rendered.push_str(&placeholder);
        }
        rest = tail;
    }

    rendered.push_str(rest);
    rendered
}

fn needs_leading_newline(file: &mut fs::File) -> Result<bool> {
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }

    file.seek(SeekFrom::End(-1))?;
    let mut byte = [0];
    file.read_exact(&mut byte)?;
    Ok(byte[0] != b'\n')
}

pub fn remove_dir_all_if_exists(path: &Utf8Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to remove {path}")),
    }
}

pub(crate) fn shell_identifier(key: &str) -> bool {
    let mut chars = key.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;
    use std::os::unix::fs::symlink;

    #[test]
    fn appending_through_a_symlink_fails() {
        let dir = temp_dir("append-symlink");
        let target = dir.join("target");
        let link = dir.join("status.log");
        atomic_write(&target, "working: safe\n").unwrap();
        symlink(&target, &link).unwrap();

        assert!(append_line(&link, "done: redirected").is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "working: safe\n");
    }

    #[test]
    fn read_dir_utf8_paths_sorts_entries() {
        let dir = temp_dir("read-dir-sorted");
        let missing = dir.join("missing");
        assert!(read_dir_utf8_paths(&missing).unwrap().is_empty());
        atomic_write(dir.join("b"), "").unwrap();
        atomic_write(dir.join("a"), "").unwrap();

        let paths = read_dir_utf8_paths(&dir).unwrap();

        assert_eq!(paths, vec![dir.join("a"), dir.join("b")]);
    }

    #[test]
    fn render_template_replaces_known_placeholders_once() {
        assert_eq!(
            render_template(
                "id={id} task={task} again={id}",
                &[("{id}", "auth-fix"), ("{task}", "ship {id}")]
            ),
            "id=auth-fix task=ship {id} again=auth-fix"
        );

        assert_eq!(
            render_template("known={id} unknown={missing} tail={", &[("{id}", "run")]),
            "known=run unknown={missing} tail={"
        );
    }

    #[test]
    fn timestamp_id_uses_utc_timestamp_with_padded_nanoseconds() {
        let now = DateTime::<Utc>::from_timestamp(0, 42).expect("valid timestamp");

        assert_eq!(timestamp_id(&now), "19700101T000000000000042Z");
        assert_eq!(parse_timestamp_id(&timestamp_id(&now)), Some(now));
        let now = DateTime::<Utc>::from_timestamp(1_758_341_218, 290_814_000).unwrap();
        assert_eq!(parse_timestamp_id(&timestamp_id(&now)), Some(now));
        assert_eq!(parse_timestamp_id("latest"), None);
    }
}

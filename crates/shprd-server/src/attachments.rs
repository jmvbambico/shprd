//! Files a person attaches to a chat message.
//!
//! An agent can only read a file without asking when the file is somewhere its
//! sandbox and permission rules already allow: a coordinator launched by shprd
//! runs with its working directory as its reach, and a path outside it makes
//! claude ask ("allow reading from …?") and codex or opencode refuse. So an
//! attachment is never left where the person picked it: it is **copied into the
//! agent's own working directory**, under `.shprd/attachments/`, the one folder
//! shprd already keeps out of git (see [`shprd_git::worktree::ensure_state_excluded`]),
//! and the message names the copy by its absolute path.
//!
//! The copy is a plain file with a name made of letters, digits, `.`, `_` and
//! `-`, so a path never needs quoting in any agent's input line.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::dto::ChatAttachmentDto;
use crate::error::ApiReject;

/// The folder, under the agent's working directory, attachments are copied to.
pub const DIR: &str = ".shprd/attachments";

/// The largest file one message may attach, in bytes.
pub const MAX_BYTES: u64 = 25 * 1024 * 1024;

/// The most files one message may attach.
pub const MAX_FILES: usize = 10;

/// How old a message's attachment folder may be before the sweep takes it.
///
/// A copy is the agent's to read for as long as it is working on that message;
/// a day is far longer than any turn, and the folder is a copy of something the
/// person still has.
pub const KEEP: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// How many attachment folders one agent's folder may keep, whatever their age.
///
/// A message may carry 250 MB, and the live repository held fifteen of these
/// folders: nothing removed them, so a chat-heavy folder only ever grew (S23).
pub const KEEP_FOLDERS: usize = 40;

/// Makes each message's folder distinct even within one millisecond.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A file name safe to put in any agent's input line: letters, digits, `.`,
/// `_` and `-` only, never empty and never starting with a dot.
pub fn safe_name(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let trimmed = out.trim_start_matches(['.', '_']).trim_end_matches('_');
    let kept: String = trimmed.chars().take(80).collect();
    if kept.is_empty() {
        String::from("file")
    } else {
        kept
    }
}

/// Copies `items` into `cwd/.shprd/attachments/<message>/` and answers where
/// each copy is, in order.
///
/// A refusal names the file and why, and nothing is left behind: the message's
/// folder is removed when any file fails.
pub fn store(
    cwd: &Path,
    uploads: &Path,
    paths_ok: bool,
    items: &[ChatAttachmentDto],
) -> Result<Vec<PathBuf>, ApiReject> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if items.len() > MAX_FILES {
        return Err(ApiReject::bad_request(format!(
            "a message takes at most {MAX_FILES} attachments; {} were sent. Nothing was sent",
            items.len()
        )));
    }
    if !cwd.is_dir() {
        return Err(ApiReject::refused(format!(
            "the agent's folder {} is not there, so an attachment has nowhere to go. Nothing was sent",
            cwd.display()
        )));
    }
    // The state folder is kept out of git before anything is written into it,
    // so an attachment can never be committed. A folder that is not a
    // repository has nothing to commit to; its own `.gitignore` is made when
    // shprd makes it one.
    if let Err(err) = shprd_git::worktree::ensure_state_excluded(cwd) {
        // In a repository that cannot be told to ignore the folder an attachment could
        // be committed, so nothing is copied; a folder that is no repository has
        // nothing to commit to.
        let in_repo = shprd_git::git::Git::new(cwd)
            .run(&["rev-parse", "--git-dir"])
            .is_ok();
        if in_repo {
            return Err(ApiReject::refused(format!(
                "git could not be told to ignore {DIR} ({err}), so an attachment could be \
                 committed. Nothing was sent"
            )));
        }
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let folder = cwd.join(DIR).join(format!(
        "{stamp}-{}",
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&folder).map_err(|err| {
        ApiReject::internal(format!("could not make {}: {err}", folder.display()))
    })?;
    let mut stored = Vec::new();
    for (index, item) in items.iter().enumerate() {
        match copy_one(&folder, uploads, paths_ok, index, item) {
            Ok(path) => stored.push(path),
            Err(reject) => {
                let _ = fs::remove_dir_all(&folder);
                return Err(reject);
            }
        }
    }
    // Uploads are consumed only once every copy succeeded, so naming one id
    // twice in a message works and a refused message keeps its uploads.
    for id in items.iter().filter_map(|item| item.upload.as_deref()) {
        let _ = fs::remove_file(uploads.join(id));
    }
    Ok(stored)
}

/// How long a read that macOS File Provider refuses for now (a file iCloud is
/// still materializing or uploading) is retried: the waits between tries.
const RETRY_WAITS_MS: [u64; 6] = [50, 100, 250, 500, 1000, 1000];

/// Whether `err` is the kind a File Provider gives for a moment (EDEADLK,
/// EAGAIN, EINTR) and not a real refusal.
fn is_transient(err: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    if matches!(err.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock) {
        return true;
    }
    // EDEADLK is 11 on macOS and 35 on Linux; EAGAIN is 35 on macOS and 11 on
    // Linux. Both numbers are transient on either system.
    matches!(err.raw_os_error(), Some(4 | 11 | 35))
}

/// Copies `source` to `target`, retrying a transient refusal for about 3 s.
///
/// `copy` is the first try (`fs::copy` goes through clonefile/fcopyfile on
/// macOS, which File Provider files can refuse); when it fails the bytes are
/// read and written plainly, which File Provider treats differently.
fn copy_file(
    source: &Path,
    target: &Path,
    copy: &mut dyn FnMut(&Path, &Path) -> std::io::Result<u64>,
) -> std::io::Result<()> {
    copy_file_waiting(source, target, copy, &mut |ms| {
        std::thread::sleep(std::time::Duration::from_millis(ms))
    })
}

/// [`copy_file`] with the wait injected, so a test does not sleep.
fn copy_file_waiting(
    source: &Path,
    target: &Path,
    copy: &mut dyn FnMut(&Path, &Path) -> std::io::Result<u64>,
    wait: &mut dyn FnMut(u64),
) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        let first = match copy(source, target) {
            Ok(_) => return Ok(()),
            Err(first) => first,
        };
        let (err, retry) = match plain_copy(source, target) {
            Ok(_) => return Ok(()),
            Err(second) => {
                let retry = is_transient(&first) || is_transient(&second);
                (if is_transient(&second) { second } else { first }, retry)
            }
        };
        let Some(ms) = RETRY_WAITS_MS.get(tries).copied().filter(|_| retry) else {
            return Err(err);
        };
        tries += 1;
        wait(ms);
    }
}

/// An open, read and write copy, with no clone or kernel copy involved.
fn plain_copy(source: &Path, target: &Path) -> std::io::Result<u64> {
    let mut from = fs::File::open(source)?;
    let mut to = fs::File::create(target)?;
    std::io::copy(&mut from, &mut to)
}

/// One file copied into the message's folder; `index` keeps two files of one
/// name apart.
fn copy_one(
    folder: &Path,
    uploads: &Path,
    paths_ok: bool,
    index: usize,
    item: &ChatAttachmentDto,
) -> Result<PathBuf, ApiReject> {
    let staged;
    let source: &Path = if let Some(id) = item.upload.as_deref() {
        if !valid_upload_id(id) {
            return Err(ApiReject::bad_request(format!(
                "upload {id:?} is not an id this service gave. Nothing was sent"
            )));
        }
        staged = uploads.join(id);
        &staged
    } else {
        if !paths_ok {
            return Err(ApiReject::new(
                axum::http::StatusCode::FORBIDDEN,
                crate::dto::ErrorCode::Refused,
                "attachments by path name files on this machine, and only a local caller may \
                 send them: upload the bytes instead. Nothing was sent",
            ));
        }
        Path::new(&item.path)
    };
    if !source.is_absolute() {
        return Err(ApiReject::bad_request(format!(
            "attachment {:?} is not an absolute path. Nothing was sent",
            item.path
        )));
    }
    let meta = fs::metadata(source).map_err(|err| {
        ApiReject::bad_request(format!(
            "attachment {} cannot be read: {err}. Nothing was sent",
            source.display()
        ))
    })?;
    if !meta.is_file() {
        return Err(ApiReject::bad_request(format!(
            "attachment {} is not a file. Nothing was sent",
            source.display()
        )));
    }
    if meta.len() > MAX_BYTES {
        return Err(ApiReject::bad_request(format!(
            "attachment {} is {} MB; the most is {} MB. Nothing was sent",
            source.display(),
            meta.len() / (1024 * 1024),
            MAX_BYTES / (1024 * 1024)
        )));
    }
    let wanted = item
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .or_else(|| source.file_name().and_then(|name| name.to_str()))
        .unwrap_or("file");
    let target = folder.join(format!("{}-{}", index + 1, safe_name(wanted)));
    copy_file(source, &target, &mut |from, to| fs::copy(from, to))
        .map_err(|err| copy_rejection(source, &err))?;
    Ok(target)
}

/// What a copy that gave up says: a transient refusal names the file and gives
/// the plain iCloud guidance; any other error is shown as it is.
fn copy_rejection(source: &Path, err: &std::io::Error) -> ApiReject {
    if is_transient(err) {
        ApiReject::new(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            crate::dto::ErrorCode::Internal,
            format!(
                "could not copy attachment {}: macOS would not let shprd read this file yet \
                 (it may still be syncing to iCloud). Try again in a moment, or attach it by \
                 dragging it in. Nothing was sent",
                source.display()
            ),
        )
    } else {
        ApiReject::internal(format!(
            "could not copy attachment {}: {err}. Nothing was sent",
            source.display()
        ))
    }
}

/// The folder, under the service's state directory, that uploaded bytes wait in
/// until a message consumes them.
pub fn uploads_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("uploads")
}

/// Whether `id` is a name [`stage`] could have made: safe characters only, so
/// it can never leave the uploads folder.
pub fn valid_upload_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && !id.starts_with('.')
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Keeps `bytes` in the uploads folder under a fresh id and answers the id.
///
/// The id is what a chat message names in `attachments[].upload`.
pub fn stage(uploads: &Path, name: &str, bytes: &[u8]) -> Result<String, ApiReject> {
    if bytes.is_empty() {
        return Err(ApiReject::bad_request("the upload was empty"));
    }
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ApiReject::bad_request(format!(
            "the upload is {} MB; the most is {} MB",
            bytes.len() / (1024 * 1024),
            MAX_BYTES / (1024 * 1024)
        )));
    }
    fs::create_dir_all(uploads).map_err(|err| {
        ApiReject::internal(format!("could not make {}: {err}", uploads.display()))
    })?;
    sweep_uploads(uploads)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let id = format!(
        "{stamp}-{}-{}",
        SEQUENCE.fetch_add(1, Ordering::Relaxed),
        safe_name(name)
    );
    let path = uploads.join(&id);
    fs::write(&path, bytes)
        .map_err(|err| ApiReject::internal(format!("could not keep the upload: {err}")))?;
    Ok(id)
}

/// The most staged uploads kept at once, and how long one waits unclaimed.
const MAX_STAGED: usize = 64;
const STAGED_TTL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Removes staged uploads nobody claimed within an hour, and refuses a new one
/// while `MAX_STAGED` are waiting, so an unused route cannot fill the disk.
fn sweep_uploads(uploads: &Path) -> Result<(), ApiReject> {
    let Ok(entries) = fs::read_dir(uploads) else {
        return Ok(());
    };
    let mut kept = 0usize;
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age > STAGED_TTL);
        if old {
            let _ = fs::remove_file(entry.path());
        } else {
            kept += 1;
        }
    }
    if kept >= MAX_STAGED {
        return Err(ApiReject::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            crate::dto::ErrorCode::Refused,
            "too many uploads are waiting to be sent; send a message with them or wait",
        ));
    }
    Ok(())
}

/// Removes the attachment folders in `cwd` that are old enough to sweep.
///
/// Only shprd's own `<cwd>/.shprd/attachments/` is read, and only a folder named
/// the way [`store`] names one (`<millis>-<sequence>`) is removed: a folder the
/// person made there is left alone. The name carries when the message arrived,
/// which no copy, link or touch of the folder can move. The newest
/// [`KEEP_FOLDERS`] are kept whatever their age, so a busy day of chatting does
/// not take the message an agent is still reading.
pub fn sweep(cwd: &Path, now: SystemTime) -> Vec<PathBuf> {
    let root = cwd.join(DIR);
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let now_ms = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    let keep_ms = KEEP.as_millis() as u64;
    let mut folders: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let (at, sequence) = name.split_once('-')?;
            if sequence.parse::<u64>().is_err() || !path.is_dir() {
                return None;
            }
            Some((at.parse::<u64>().ok()?, path))
        })
        .collect();
    folders.sort();
    // A folder goes when it is old, or when more than [`KEEP_FOLDERS`] newer ones
    // arrived after it: a busy day of chatting must not grow without bound, and
    // neither must the message an agent is still reading be taken.
    let first_kept = folders.len().saturating_sub(KEEP_FOLDERS);
    folders
        .into_iter()
        .enumerate()
        .filter(|(at, (born, _))| *at < first_kept || now_ms.saturating_sub(*born) > keep_ms)
        .map(|(_, (_, path))| path)
        .filter(|path| fs::remove_dir_all(path).is_ok())
        .collect()
}

/// Removes the copies of a message that was not sent (the host refused it), so a retry does not
/// leave the first try's files behind. Each copy sits alone in its message's folder.
pub fn discard(stored: &[PathBuf]) {
    for folder in stored.iter().filter_map(|path| path.parent()) {
        // Only a message's own folder under the attachments folder is ever removed.
        if !folder.to_string_lossy().contains(DIR) {
            continue;
        }
        let _ = fs::remove_dir_all(folder);
    }
}

/// The message the agent receives: the person's words, then the files as
/// absolute paths one to a line, in a form every agent opens with its own file
/// tools (claude shows an image path as an image).
pub fn compose(text: &str, files: &[PathBuf]) -> String {
    if files.is_empty() {
        return text.to_owned();
    }
    let mut out = String::new();
    if !text.is_empty() {
        out.push_str(text);
        out.push_str("\n\n");
    }
    out.push_str(if files.len() == 1 {
        "Attached file (open it with your file tools):"
    } else {
        "Attached files (open them with your file tools):"
    });
    for file in files {
        out.push('\n');
        out.push_str(&file.display().to_string());
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn item(path: &Path, name: Option<&str>) -> ChatAttachmentDto {
        ChatAttachmentDto {
            path: path.display().to_string(),
            upload: None,
            name: name.map(str::to_owned),
        }
    }

    fn deadlock() -> std::io::Error {
        std::io::Error::from_raw_os_error(11)
    }

    /// A first copy that fails EDEADLK a few times then succeeds still sends.
    #[test]
    fn a_transient_refusal_is_retried_until_the_copy_goes_through() {
        let dir = tempfile::tempdir().expect("a folder");
        let to = dir.path().join("b");
        let mut calls = 0;
        let mut waited = Vec::new();
        let mut copy = |_: &Path, _: &Path| {
            calls += 1;
            if calls <= 3 { Err(deadlock()) } else { Ok(1) }
        };
        // The source is missing, so the plain fallback fails too and only the retry can win.
        let missing = dir.path().join("missing");
        copy_file_waiting(&missing, &to, &mut copy, &mut |ms| waited.push(ms)).expect("retried");
        assert_eq!(calls, 4);
        assert_eq!(waited.len(), 3);
    }

    /// When the kernel copy fails, a plain read and write still copies.
    #[test]
    fn a_failing_fs_copy_falls_back_to_a_plain_copy() {
        let dir = tempfile::tempdir().expect("a folder");
        let (from, to) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&from, b"bytes").expect("source");
        let mut copy = |_: &Path, _: &Path| Err(deadlock());
        copy_file_waiting(&from, &to, &mut copy, &mut |_| {}).expect("fallback");
        assert_eq!(std::fs::read(&to).expect("copy"), b"bytes");
    }

    /// A refusal that never clears gives up after the waits and is still transient.
    #[test]
    fn a_refusal_that_never_clears_gives_up_with_the_plain_words() {
        let dir = tempfile::tempdir().expect("a folder");
        let missing = dir.path().join("missing");
        let target = dir.path().join("b");
        let mut copy = |_: &Path, _: &Path| Err(deadlock());
        let mut total = 0;
        let err = copy_file_waiting(&missing, &target, &mut copy, &mut |ms| total += ms)
            .expect_err("gives up");
        assert!((2500..=4000).contains(&total), "waited {total} ms");
        assert!(is_transient(&err));
        let source = Path::new("/Users/me/Desktop/Screenshot 2026-12-08 at 3.56.08\u{202f}PM.png");
        let said = format!("{:?}", copy_rejection(source, &err));
        assert!(
            said.contains("Screenshot 2026-12-08 at 3.56.08\u{202f}PM.png"),
            "{said}"
        );
        assert!(
            said.contains("macOS would not let shprd read this file yet"),
            "{said}"
        );
        assert!(said.contains("it may still be syncing to iCloud"), "{said}");
        assert!(
            said.contains("Try again in a moment, or attach it by dragging it in"),
            "{said}"
        );
    }

    /// A macOS screenshot name (U+202F before PM, spaces) copies.
    #[test]
    fn a_name_with_a_narrow_space_and_spaces_copies() {
        let dir = tempfile::tempdir().expect("a folder");
        let from = dir
            .path()
            .join("Screenshot 2026-12-08 at 3.56.08\u{202f}PM.png");
        std::fs::write(&from, b"png").expect("source");
        let folder = dir.path().join("msg");
        std::fs::create_dir_all(&folder).expect("folder");
        let stored = copy_one(&folder, dir.path(), true, 0, &item(&from, None)).expect("copied");
        assert_eq!(std::fs::read(stored).expect("copy"), b"png");
    }

    /// Nothing removed a message's attachment folder, so a chat-heavy folder only
    /// ever grew. The sweep takes the old ones and keeps the newest.
    #[test]
    fn an_old_attachment_folder_is_swept_and_the_newest_are_kept() {
        let dir = tempfile::tempdir().expect("a folder");
        let root = dir.path().join(DIR);
        std::fs::create_dir_all(&root).expect("the attachments folder");
        let now_ms = 1_700_000_000_000u64;
        let now = UNIX_EPOCH + std::time::Duration::from_millis(now_ms);
        let old = now_ms - KEEP.as_millis() as u64 - 60_000;
        let fresh = now_ms - 1000;
        for name in [format!("{old}-0"), format!("{fresh}-0")] {
            let folder = root.join(&name);
            std::fs::create_dir_all(&folder).expect("a message folder");
            std::fs::write(folder.join("a.png"), b"x").expect("a file");
        }
        // A folder the person made, and one whose name is not shprd's.
        std::fs::create_dir_all(root.join("mine")).expect("the person's folder");
        let removed = sweep(dir.path(), now);
        assert_eq!(removed.len(), 1, "{removed:?}");
        assert!(
            !root.join(format!("{old}-0")).exists(),
            "the old one is gone"
        );
        assert!(
            root.join(format!("{fresh}-0")).exists(),
            "the newest is kept"
        );
        assert!(root.join("mine").exists(), "a folder the person made stays");
    }

    #[test]
    fn a_name_is_made_safe_for_any_input_line() {
        assert_eq!(safe_name("My Report (final).pdf"), "My_Report_final_.pdf");
        assert_eq!(safe_name("../../etc/passwd"), "etc_passwd");
        assert_eq!(safe_name(".hidden"), "hidden");
        assert_eq!(safe_name("   "), "file");
        assert_eq!(safe_name("日本語.png"), "png");
    }

    #[test]
    fn files_are_copied_inside_the_working_directory() {
        let cwd = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let a = src.path().join("notes one.txt");
        let b = src.path().join("pic.png");
        fs::write(&a, "hello").unwrap();
        fs::write(&b, [0x89, b'P', b'N', b'G']).unwrap();
        let stored = store(
            cwd.path(),
            cwd.path(),
            true,
            &[item(&a, None), item(&b, Some("shot.png"))],
        )
        .unwrap();
        assert_eq!(stored.len(), 2);
        for path in &stored {
            assert!(path.starts_with(cwd.path().join(DIR)), "{path:?}");
            assert!(path.is_file());
        }
        assert_eq!(fs::read_to_string(&stored[0]).unwrap(), "hello");
        assert!(stored[0].to_string_lossy().ends_with("1-notes_one.txt"));
        assert!(stored[1].to_string_lossy().ends_with("2-shot.png"));
    }

    #[test]
    fn a_bad_file_leaves_nothing_behind_and_says_which() {
        let cwd = tempfile::tempdir().unwrap();
        let src = tempfile::tempdir().unwrap();
        let good = src.path().join("ok.txt");
        fs::write(&good, "x").unwrap();
        let missing = src.path().join("gone.txt");
        let err = store(
            cwd.path(),
            cwd.path(),
            true,
            &[item(&good, None), item(&missing, None)],
        )
        .unwrap_err();
        let said = format!("{err:?}");
        assert!(said.contains("gone.txt"), "{said}");
        let left = fs::read_dir(cwd.path().join(DIR)).map_or(0, Iterator::count);
        assert_eq!(left, 0, "the message's folder was removed");
        let relative = ChatAttachmentDto {
            path: "rel/x.txt".into(),
            upload: None,
            name: None,
        };
        assert!(store(cwd.path(), cwd.path(), true, &[relative]).is_err());
        assert!(
            store(cwd.path(), cwd.path(), true, &[item(src.path(), None)]).is_err(),
            "a folder"
        );
    }

    #[test]
    fn the_message_lists_each_file_by_path() {
        let files = vec![PathBuf::from("/r/.shprd/attachments/1/a.txt")];
        assert_eq!(compose("hi", &[]), "hi");
        assert_eq!(
            compose("what is this?", &files),
            "what is this?\n\nAttached file (open it with your file tools):\n/r/.shprd/attachments/1/a.txt"
        );
        assert_eq!(
            compose("", &files),
            "Attached file (open it with your file tools):\n/r/.shprd/attachments/1/a.txt"
        );
    }
}

//! File attachments.
//!
//! An attached file is copied into the `attachments` folder next to the board
//! database, named by the SHA-256 of its content plus its extension. Copies
//! are never deleted, so undoing a "remove attachment" always finds the file
//! again, and attaching the same file twice stores it once. A note lists its
//! attachments in `notes.attachments` (a JSON array of [Attachment]), so the
//! normal row history covers attach, detach, undo and redo.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// One attached file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// The original file name, shown in the UI.
    pub name: String,
    /// The stored file name inside the attachments folder (hash.ext).
    pub file: String,
    /// Size in bytes.
    #[serde(default)]
    pub size: u64,
}

impl Attachment {
    /// True for formats the board can show as a thumbnail.
    pub fn is_image(&self) -> bool {
        is_image_name(&self.file)
    }
}

/// True when `name` has an extension the board can decode as an image.
pub fn is_image_name(name: &str) -> bool {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    matches!(
        extension.as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
    )
}

/// The attachments folder for the board database at `db`.
pub fn dir_for_db(db: &Path) -> PathBuf {
    db.parent().map_or_else(
        || PathBuf::from("attachments"),
        |parent| parent.join("attachments"),
    )
}

/// Where an attachment's stored copy lives.
pub fn stored_path(dir: &Path, attachment: &Attachment) -> PathBuf {
    dir.join(&attachment.file)
}

/// Copy `source` into `dir` and describe it. The copy is skipped when the
/// same content is already stored.
pub fn store_file(dir: &Path, source: &Path) -> io::Result<Attachment> {
    let bytes = fs::read(source)?;
    let name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file")
        .to_owned();
    store_bytes(dir, &name, &bytes)
}

/// Store `bytes` under `dir` as an attachment called `name`.
pub fn store_bytes(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<Attachment> {
    let hash = Sha256::digest(bytes);
    let hex: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| {
            extension.len() <= 10 && extension.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .map(str::to_ascii_lowercase);
    let file = match extension {
        Some(extension) => format!("{hex}.{extension}"),
        None => hex,
    };
    fs::create_dir_all(dir)?;
    let target = dir.join(&file);
    if !target.exists() {
        // Write to a temporary name first so a crash never leaves a partial
        // file under the final, content-addressed name.
        let partial = dir.join(format!("{file}.partial"));
        fs::write(&partial, bytes)?;
        fs::rename(&partial, &target)?;
    }
    Ok(Attachment {
        name: name.to_owned(),
        file,
        size: bytes.len() as u64,
    })
}

/// "12 KB" style size label.
pub fn size_label(bytes: u64) -> String {
    const KB: u64 = 1024;
    match bytes {
        0..KB => format!("{bytes} B"),
        KB..1_048_576 => format!("{} KB", bytes.div_ceil(KB)),
        _ => format!("{:.1} MB", bytes as f64 / 1_048_576.0),
    }
}

/// Open a file or URL with the system's default application.
pub fn open_with_system(target: &str) -> io::Result<()> {
    #[cfg(windows)]
    {
        // explorer.exe hands files and URLs to their default handler.
        std::process::Command::new("explorer").arg(target).spawn()?;
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open").arg(target).spawn()?;
    }
    Ok(())
}

/// Ask for files with the system "Open" dialog. Blocks until it closes, so
/// call it off the UI thread. Cancel returns an empty list.
#[cfg(windows)]
pub fn pick_files() -> io::Result<Vec<PathBuf>> {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree,
    };
    use windows::Win32::UI::Shell::{
        FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog,
        SIGDN_FILESYSPATH,
    };
    use windows::core::w;

    let to_io = |error: windows::core::Error| io::Error::other(error.to_string());
    // SAFETY: plain COM calls on this thread; every returned string is freed
    // with CoTaskMemFree after it is copied.
    unsafe {
        // S_FALSE (already initialised) is fine; a mode clash is not fatal
        // for the dialog either, so the result is ignored.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(to_io)?;
        let options = dialog.GetOptions().map_err(to_io)?;
        dialog
            .SetOptions(options | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM)
            .map_err(to_io)?;
        dialog.SetTitle(w!("Attach files")).map_err(to_io)?;
        if dialog.Show(None).is_err() {
            // Cancelled (or no dialog could be shown): nothing picked.
            return Ok(Vec::new());
        }
        let items = dialog.GetResults().map_err(to_io)?;
        let mut paths = Vec::new();
        for index in 0..items.GetCount().map_err(to_io)? {
            let item = items.GetItemAt(index).map_err(to_io)?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(to_io)?;
            let path = name
                .to_string()
                .map_err(|error| io::Error::other(error.to_string()));
            CoTaskMemFree(Some(name.0 as *const _));
            paths.push(PathBuf::from(path?));
        }
        Ok(paths)
    }
}

/// No native dialog off Windows: drop files on a note instead.
#[cfg(not(windows))]
pub fn pick_files() -> io::Result<Vec<PathBuf>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the file dialog is only available on Windows; drop files on a note instead",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::scratch_dir;

    #[test]
    fn storing_copies_by_content_and_keeps_the_original_name() {
        let dir = scratch_dir("attach-store").join("attachments");
        let first = store_bytes(&dir, "Photo.PNG", b"same bytes").expect("store");
        let second = store_bytes(&dir, "copy.png", b"same bytes").expect("store again");
        assert_eq!(first.file, second.file, "same content, same stored file");
        assert!(first.file.ends_with(".png"));
        assert_eq!(first.name, "Photo.PNG");
        assert_eq!(first.size, 10);
        assert!(first.is_image());
        assert_eq!(
            fs::read(stored_path(&dir, &first)).expect("read back"),
            b"same bytes"
        );
        let other = store_bytes(&dir, "notes", b"other").expect("store");
        assert!(!other.is_image());
        assert!(!other.file.contains('.'));
    }

    #[test]
    fn the_folder_sits_next_to_the_database_and_sizes_read_well() {
        assert_eq!(
            dir_for_db(Path::new("/b/board.sqlite3")),
            PathBuf::from("/b/attachments")
        );
        assert_eq!(size_label(10), "10 B");
        assert_eq!(size_label(2048), "2 KB");
        assert_eq!(size_label(3 * 1_048_576), "3.0 MB");
    }
}

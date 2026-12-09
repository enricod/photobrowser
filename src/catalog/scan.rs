use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::media::{FileKind, MediaFile, mtime_ns};

/// What a folder listing found. Only a file that is really gone may be treated as removed:
/// a transient error (network share, USB hiccup) must not look like a deletion.
#[derive(Debug, Default)]
pub struct Listing {
    pub files: Vec<MediaFile>,
    /// Media files whose metadata could not be read for a reason other than NotFound.
    pub unreadable: Vec<PathBuf>,
    /// Some directory entry could not be read, so any known file may be missing from `files`.
    pub incomplete: bool,
    /// Non-hidden subfolders (symlinks followed), sorted by name ignoring case.
    pub folders: Vec<PathBuf>,
}

/// Lists supported, non-hidden regular files directly inside `folder` (symlinks followed).
pub fn list_media_files(folder: &Path) -> io::Result<Listing> {
    let mut out = Listing::default();
    for entry in fs::read_dir(folder)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                eprintln!("scan of {}: unreadable entry: {e}", folder.display());
                out.incomplete = true;
                continue;
            }
        };
        if entry.file_name().as_bytes().first() == Some(&b'.') {
            continue;
        }
        let path = entry.path();
        let kind = FileKind::from_path(&path);
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            // Gone since the listing, or a dangling symlink: really not there.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) if kind.is_some() => {
                eprintln!("scan: can't read {}: {e}", path.display());
                out.unreadable.push(path);
                continue;
            }
            Err(_) => continue,
        };
        if meta.is_dir() {
            out.folders.push(path);
            continue;
        }
        let Some(kind) = kind else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        out.files.push(MediaFile {
            path,
            kind,
            size: meta.len(),
            mtime_ns: mtime_ns(&meta),
        });
    }
    out.folders.sort_by_cached_key(|p| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
    });
    Ok(out)
}

/// Every supported file under `root`, subfolders included. Hidden folders and symlinked
/// folders are skipped, so a link cannot lead back into the tree. An unreadable subfolder is
/// reported and skipped; an unreadable `root` is an error.
pub fn list_media_tree(root: &Path) -> io::Result<Vec<MediaFile>> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    let mut is_root = true;
    while let Some(dir) = pending.pop() {
        let listing = match list_media_files(&dir) {
            Ok(listing) => listing,
            Err(e) if is_root => return Err(e),
            Err(e) => {
                eprintln!("scan of {}: {e}", dir.display());
                continue;
            }
        };
        is_root = false;
        files.extend(listing.files);
        for sub in listing.folders {
            let is_link = fs::symlink_metadata(&sub).is_ok_and(|m| m.file_type().is_symlink());
            if !is_link {
                pending.push(sub);
            }
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_lists_subfolders_but_not_hidden_or_linked_ones() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("2026/trip/deep")).unwrap();
        fs::create_dir(root.join(".cache")).unwrap();
        fs::write(root.join("top.jpg"), b"x").unwrap();
        fs::write(root.join("2026/trip/deep/a.CR3"), b"x").unwrap();
        fs::write(root.join(".cache/b.jpg"), b"x").unwrap();
        // A link back to the root must not make the walk loop.
        std::os::unix::fs::symlink(root, root.join("2026/loop")).unwrap();
        let mut names: Vec<_> = list_media_tree(root)
            .unwrap()
            .into_iter()
            .map(|f| f.path.strip_prefix(root).unwrap().to_path_buf())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                PathBuf::from("2026/trip/deep/a.CR3"),
                PathBuf::from("top.jpg")
            ]
        );
    }

    #[test]
    fn tree_missing_root_is_error() {
        assert!(list_media_tree(Path::new("/definitely/not/here")).is_err());
    }

    #[test]
    fn lists_only_supported_visible_files() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.jpg", "b.CR3", ".hidden.jpg", "notes.txt", "c.png.xmp"] {
            fs::write(dir.path().join(name), b"x").unwrap();
        }
        fs::create_dir(dir.path().join("sub.jpg")).unwrap();
        let mut names: Vec<_> = list_media_files(dir.path())
            .unwrap()
            .files
            .into_iter()
            .map(|f| f.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["a.jpg", "b.CR3"]);
    }

    #[test]
    fn unreadable_file_is_reported_and_dangling_link_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let looped = dir.path().join("loop.jpg");
        std::os::unix::fs::symlink(&looped, &looped).unwrap(); // metadata: ELOOP
        std::os::unix::fs::symlink(dir.path().join("nowhere"), dir.path().join("gone.jpg"))
            .unwrap();
        let listing = list_media_files(dir.path()).unwrap();
        assert!(listing.files.is_empty());
        assert_eq!(listing.unreadable, [looped]);
        assert!(!listing.incomplete);
    }

    #[test]
    fn lists_visible_subfolders_sorted() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["lisbon", "Dolomiti", ".hidden", "2026-11-14", "photo.jpg.d"] {
            fs::create_dir(dir.path().join(name)).unwrap();
        }
        fs::write(dir.path().join("a.jpg"), b"x").unwrap();
        fs::write(dir.path().join(".IMG.CR3.pbpart"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("lisbon"), dir.path().join("link")).unwrap();
        let names: Vec<_> = list_media_files(dir.path())
            .unwrap()
            .folders
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            ["2026-11-14", "Dolomiti", "link", "lisbon", "photo.jpg.d"]
        );
    }

    #[test]
    fn missing_folder_is_error() {
        assert!(list_media_files(Path::new("/definitely/not/here")).is_err());
    }
}

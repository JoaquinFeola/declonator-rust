//! Decides which marked files may really be deleted, and sends them to the Recycle Bin.
//! Never the last copy of a group, and never a file that changed after the scan.

use std::path::{Path, PathBuf};

use crate::scan::{DuplicateGroup, FileEntry};

const TRASH_BATCH: usize = 256;

#[derive(Debug, Default)]
pub struct DeletionPlan {
    pub to_delete: Vec<FileEntry>,
    /// Groups where no unmarked copy is left on disk: nothing of them is deleted.
    pub groups_without_survivor: usize,
    /// Marked files that changed or vanished since the scan: they are kept.
    pub changed: Vec<FileEntry>,
}

impl DeletionPlan {
    pub fn bytes_to_free(&self) -> u64 {
        self.to_delete.iter().map(|file| file.size).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionFailure {
    pub path: PathBuf,
    pub reason: String,
}

/// `marked[g][f]` says whether file `f` of group `g` is marked.
pub fn plan(
    groups: &[DuplicateGroup],
    marked: &[Vec<bool>],
    is_unchanged: impl Fn(&FileEntry) -> bool,
) -> DeletionPlan {
    let mut result = DeletionPlan::default();

    for (group, marks) in groups.iter().zip(marked) {
        let any_marked = marks.iter().any(|&mark| mark);
        if !any_marked {
            continue;
        }

        let has_survivor = group
            .files
            .iter()
            .zip(marks)
            .any(|(file, &mark)| !mark && is_unchanged(file));
        if !has_survivor {
            result.groups_without_survivor += 1;
            continue;
        }

        for (file, &mark) in group.files.iter().zip(marks) {
            if !mark {
                continue;
            }
            if is_unchanged(file) {
                result.to_delete.push(file.clone());
            } else {
                result.changed.push(file.clone());
            }
        }
    }

    result
}

/// True when the file still exists with the size and modification time the scan saw.
pub fn is_unchanged_on_disk(file: &FileEntry) -> bool {
    match std::fs::metadata(&file.path) {
        Ok(metadata) => metadata.is_file() && metadata.len() == file.size && metadata.modified().ok() == file.modified,
        Err(_) => false,
    }
}

/// Sends the files to the Recycle Bin in batches and returns the ones that are still there.
/// On Windows the `trash` crate skips, instead of destroying, anything the Recycle Bin refuses.
pub fn send_to_trash(files: &[FileEntry], progress: impl Fn(usize, usize)) -> Vec<DeletionFailure> {
    let mut failures = Vec::new();
    let total = files.len();

    for (index, batch) in files.chunks(TRASH_BATCH).enumerate() {
        let error = trash::delete_all(batch.iter().map(|file| &file.path)).err();
        for file in batch {
            if still_exists(&file.path) {
                failures.push(DeletionFailure {
                    path: file.path.clone(),
                    reason: error
                        .as_ref()
                        .map_or_else(|| "no se pudo enviar a la Papelera".to_owned(), ToString::to_string),
                });
            }
        }
        progress(((index + 1) * TRASH_BATCH).min(total), total);
    }

    failures
}

fn still_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn file(path: &str) -> FileEntry {
        FileEntry {
            path: PathBuf::from(path),
            size: 10,
            modified: Some(SystemTime::UNIX_EPOCH),
        }
    }

    fn group() -> DuplicateGroup {
        DuplicateGroup {
            size: 10,
            files: vec![file(r"C:\a\x.txt"), file(r"C:\b\x.txt"), file(r"C:\c\x.txt")],
        }
    }

    #[test]
    fn marked_copies_are_deleted_when_one_copy_remains() {
        let result = plan(&[group()], &[vec![false, true, true]], |_| true);

        assert_eq!(result.to_delete, vec![file(r"C:\b\x.txt"), file(r"C:\c\x.txt")]);
        assert_eq!(result.bytes_to_free(), 20);
        assert_eq!(result.groups_without_survivor, 0);
    }

    #[test]
    fn nothing_is_deleted_from_a_group_with_every_copy_marked() {
        let result = plan(&[group()], &[vec![true, true, true]], |_| true);

        assert!(result.to_delete.is_empty());
        assert_eq!(result.groups_without_survivor, 1);
    }

    #[test]
    fn nothing_is_deleted_when_the_unmarked_copy_no_longer_exists() {
        let result = plan(&[group()], &[vec![false, true, true]], |entry| {
            entry.path != Path::new(r"C:\a\x.txt")
        });

        assert!(result.to_delete.is_empty());
        assert_eq!(result.groups_without_survivor, 1);
    }

    #[test]
    fn a_marked_file_that_changed_since_the_scan_is_kept() {
        let result = plan(&[group()], &[vec![false, true, true]], |entry| {
            entry.path != Path::new(r"C:\c\x.txt")
        });

        assert_eq!(result.to_delete, vec![file(r"C:\b\x.txt")]);
        assert_eq!(result.changed, vec![file(r"C:\c\x.txt")]);
    }

    #[test]
    fn unchanged_check_compares_size_and_modification_time() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("file.txt");
        std::fs::write(&path, "hello").unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let seen = FileEntry {
            path: path.clone(),
            size: metadata.len(),
            modified: metadata.modified().ok(),
        };

        let before = is_unchanged_on_disk(&seen);
        std::fs::write(&path, "hello, changed").unwrap();
        let after = is_unchanged_on_disk(&seen);

        assert!(before);
        assert!(!after);
    }
}

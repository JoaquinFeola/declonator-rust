//! Finds files with identical content in three passes, so most files are never read:
//! same size, then same hash of the first 64 KB, then same hash of the whole file.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::SystemTime;

use rayon::prelude::*;
use walkdir::{DirEntry, WalkDir};

/// Bytes hashed in the second pass. A file this size or smaller is fully compared there.
pub const PREFIX_LEN: usize = 64 * 1024;

const LISTING_REPORT_EVERY: usize = 500;
const HASHING_REPORT_EVERY: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

#[derive(Clone, Debug)]
pub struct DuplicateGroup {
    pub size: u64,
    pub files: Vec<FileEntry>,
}

impl DuplicateGroup {
    /// Space freed by keeping a single copy.
    pub fn reclaimable(&self) -> u64 {
        self.size * (self.files.len() as u64).saturating_sub(1)
    }
}

#[derive(Clone, Debug)]
pub struct ScanOptions {
    pub roots: Vec<PathBuf>,
    /// Files smaller than this many bytes are ignored. Empty files are always ignored.
    pub min_size: u64,
    pub include_hidden: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Listing,
    ComparingPrefix,
    ComparingContent,
}

#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub stage: Stage,
    pub done: usize,
    /// Zero while unknown (during listing).
    pub total: usize,
}

#[derive(Debug, Default)]
pub struct ScanResult {
    /// Largest reclaimable space first.
    pub groups: Vec<DuplicateGroup>,
    pub files_scanned: usize,
    /// Candidates that could not be read (locked, deleted or denied during the scan).
    pub unreadable: Vec<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Cancelled;

pub fn scan(
    options: &ScanOptions,
    cancel: &AtomicBool,
    report: &(dyn Fn(Progress) + Sync),
) -> Result<ScanResult, Cancelled> {
    let files = list_files(options, cancel, report)?;
    let files_scanned = files.len();

    let mut by_size: HashMap<u64, Vec<FileEntry>> = HashMap::new();
    for file in files {
        by_size.entry(file.size).or_default().push(file);
    }
    let same_size: Vec<Vec<FileEntry>> = by_size.into_values().filter(|group| group.len() > 1).collect();

    let unreadable = Mutex::new(Vec::new());
    let same_prefix = regroup_by_hash(
        same_size,
        Stage::ComparingPrefix,
        hash_prefix,
        cancel,
        report,
        &unreadable,
    )?;

    let (mut confirmed, need_full): (Vec<DuplicateGroup>, Vec<DuplicateGroup>) = same_prefix
        .into_iter()
        .partition(|group| group.size <= PREFIX_LEN as u64);

    let same_content = regroup_by_hash(
        need_full.into_iter().map(|group| group.files).collect(),
        Stage::ComparingContent,
        hash_content,
        cancel,
        report,
        &unreadable,
    )?;
    confirmed.extend(same_content);

    for group in &mut confirmed {
        group.files.sort_by_cached_key(|file| sort_key(&file.path));
    }
    confirmed.sort_by(|a, b| {
        b.reclaimable()
            .cmp(&a.reclaimable())
            .then_with(|| sort_key(&a.files[0].path).cmp(&sort_key(&b.files[0].path)))
    });

    let mut unreadable = unreadable.into_inner().unwrap_or_default();
    unreadable.sort_by_cached_key(|path| sort_key(path));

    Ok(ScanResult {
        groups: confirmed,
        files_scanned,
        unreadable,
    })
}

fn sort_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn list_files(
    options: &ScanOptions,
    cancel: &AtomicBool,
    report: &(dyn Fn(Progress) + Sync),
) -> Result<Vec<FileEntry>, Cancelled> {
    let min_size = options.min_size.max(1);
    // Overlapping roots (a folder and its parent) must not make a file its own duplicate.
    let mut seen: HashSet<String> = HashSet::new();
    let mut files = Vec::new();

    for root in &options.roots {
        let Ok(root) = std::path::absolute(root) else {
            continue;
        };
        if !root.is_dir() {
            continue;
        }

        let walker = WalkDir::new(&root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| entry.depth() == 0 || !is_skipped(entry, options.include_hidden));

        // Unreadable folders are skipped: the scan covers what it can open.
        for entry in walker.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled);
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.len() < min_size || !seen.insert(sort_key(entry.path())) {
                continue;
            }

            files.push(FileEntry {
                path: entry.into_path(),
                size: metadata.len(),
                modified: metadata.modified().ok(),
            });
            if files.len() % LISTING_REPORT_EVERY == 0 {
                report(Progress { stage: Stage::Listing, done: files.len(), total: 0 });
            }
        }
    }

    report(Progress { stage: Stage::Listing, done: files.len(), total: 0 });
    Ok(files)
}

/// System files and links are never offered; hidden ones only when asked for.
/// Links are skipped so the scan never loops nor reports a link as a copy.
#[cfg(windows)]
fn is_skipped(entry: &DirEntry, include_hidden: bool) -> bool {
    use std::os::windows::fs::MetadataExt;

    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    const REPARSE_POINT: u32 = 0x400;

    let Ok(metadata) = entry.metadata() else {
        return true;
    };
    let attributes = metadata.file_attributes();
    let mut skipped = SYSTEM | REPARSE_POINT;
    if !include_hidden {
        skipped |= HIDDEN;
    }
    attributes & skipped != 0
}

#[cfg(not(windows))]
fn is_skipped(entry: &DirEntry, include_hidden: bool) -> bool {
    entry.path_is_symlink() || (!include_hidden && entry.file_name().to_string_lossy().starts_with('.'))
}

fn regroup_by_hash(
    candidates: Vec<Vec<FileEntry>>,
    stage: Stage,
    hash: fn(&Path) -> io::Result<blake3::Hash>,
    cancel: &AtomicBool,
    report: &(dyn Fn(Progress) + Sync),
    unreadable: &Mutex<Vec<PathBuf>>,
) -> Result<Vec<DuplicateGroup>, Cancelled> {
    let pending: Vec<(usize, FileEntry)> = candidates
        .into_iter()
        .enumerate()
        .flat_map(|(group, files)| files.into_iter().map(move |file| (group, file)))
        .collect();
    let total = pending.len();
    if total == 0 {
        return Ok(Vec::new());
    }

    report(Progress { stage, done: 0, total });
    let done = AtomicUsize::new(0);

    // Parallel per file, not per group: one huge group of same-size files must not run on one thread.
    let hashed: Vec<(usize, FileEntry, blake3::Hash)> = pending
        .into_par_iter()
        .filter_map(|(group, file)| {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let result = hash(&file.path);
            let finished = done.fetch_add(1, Ordering::Relaxed) + 1;
            if finished.is_multiple_of(HASHING_REPORT_EVERY) || finished == total {
                report(Progress { stage, done: finished, total });
            }
            match result {
                Ok(digest) => Some((group, file, digest)),
                Err(_) => {
                    if let Ok(mut list) = unreadable.lock() {
                        list.push(file.path);
                    }
                    None
                }
            }
        })
        .collect();

    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled);
    }

    let mut by_hash: HashMap<(usize, blake3::Hash), Vec<FileEntry>> = HashMap::new();
    for (group, file, digest) in hashed {
        by_hash.entry((group, digest)).or_default().push(file);
    }

    Ok(by_hash
        .into_values()
        .filter(|files| files.len() > 1)
        .map(|files| DuplicateGroup { size: files[0].size, files })
        .collect())
}

fn hash_prefix(path: &Path) -> io::Result<blake3::Hash> {
    let mut file = File::open(path)?;
    let mut buffer = vec![0u8; PREFIX_LEN];
    let mut filled = 0;
    while filled < PREFIX_LEN {
        let read = file.read(&mut buffer[filled..])?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(blake3::hash(&buffer[..filled]))
}

fn hash_content(path: &Path) -> io::Result<blake3::Hash> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(&mut file)?;
    Ok(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const LARGE: usize = 200 * 1024;

    fn write(root: &Path, relative: &str, content: &[u8]) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    fn run(roots: &[&Path]) -> ScanResult {
        run_with(ScanOptions {
            roots: roots.iter().map(|root| root.to_path_buf()).collect(),
            min_size: 1,
            include_hidden: false,
        })
    }

    fn run_with(options: ScanOptions) -> ScanResult {
        scan(&options, &AtomicBool::new(false), &|_| {}).unwrap()
    }

    #[test]
    fn finds_identical_files_in_different_folders() {
        let temp = tempfile::tempdir().unwrap();
        let first = write(temp.path(), "a/photo.jpg", b"same content");
        let second = write(temp.path(), "b/copy of photo.jpg", b"same content");
        write(temp.path(), "c/other.txt", b"different!!!");

        let result = run(&[temp.path()]);

        assert_eq!(result.files_scanned, 3);
        assert_eq!(result.groups.len(), 1);
        let paths: Vec<&PathBuf> = result.groups[0].files.iter().map(|file| &file.path).collect();
        assert_eq!(paths, vec![&first, &second]);
    }

    #[test]
    fn same_size_but_different_content_is_not_a_duplicate() {
        let temp = tempfile::tempdir().unwrap();
        write(temp.path(), "one.txt", b"aaaa");
        write(temp.path(), "two.txt", b"bbbb");

        assert!(run(&[temp.path()]).groups.is_empty());
    }

    #[test]
    fn large_files_that_differ_only_after_the_prefix_are_not_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let original = vec![7u8; LARGE];
        let mut changed_at_end = original.clone();
        *changed_at_end.last_mut().unwrap() = 8;
        write(temp.path(), "original.bin", &original);
        write(temp.path(), "copy.bin", &original);
        write(temp.path(), "changed.bin", &changed_at_end);

        let result = run(&[temp.path()]);

        assert_eq!(result.groups.len(), 1);
        let group = &result.groups[0];
        assert_eq!(group.files.len(), 2);
        assert!(group.files.iter().all(|file| !file.path.ends_with("changed.bin")));
        assert_eq!(group.reclaimable(), LARGE as u64);
    }

    #[test]
    fn overlapping_roots_do_not_report_a_file_as_its_own_duplicate() {
        let temp = tempfile::tempdir().unwrap();
        write(temp.path(), "sub/alone.txt", b"only once");

        let result = run(&[temp.path(), &temp.path().join("sub")]);

        assert!(result.groups.is_empty());
        assert_eq!(result.files_scanned, 1);
    }

    #[test]
    fn empty_and_small_files_are_ignored() {
        let temp = tempfile::tempdir().unwrap();
        write(temp.path(), "empty1.txt", b"");
        write(temp.path(), "empty2.txt", b"");
        write(temp.path(), "small1.txt", b"tiny");
        write(temp.path(), "small2.txt", b"tiny");

        let defaults = run(&[temp.path()]);
        let with_minimum = run_with(ScanOptions {
            roots: vec![temp.path().to_path_buf()],
            min_size: 10,
            include_hidden: false,
        });

        assert_eq!(defaults.groups.len(), 1);
        assert_eq!(defaults.groups[0].size, 4);
        assert!(with_minimum.groups.is_empty());
    }

    #[test]
    fn groups_are_ordered_by_reclaimable_space() {
        let temp = tempfile::tempdir().unwrap();
        write(temp.path(), "s1.txt", b"small");
        write(temp.path(), "s2.txt", b"small");
        write(temp.path(), "big1.bin", &vec![1u8; LARGE]);
        write(temp.path(), "big2.bin", &vec![1u8; LARGE]);

        let sizes: Vec<u64> = run(&[temp.path()]).groups.iter().map(|group| group.size).collect();

        assert_eq!(sizes, vec![LARGE as u64, 5]);
    }

    #[cfg(windows)]
    #[test]
    fn hidden_files_are_skipped_unless_asked_for() {
        let temp = tempfile::tempdir().unwrap();
        write(temp.path(), "visible.txt", b"content");
        let hidden = write(temp.path(), "hidden.txt", b"content");
        let status = std::process::Command::new("attrib")
            .arg("+h")
            .arg(&hidden)
            .status()
            .unwrap();
        assert!(status.success());

        let skipped = run(&[temp.path()]);
        let included = run_with(ScanOptions {
            roots: vec![temp.path().to_path_buf()],
            min_size: 1,
            include_hidden: true,
        });

        assert!(skipped.groups.is_empty());
        assert_eq!(included.groups.len(), 1);
    }

    #[test]
    fn a_missing_root_is_ignored() {
        let temp = tempfile::tempdir().unwrap();
        let result = run(&[&temp.path().join("does-not-exist")]);

        assert!(result.groups.is_empty());
        assert_eq!(result.files_scanned, 0);
    }

    #[test]
    fn cancelling_stops_the_scan() {
        let temp = tempfile::tempdir().unwrap();
        write(temp.path(), "a.txt", b"x");
        let options = ScanOptions {
            roots: vec![temp.path().to_path_buf()],
            min_size: 1,
            include_hidden: false,
        };

        let result = scan(&options, &AtomicBool::new(true), &|_| {});

        assert_eq!(result.unwrap_err(), Cancelled);
    }
}

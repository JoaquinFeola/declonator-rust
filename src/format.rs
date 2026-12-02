//! Text shown to the user: sizes and folders.

use std::path::Path;

const STEP: f64 = 1024.0;
const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];

/// Binary units with Spanish separators: `1.023 B`, `1,5 KB`.
pub fn bytes(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= STEP && unit < UNITS.len() - 1 {
        value /= STEP;
        unit += 1;
    }

    if unit == 0 {
        format!("{} {}", thousands(bytes), UNITS[0])
    } else {
        format!("{} {}", format!("{value:.1}").replace('.', ","), UNITS[unit])
    }
}

/// `12345` → `12.345`.
pub fn thousands(value: impl Into<u64>) -> String {
    let digits = value.into().to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            grouped.push('.');
        }
        grouped.push(digit);
    }
    grouped
}

/// Shortens a folder to the part under the deepest scanned root that contains it, keeping the
/// root's own name: `C:\Users\Ana\Fotos\2024` under root `C:\Users\Ana\Fotos` is `Fotos\2024`.
pub fn folder_under_roots(folder: &Path, roots: &[impl AsRef<Path>]) -> String {
    let root = roots
        .iter()
        .map(AsRef::as_ref)
        .filter(|root| folder.starts_with(root))
        .max_by_key(|root| root.components().count());

    let Some(root) = root else {
        return folder.display().to_string();
    };
    let Some(root_name) = root.file_name() else {
        // A drive root has no name of its own, and its paths are already short.
        return folder.display().to_string();
    };

    let rest = folder.strip_prefix(root).unwrap_or(folder);
    if rest.as_os_str().is_empty() {
        return root_name.to_string_lossy().into_owned();
    }
    Path::new(root_name).join(rest).display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes_with_binary_units() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1.023 B");
        assert_eq!(bytes(1536), "1,5 KB");
        assert_eq!(bytes(5 * 1024 * 1024 * 1024), "5,0 GB");
    }

    #[test]
    fn groups_thousands() {
        assert_eq!(thousands(7u64), "7");
        assert_eq!(thousands(1234567u64), "1.234.567");
    }

    #[cfg(windows)]
    #[test]
    fn shows_the_folder_from_the_scanned_root() {
        let roots = [r"C:\Users\Ana\Fotos"];
        assert_eq!(folder_under_roots(Path::new(r"C:\Users\Ana\Fotos\2024"), &roots), r"Fotos\2024");
        assert_eq!(folder_under_roots(Path::new(r"C:\Users\Ana\Fotos"), &roots), "Fotos");
        assert_eq!(
            folder_under_roots(Path::new(r"C:\Users\Ana\FotosViejas"), &roots),
            r"C:\Users\Ana\FotosViejas"
        );
        assert_eq!(folder_under_roots(Path::new(r"D:\Backup\x"), &[r"D:\"]), r"D:\Backup\x");
    }

    #[cfg(windows)]
    #[test]
    fn the_deepest_matching_root_wins() {
        assert_eq!(folder_under_roots(Path::new(r"C:\a\b\c"), &[r"C:\a", r"C:\a\b"]), r"b\c");
    }
}

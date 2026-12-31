//! Folders on the machine elrio runs on, for the launch form
//! (ARCHITECTURE.md §15): names and sizes, never contents.

use std::path::{Path, PathBuf};

use cas::{Folder, FolderFile};

/// `location` with `~` at its start replaced by the home folder.
pub fn from_home(location: &str) -> String {
    let rest = match location {
        "~" => "",
        l => match l.strip_prefix("~/") {
            Some(rest) => rest,
            None => return location.to_owned(),
        },
    };
    match std::env::home_dir() {
        Some(home) if rest.is_empty() => format!("{}/", home.display()),
        Some(home) => home.join(rest).display().to_string(),
        None => location.to_owned(),
    }
}

/// Lists a folder: its sub-folders and files, at most `max` of each, and how
/// many it left out. Names that start with a dot are not shown, as in a file
/// browser. Blocks on the disk.
pub fn list(location: &str, max: usize) -> Result<Folder, String> {
    let location = from_home(location);
    let dir = Path::new(&location);
    if !dir.is_absolute() {
        return Err(format!(
            "give the whole path of a folder on this computer, such as ~/data/, or an s3:// address, not {location:?}"
        ));
    }
    // Without doubled slashes, so that what is inside is named once.
    let dir: PathBuf = dir.components().collect();
    let cannot = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotADirectory => format!("{} is a file, not a folder", dir.display()),
        _ => format!("cannot list {}: {e}", dir.display()),
    };
    let base = match dir.to_str() {
        Some("/") => "/".to_owned(),
        Some(d) => format!("{d}/"),
        None => return Err(format!("{} is not a readable name", dir.display())),
    };
    let (mut folders, mut names, mut not_listed) = (Vec::new(), Vec::new(), 0);
    for entry in std::fs::read_dir(&dir).map_err(cannot)? {
        let entry = entry.map_err(cannot)?;
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        // A link counts as what it leads to; one that leads nowhere, and
        // what is neither a file nor a folder, can't be an input.
        let kind = match entry.file_type() {
            Ok(t) if t.is_symlink() => std::fs::metadata(entry.path()).map(|m| m.file_type()),
            t => t,
        };
        let Ok(kind) = kind else { continue };
        if !kind.is_dir() && !kind.is_file() {
            continue;
        }
        match name.into_string() {
            Ok(name) if kind.is_dir() => folders.push(format!("{base}{name}/")),
            Ok(name) => names.push(name),
            // The API is JSON, which can't carry such a name.
            Err(_) => not_listed += 1,
        }
    }
    folders.sort_unstable();
    names.sort_unstable();
    not_listed += folders.len().saturating_sub(max) + names.len().saturating_sub(max);
    folders.truncate(max);
    names.truncate(max);
    let files = names
        .into_iter()
        .filter_map(|name| {
            let location = format!("{base}{name}");
            // One deleted since then is left out.
            let size = std::fs::metadata(&location).ok()?.len();
            Some(FolderFile {
                name,
                location,
                size,
            })
        })
        .collect();
    Ok(Folder {
        location: base,
        folders,
        files,
        not_listed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_folder_is_cut_and_the_rest_counted() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..5 {
            std::fs::write(dir.path().join(format!("f{n}")), "x").unwrap();
            std::fs::create_dir(dir.path().join(format!("d{n}"))).unwrap();
        }
        let at = dir.path().display().to_string();
        let f = list(&at, 3).unwrap();
        assert_eq!((f.folders.len(), f.files.len(), f.not_listed), (3, 3, 4));
        assert_eq!(f.files[0].name, "f0");
        assert_eq!(list(&at, usize::MAX).unwrap().not_listed, 0);
    }

    #[test]
    fn doubled_slashes_and_the_top_folder_are_listed_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        let at = dir.path().display();
        assert_eq!(
            list(&format!("{at}//"), 10).unwrap().folders,
            [format!("{at}/a/")]
        );
        let top = list("/", 1000).unwrap();
        assert_eq!(top.location, "/");
        assert!(top.folders.contains(&"/tmp/".to_owned()), "{top:?}");
    }
}

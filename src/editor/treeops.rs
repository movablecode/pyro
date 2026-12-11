//! ed-16b1: the decisions behind the sidebar file-tree operations
//! (new file / new folder, rename, delete).
//!
//! The sidebar rows themselves live in [`super::workspace::Workspace`]; this
//! module holds the fs rules so they are testable without a window: which
//! folder a new entry lands in, whether a typed name is usable, what a
//! delete would really remove (count + total size + target path — the
//! confirm prompt must show all three), and how open state follows a
//! rename. [`super::workspace`] applies the fs calls and keeps tabs,
//! expansion state, and the recent list consistent; the context-menu UI
//! wiring is ed-16b2.

use std::path::{Path, PathBuf};

use super::filetree::is_strict_child;
use super::find_files::fmt_bytes;

/// Stop counting a delete after this many entries (huge folders); the plan
/// then says so instead of lying about the count.
pub const DELETE_SCAN_CAP: usize = 50_000;
/// Recursion guard while sizing a folder for the confirm prompt.
pub const DELETE_MAX_DEPTH: usize = 32;

/// Characters a file name may not contain on Windows — rejected on every
/// platform so a project stays copyable.
const ILLEGAL_CHARS: [char; 7] = ['<', '>', ':', '"', '|', '?', '*'];

/// Names arrive from a text prompt: trim what the user padded with, so
/// " notes.md " creates `notes.md` rather than a name that is a pain to
/// select in any file manager.
pub fn clean_name(raw: &str) -> String {
    raw.trim().to_string()
}

/// Lexical check on ONE path component. Never touches the disk.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Enter a name.".into());
    }
    if name.chars().all(|c| c == '.') {
        return Err("Pick a different name (. and .. are the parent folder).".into());
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err("A name cannot contain / or \\.".into());
    }
    if let Some(bad) = name.chars().find(|c| ILLEGAL_CHARS.contains(c)) {
        return Err(format!("A name cannot contain {bad}."));
    }
    if name.ends_with('.') {
        return Err("A name cannot end with a dot.".into());
    }
    if name.chars().count() > 255 {
        return Err("That name is too long (255 characters max).".into());
    }
    Ok(())
}

/// Full check for creating `name` inside `dir`: usable name, folder still
/// there, nothing of that name in the way. Returns the target path.
pub fn check_new(dir: &Path, raw: &str) -> Result<PathBuf, String> {
    if !dir.is_dir() {
        return Err(format!("{} is not a folder.", dir.display()));
    }
    let name = clean_name(raw);
    check_name(&name)?;
    let target = dir.join(&name);
    if target.symlink_metadata().is_ok() {
        return Err(format!("{name} already exists."));
    }
    Ok(target)
}

/// Full check for renaming `path` to `new_name` in place. Renaming to the
/// name it already has is a no-op (returns the same path), a collision
/// with a sibling is refused.
pub fn check_rename(path: &Path, raw: &str) -> Result<PathBuf, String> {
    let dir = path
        .parent()
        .ok_or_else(|| "Cannot rename this entry (no parent folder).".to_string())?;
    let name = clean_name(raw);
    check_name(&name)?;
    let target = dir.join(&name);
    if target == path {
        return Ok(target);
    }
    if target.symlink_metadata().is_ok() {
        return Err(format!("{} already exists.", target.file_name().unwrap_or_default().to_string_lossy()));
    }
    Ok(target)
}

fn io_err(verb: &str, target: &Path, e: std::io::Error) -> String {
    let name = target
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| target.display().to_string());
    format!("Could not {verb} {name}: {e}")
}

/// Create an empty file (fails instead of touching an existing entry).
pub fn create_file(dir: &Path, raw: &str) -> Result<PathBuf, String> {
    let target = check_new(dir, raw)?;
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&target)
        .map_err(|e| io_err("create", &target, e))?;
    Ok(target)
}

/// Create a folder (fails when the name is taken).
pub fn create_dir(dir: &Path, raw: &str) -> Result<PathBuf, String> {
    let target = check_new(dir, raw)?;
    std::fs::create_dir(&target).map_err(|e| io_err("create", &target, e))?;
    Ok(target)
}

/// Validate and perform a rename; returns the NEW path (the same path when
/// the name did not change).
pub fn rename(path: &Path, raw: &str) -> Result<PathBuf, String> {
    let target = check_rename(path, raw)?;
    if target == path {
        return Ok(target);
    }
    std::fs::rename(path, &target).map_err(|e| io_err("rename", path, e))?;
    Ok(target)
}

/// What a delete would remove, so the prompt can state count + total size +
/// target path before anything is written to disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletePlan {
    pub target: PathBuf,
    /// Target itself is a real folder (a symlink to one is NOT: only the
    /// link is deleted).
    pub is_dir: bool,
    /// Files inside the target (0 for a file delete, where the target is
    /// the one file).
    pub files: usize,
    /// Sub-folders inside the target.
    pub dirs: usize,
    /// Total size in bytes (folder sizes themselves excluded — the payload
    /// the user actually loses).
    pub bytes: u64,
    /// Counting stopped at [`DELETE_SCAN_CAP`]; the numbers are a floor.
    pub truncated: bool,
}

impl DeletePlan {
    pub fn is_empty_dir(&self) -> bool {
        self.is_dir && self.files == 0 && self.dirs == 0
    }

    /// The confirm line: every destructive op shows count + total size +
    /// target path, default No.
    pub fn confirm_text(&self) -> String {
        let name = self
            .target
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.target.display().to_string());
        let size = fmt_bytes(self.bytes);
        let more = if self.truncated {
            format!(" (counted the first {} entries)", DELETE_SCAN_CAP)
        } else {
            String::new()
        };
        if !self.is_dir {
            format!(
                "Delete file {name} ({size}) at {}? [y/N]{more}",
                self.target.display()
            )
        } else if self.is_empty_dir() {
            format!(
                "Delete empty folder {name} at {}? [y/N]{more}",
                self.target.display()
            )
        } else {
            format!(
                "Delete {} file{} in {} folder{} ({size}) at {}? [y/N]{more}",
                self.files,
                if self.files == 1 { "" } else { "s" },
                self.dirs,
                if self.dirs == 1 { "" } else { "s" },
                self.target.display(),
            )
        }
    }
}

/// `path` is `ancestor` itself or strictly under it.
pub fn is_under(ancestor: &Path, path: &Path) -> bool {
    path == ancestor || is_strict_child(path, ancestor)
}

/// Follow a rename through saved state: `None` when `path` is unaffected,
/// the new location when it is `old` or lives under it. Component-based,
/// so renaming `/w/b` never rewrites `/w/bc/x`.
pub fn remap_path(old: &Path, new: &Path, path: &Path) -> Option<PathBuf> {
    if path == old {
        return Some(new.to_path_buf());
    }
    let rel = path.strip_prefix(old).ok()?;
    // `path == old` was handled above; an empty rel means a non-prefix.
    rel.components().next()?;
    Some(new.join(rel))
}

/// Size/count `path` for the delete prompt. Project folders are refused:
/// they leave the project through Remove Folder, never from disk.
pub fn plan_delete(roots: &[PathBuf], path: &Path) -> Result<DeletePlan, String> {
    plan_delete_limited(roots, path, DELETE_SCAN_CAP)
}

fn plan_delete_limited(roots: &[PathBuf], path: &Path, cap: usize) -> Result<DeletePlan, String> {
    if roots.iter().any(|r| r == path) {
        return Err(
            "Project folders are removed with Remove Folder, never deleted from disk.".into(),
        );
    }
    // A symlink is deleted as a link, so its target never counts.
    let meta = path
        .symlink_metadata()
        .map_err(|_| format!("Nothing exists at {}.", path.display()))?;
    if !meta.is_dir() {
        return Ok(DeletePlan {
            target: path.to_path_buf(),
            is_dir: false,
            files: 1,
            dirs: 0,
            bytes: meta.len(),
            truncated: false,
        });
    }
    let mut files = 0_usize;
    let mut dirs = 0_usize;
    let mut bytes = 0_u64;
    let mut truncated = false;
    let mut stack: Vec<(PathBuf, usize)> = vec![(path.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if files + dirs >= cap {
                truncated = true;
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                dirs += 1;
                if depth + 1 < DELETE_MAX_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
            } else {
                files += 1;
                bytes += entry
                    .metadata()
                    .map(|m| m.len())
                    .unwrap_or(0);
            }
        }
        if truncated {
            break;
        }
    }
    Ok(DeletePlan {
        target: path.to_path_buf(),
        is_dir: true,
        files,
        dirs,
        bytes,
        truncated,
    })
}

/// Perform a planned delete (the caller must have confirmed it first).
pub fn apply_delete(plan: &DeletePlan) -> Result<(), String> {
    let Ok(meta) = plan.target.symlink_metadata() else {
        return Ok(()); // already gone: nothing to do
    };
    let outcome = if meta.is_dir() {
        std::fs::remove_dir_all(&plan.target)
    } else {
        std::fs::remove_file(&plan.target)
    };
    match outcome {
        Ok(()) => Ok(()),
        Err(e) => Err(io_err("delete", &plan.target, e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pyro_treeops_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn names_are_trimmed_then_checked_as_one_component() {
        assert_eq!(clean_name("  notes.md  "), "notes.md");
        assert!(check_name("notes.md").is_ok());
        assert!(check_name(".hidden").is_ok());
        assert!(check_name("한글 노트.txt").is_ok());
        assert!(check_name("").is_err(), "empty");
        assert!(check_name(".").is_err(), "self");
        assert!(check_name("..").is_err(), "parent");
        assert!(check_name("...").is_err(), "dots only");
        assert!(check_name("src/new.rs").is_err(), "separator");
        assert!(check_name("src\\new.rs").is_err(), "windows separator");
        assert!(check_name("a:b").is_err(), "drive colon");
        assert!(check_name("a*b").is_err(), "glob");
        assert!(check_name("tail.").is_err(), "trailing dot");
        assert!(check_name(&"a".repeat(300)).is_err(), "too long");
    }

    #[test]
    fn check_new_refuses_collisions_and_missing_folders() {
        let d = tmp("new");
        std::fs::write(d.join("here.txt"), "x").unwrap();
        assert_eq!(check_new(&d, "here.txt").unwrap_err(), "here.txt already exists.");
        // Symlink/hidden names collide too, and the typed padding is gone.
        assert_eq!(check_new(&d, "  here.txt ").unwrap_err(), "here.txt already exists.");
        assert_eq!(check_new(&d, "there.txt").unwrap(), d.join("there.txt"));
        assert!(check_new(&d, "a/b").is_err());
        let missing = d.join("nope");
        assert!(check_new(&missing, "x.txt").is_err(), "target folder must exist");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn rename_same_name_is_a_noop_and_siblings_never_get_clobbered() {
        let d = tmp("rename");
        std::fs::write(d.join("a.txt"), "1").unwrap();
        std::fs::write(d.join("b.txt"), "2").unwrap();
        let a = d.join("a.txt");
        assert_eq!(check_rename(&a, "a.txt").unwrap(), a, "same name = no-op");
        assert_eq!(check_rename(&a, " a.txt ").unwrap(), a, "trim then same name");
        assert_eq!(
            check_rename(&a, "b.txt").unwrap_err(),
            "b.txt already exists."
        );
        assert_eq!(check_rename(&a, "c.txt").unwrap(), d.join("c.txt"));
        assert!(check_rename(&a, "").is_err());
        assert!(check_rename(&a, "../escape").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn create_and_rename_touch_the_disk_as_planned() {
        let d = tmp("create_rename");
        let f = create_file(&d, "new.txt").unwrap();
        assert!(f.is_file());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "");
        assert!(create_file(&d, "new.txt").is_err(), "never overwrites");
        let dir = create_dir(&d, "sub dir").unwrap();
        assert!(dir.is_dir());
        assert!(create_dir(&d, "sub dir").is_err(), "never merges");
        // Renaming a folder with a file inside moves the file.
        std::fs::write(dir.join("inner.md"), "hi").unwrap();
        let moved = rename(&dir, "sub2").unwrap();
        assert_eq!(moved, d.join("sub2"));
        assert!(!dir.exists());
        assert_eq!(std::fs::read_to_string(moved.join("inner.md")).unwrap(), "hi");
        // A rename onto an existing entry is refused BEFORE any fs call.
        assert!(rename(&moved, "new.txt").is_err());
        assert!(moved.exists(), "refused rename wrote nothing");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// root/one.txt(3) two.txt(7) sub/a.txt(5) sub/deep/b.txt(11)
    fn fixture(tag: &str) -> PathBuf {
        let d = tmp(&format!("plan_{tag}"));
        std::fs::write(d.join("one.txt"), "aaa").unwrap();
        std::fs::write(d.join("two.txt"), "aaaaaaa").unwrap();
        std::fs::create_dir_all(d.join("sub/deep")).unwrap();
        std::fs::write(d.join("sub/a.txt"), "aaaaa").unwrap();
        std::fs::write(d.join("sub/deep/b.txt"), "aaaaaaaaaaa").unwrap();
        d
    }

    #[test]
    fn plan_counts_files_folders_and_bytes() {
        let d = fixture("counts");
        let plan = plan_delete(&[], &d).unwrap();
        assert!(plan.is_dir);
        assert_eq!((plan.files, plan.dirs, plan.bytes), (4, 2, 26));
        assert!(!plan.truncated);
        // One file: the target is the file itself.
        let f = plan_delete(&[], &d.join("one.txt")).unwrap();
        assert!(!f.is_dir);
        assert_eq!((f.files, f.dirs, f.bytes), (1, 0, 3));
        // A folder with one nested folder.
        let sub = plan_delete(&[], &d.join("sub")).unwrap();
        assert_eq!((sub.files, sub.dirs, sub.bytes), (2, 1, 16));
        // Empty folder says so.
        let empty = d.join("empty");
        std::fs::create_dir(&empty).unwrap();
        let e = plan_delete(&[], &empty).unwrap();
        assert!(e.is_empty_dir());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn plan_confirm_text_shows_count_size_and_target() {
        let d = fixture("text");
        let dir = plan_delete(&[], &d.join("sub")).unwrap();
        let text = dir.confirm_text();
        assert!(text.starts_with("Delete 2 files in 1 folder (16 B) at "), "{text}");
        assert!(text.contains(&d.join("sub").display().to_string()), "{text}");
        assert!(text.ends_with("? [y/N]"), "default No: {text}");
        let file = plan_delete(&[], &d.join("one.txt")).unwrap();
        let text = file.confirm_text();
        assert!(text.starts_with("Delete file one.txt (3 B) at "), "{text}");
        assert!(text.contains("? [y/N]"), "{text}");
        std::fs::create_dir(d.join("e")).unwrap();
        let empty = plan_delete(&[], &d.join("e")).unwrap();
        assert!(
            empty.confirm_text().starts_with("Delete empty folder e at "),
            "{}",
            empty.confirm_text()
        );
        // A capped count admits it instead of understating quietly.
        let capped = plan_delete_limited(&[], &d, 2).unwrap();
        assert!(capped.truncated);
        assert!(capped.confirm_text().contains("counted the first 50000 entries"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn plan_refuses_project_roots_and_missing_paths() {
        let d = fixture("roots");
        let err = plan_delete(&[d.clone()], &d).unwrap_err();
        assert!(err.contains("Remove Folder"), "{err}");
        assert!(d.exists(), "a root is never deleted by planning");
        assert!(plan_delete(&[], &d.join("gone.txt")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn apply_deletes_files_and_whole_trees() {
        let d = fixture("apply");
        let file_plan = plan_delete(&[], &d.join("one.txt")).unwrap();
        apply_delete(&file_plan).unwrap();
        assert!(!d.join("one.txt").exists());
        assert!(d.join("two.txt").exists(), "only the planned entry goes");
        // Deleting twice is not an error (the entry is already gone).
        apply_delete(&file_plan).unwrap();
        let dir_plan = plan_delete(&[], &d.join("sub")).unwrap();
        apply_delete(&dir_plan).unwrap();
        assert!(!d.join("sub").exists());
        assert!(d.join("two.txt").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn remap_path_follows_parents_and_ignores_lookalikes() {
        let (old, new) = (PathBuf::from("/w/src"), PathBuf::from("/w/code"));
        assert_eq!(remap_path(&old, &new, &old), Some(new.clone()));
        assert_eq!(
            remap_path(&old, &new, &PathBuf::from("/w/src/deep/x.rs")),
            Some(PathBuf::from("/w/code/deep/x.rs"))
        );
        // Prefix look-alikes are different folders.
        assert_eq!(remap_path(&old, &new, &PathBuf::from("/w/src2/x.rs")), None);
        assert_eq!(remap_path(&old, &new, &PathBuf::from("/w")), None);
        assert!(is_under(&old, &old));
        assert!(is_under(&old, &PathBuf::from("/w/src/a.rs")));
        assert!(!is_under(&old, &PathBuf::from("/w/src2/a.rs")));
    }
}

//! File ▸ Recent Projects: the last opened or saved `.vproj` files.
//!
//! The list is a JSON array in
//! `~/Library/Application Support/Whiplash/recent-projects.json` (or
//! `$WHIPLASH_RECENT`). One task owns it, so changes are applied in order and
//! the file is read and written off the UI thread. Every change re-reads the
//! file first, so several running instances don't drop each other's entries.

use std::path::{Path, PathBuf};

use gpui::*;

const MAX_ENTRIES: usize = 10;

/// Opens one entry of the Recent Projects menu.
#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = whiplash, no_json)]
pub struct OpenRecent {
    pub path: PathBuf,
}

// `NoRecentProjects` has no handler, so the menu shows it greyed out.
actions!(whiplash, [ClearRecent, NoRecentProjects]);

enum Change {
    Load,
    Add(PathBuf),
    Remove(PathBuf),
    Clear,
}

struct Recent(async_channel::Sender<Change>);

impl Global for Recent {}

/// Loads the list and rebuilds the menu bar with `menus` whenever it changes.
pub fn init(menus: fn(&[PathBuf]) -> Vec<Menu>, cx: &mut App) {
    let (tx, rx) = async_channel::unbounded();
    let _ = tx.try_send(Change::Load);
    cx.set_global(Recent(tx));
    cx.set_menus(menus(&[]));

    let file = store_path();
    cx.spawn(async move |cx| {
        while let Ok(change) = rx.recv().await {
            let file = file.clone();
            let list = cx
                .background_executor()
                .spawn(async move { update_file(file.as_deref(), change) })
                .await;
            if cx.update(|cx| cx.set_menus(menus(&list))).is_err() {
                break;
            }
        }
    })
    .detach();
}

/// Puts a project that was just opened or saved at the top of the list.
pub fn add(path: &Path, cx: &App) {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    send(Change::Add(path), cx);
}

/// Drops an entry, e.g. a project file that no longer exists.
pub fn remove(path: &Path, cx: &App) {
    send(Change::Remove(path.to_path_buf()), cx);
}

pub fn clear(cx: &App) {
    send(Change::Clear, cx);
}

fn send(change: Change, cx: &App) {
    let _ = cx.global::<Recent>().0.try_send(change);
}

/// The submenu's items, newest first.
pub fn menu_items(list: &[PathBuf]) -> Vec<MenuItem> {
    if list.is_empty() {
        return vec![MenuItem::action("No Recent Projects", NoRecentProjects)];
    }
    let mut items: Vec<MenuItem> = list
        .iter()
        .zip(labels(list))
        .map(|(path, label)| MenuItem::action(label, OpenRecent { path: path.clone() }))
        .collect();
    items.push(MenuItem::separator());
    items.push(MenuItem::action("Clear Menu", ClearRecent));
    items
}

/// File names, with the folder added where two entries share a name.
fn labels(list: &[PathBuf]) -> Vec<String> {
    list.iter()
        .map(|path| {
            let Some(name) = path.file_name() else {
                return path.display().to_string();
            };
            let shared = list.iter().filter(|p| p.file_name() == Some(name)).count() > 1;
            let name = name.to_string_lossy();
            match path.parent() {
                Some(dir) if shared => format!("{name} — {}", dir.display()),
                _ => name.into_owned(),
            }
        })
        .collect()
}

fn store_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("WHIPLASH_RECENT").filter(|p| !p.is_empty()) {
        return Some(p.into());
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(home.join("Library/Application Support/Whiplash/recent-projects.json"))
}

/// Applies `change` to the stored list and returns the new list. A missing or
/// unreadable file counts as an empty list.
fn update_file(file: Option<&Path>, change: Change) -> Vec<PathBuf> {
    let mut list: Vec<PathBuf> = file
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    match change {
        Change::Load => return list,
        Change::Add(path) => {
            list.retain(|p| *p != path);
            list.insert(0, path);
            list.truncate(MAX_ENTRIES);
        }
        Change::Remove(path) => list.retain(|p| *p != path),
        Change::Clear => list.clear(),
    }
    if let Some(file) = file {
        let written = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| serde_json::to_vec_pretty(&list).map_err(Into::into))
            .and_then(|json| std::fs::write(file, json));
        if let Err(e) = written {
            eprintln!("recent projects: cannot write {}: {e}", file.display());
        }
    }
    list
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's `test` macro would replace the built-in one.
    use super::{Change, MAX_ENTRIES, PathBuf, labels, update_file};

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn stores_newest_first_without_duplicates_up_to_the_limit() {
        let dir = std::env::temp_dir().join(format!("whiplash-recent-{}", std::process::id()));
        let file = dir.join("nested/recent.json");
        let file = Some(file.as_path());
        let add = |p: &str| update_file(file, Change::Add(p.into()));

        assert!(update_file(file, Change::Load).is_empty());
        add("/a.vproj");
        add("/b.vproj");
        assert_eq!(add("/a.vproj"), paths(&["/a.vproj", "/b.vproj"]));
        assert_eq!(update_file(file, Change::Load), paths(&["/a.vproj", "/b.vproj"]));
        assert_eq!(
            update_file(file, Change::Remove("/a.vproj".into())),
            paths(&["/b.vproj"])
        );
        for i in 0..MAX_ENTRIES + 3 {
            add(&format!("/{i}.vproj"));
        }
        assert_eq!(update_file(file, Change::Load).len(), MAX_ENTRIES);
        assert!(update_file(file, Change::Clear).is_empty());
        assert!(update_file(file, Change::Load).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn labels_add_the_folder_only_for_shared_names() {
        assert_eq!(
            labels(&paths(&["/x/cut.vproj", "/y/cut.vproj", "/y/intro.vproj"])),
            ["cut.vproj — /x", "cut.vproj — /y", "intro.vproj"]
        );
    }
}

#![allow(dead_code)]
use std::collections::{HashMap, HashSet};
use std::path::Path;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use uuid::Uuid;

use crate::app_db::{self, open_conn};
use crate::models::ProfileRecord;

pub const MAX_FOLDER_DEPTH: usize = 5;
pub const ERR_CYCLE_OR_DEPTH: &str = "Folder hierarchy cannot contain cycles or exceed depth 5";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProfileFolder {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    pub sort_order: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProfileFolderNode {
    pub folder: ProfileFolder,
    pub children: Vec<ProfileFolderNode>,
    pub profiles: Vec<ProfileRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProfileTree {
    pub root_folders: Vec<ProfileFolderNode>,
    pub root_profiles: Vec<ProfileRecord>,
    pub total_profiles: usize,
    pub all_tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderCreateInput {
    pub name: String,
    pub parent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderRenameInput {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FolderMoveInput {
    pub id: String,
    pub new_parent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProfileSetTagsInput {
    pub profile_id: String,
    pub tags: Vec<String>,
}

impl ProfileTree {
    pub fn build(
        folders: Vec<ProfileFolder>,
        profiles: Vec<ProfileRecord>,
        all_tags: Vec<String>,
    ) -> Self {
        let total_profiles = profiles.len();

        // 1. Group profiles by folder_id
        let mut profiles_by_folder: HashMap<String, Vec<ProfileRecord>> = HashMap::new();
        let mut root_profiles: Vec<ProfileRecord> = Vec::new();

        let folder_id_set: HashSet<String> = folders.iter().map(|f| f.id.clone()).collect();

        for prof in profiles {
            if let Some(ref fid) = prof.folder_id {
                if folder_id_set.contains(fid) {
                    profiles_by_folder
                        .entry(fid.clone())
                        .or_default()
                        .push(prof);
                    continue;
                }
            }
            root_profiles.push(prof);
        }

        // 2. Build folder children mapping
        let mut children_map: HashMap<Option<String>, Vec<ProfileFolder>> = HashMap::new();
        for f in folders {
            children_map.entry(f.parent_id.clone()).or_default().push(f);
        }

        // Sort all children lists by sort_order, then name
        for list in children_map.values_mut() {
            list.sort_by(|a, b| {
                a.sort_order
                    .cmp(&b.sort_order)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
        }

        // 3. Recursive tree constructor
        fn build_node(
            folder: ProfileFolder,
            children_map: &HashMap<Option<String>, Vec<ProfileFolder>>,
            profiles_by_folder: &mut HashMap<String, Vec<ProfileRecord>>,
        ) -> ProfileFolderNode {
            let mut my_profiles = profiles_by_folder.remove(&folder.id).unwrap_or_default();
            my_profiles.sort_by_key(|a| a.name.to_lowercase());

            let sub_folders = children_map.get(&Some(folder.id.clone())).cloned().unwrap_or_default();
            let mut children = Vec::with_capacity(sub_folders.len());
            for child_folder in sub_folders {
                children.push(build_node(child_folder, children_map, profiles_by_folder));
            }

            ProfileFolderNode {
                folder,
                children,
                profiles: my_profiles,
            }
        }

        let root_folder_items = children_map.get(&None).cloned().unwrap_or_default();
        let mut root_folders = Vec::with_capacity(root_folder_items.len());
        for rf in root_folder_items {
            root_folders.push(build_node(rf, &children_map, &mut profiles_by_folder));
        }

        // Any orphaned folders that had an invalid parent_id should be recovered as roots
        for (parent_opt, orphans) in &children_map {
            if parent_opt.as_ref().is_some_and(|pid| !folder_id_set.contains(pid)) {
                for orphan in orphans {
                    root_folders.push(build_node(orphan.clone(), &children_map, &mut profiles_by_folder));
                }
            }
        }
        // Folders that contain each other (a damaged backup) are in no tree; their connections must not disappear.
        root_profiles.extend(profiles_by_folder.into_values().flatten());
        root_profiles.sort_by_key(|a| a.name.to_lowercase());

        ProfileTree {
            root_folders,
            root_profiles,
            total_profiles,
            all_tags,
        }
    }
}

// ── Database Schema Migration ──────────────────────────────────────────────────

pub fn migrate_profile_folders_and_tags(conn: &Connection) -> Result<(), String> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS profile_folders (
          id TEXT PRIMARY KEY,
          name TEXT NOT NULL,
          parent_id TEXT,
          sort_order INTEGER NOT NULL DEFAULT 0,
          created_at INTEGER NOT NULL,
          FOREIGN KEY (parent_id) REFERENCES profile_folders(id) ON DELETE SET NULL
        );

        CREATE TABLE IF NOT EXISTS profile_tags (
          profile_id TEXT NOT NULL,
          tag TEXT NOT NULL,
          PRIMARY KEY (profile_id, tag),
          FOREIGN KEY (profile_id) REFERENCES profiles(id) ON DELETE CASCADE
        );

        CREATE INDEX IF NOT EXISTS idx_profile_tags_tag ON profile_tags(tag);
        CREATE INDEX IF NOT EXISTS idx_profile_tags_prof ON profile_tags(profile_id);
        CREATE INDEX IF NOT EXISTS idx_profile_folders_parent ON profile_folders(parent_id);
        "#,
    )
    .map_err(|e| e.to_string())?;

    let profiles_exist: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='profiles')",
            [],
            |r| r.get(0),
        )
        .unwrap_or(false);

    if profiles_exist {
        app_db::ensure_optional_column(
            conn,
            "profiles",
            "folder_id TEXT REFERENCES profile_folders(id) ON DELETE SET NULL",
        )?;
    }

    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);
    if version < 2 {
        conn.execute_batch("PRAGMA user_version = 2;")
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

// ── Validation: Cycle Detection & Max Depth 5 ──────────────────────────────────

/// Computes the depth of an existing folder in the DB (root = 1).
pub fn folder_depth(conn: &Connection, folder_id: &str) -> Result<usize, String> {
    let mut current_id = Some(folder_id.to_string());
    let mut depth = 0;
    let mut visited = HashSet::new();

    while let Some(id) = current_id {
        if !visited.insert(id.clone()) {
            return Err(ERR_CYCLE_OR_DEPTH.to_string());
        }
        depth += 1;
        let parent: Option<String> = conn
            .query_row(
                "SELECT parent_id FROM profile_folders WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();
        current_id = parent;
    }

    Ok(depth)
}

/// Computes the maximum height of the subtree rooted at `folder_id` (leaf node = 1).
pub fn subtree_height(conn: &Connection, folder_id: &str) -> Result<usize, String> {
    let mut stmt = conn
        .prepare("SELECT id FROM profile_folders WHERE parent_id = ?1")
        .map_err(|e| e.to_string())?;
    let child_ids: Vec<String> = stmt
        .query_map(params![folder_id], |r| r.get(0))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();

    if child_ids.is_empty() {
        return Ok(1);
    }

    let mut max_child_height = 0;
    for cid in child_ids {
        let h = subtree_height(conn, &cid)?;
        if h > max_child_height {
            max_child_height = h;
        }
    }

    Ok(1 + max_child_height)
}

/// Checks if `descendant_id` is a descendant of `folder_id` (or equal).
pub fn is_descendant(conn: &Connection, folder_id: &str, target_id: &str) -> Result<bool, String> {
    if folder_id == target_id {
        return Ok(true);
    }
    let mut current_id = Some(target_id.to_string());
    let mut visited = HashSet::new();

    while let Some(id) = current_id {
        if id == folder_id {
            return Ok(true);
        }
        if !visited.insert(id.clone()) {
            return Err(ERR_CYCLE_OR_DEPTH.to_string());
        }
        let parent: Option<String> = conn
            .query_row(
                "SELECT parent_id FROM profile_folders WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();
        current_id = parent;
    }

    Ok(false)
}

/// Validates that creating or moving a folder satisfies depth <= 5 and no cycles.
pub fn validate_folder_hierarchy(
    conn: &Connection,
    folder_id: Option<&str>,
    new_parent_id: Option<&str>,
) -> Result<(), String> {
    let parent_depth = if let Some(pid) = new_parent_id {
        // Parent must exist
        let exists: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM profile_folders WHERE id = ?1)",
                params![pid],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !exists {
            return Err(format!("Parent folder '{pid}' does not exist"));
        }

        // Cycle check: if moving an existing folder, new_parent cannot be itself or any descendant
        if let Some(fid) = folder_id {
            if is_descendant(conn, fid, pid)? {
                return Err(ERR_CYCLE_OR_DEPTH.to_string());
            }
        }

        folder_depth(conn, pid)?
    } else {
        0 // root has 0 parents above it
    };

    let item_height = if let Some(fid) = folder_id {
        subtree_height(conn, fid)?
    } else {
        1 // New single node
    };

    if parent_depth + item_height > MAX_FOLDER_DEPTH {
        return Err(ERR_CYCLE_OR_DEPTH.to_string());
    }

    Ok(())
}

// ── CRUD Operations ────────────────────────────────────────────────────────────

pub fn folder_create(
    db_path: &Path,
    name: &str,
    parent_id: Option<&str>,
) -> Result<ProfileFolder, String> {
    let conn = open_conn(db_path)?;
    migrate_profile_folders_and_tags(&conn)?;

    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Folder name cannot be empty".to_string());
    }

    validate_folder_hierarchy(&conn, None, parent_id)?;

    let id = Uuid::new_v4().to_string();
    let now = chrono::Utc::now().timestamp_millis();

    let sort_order: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM profile_folders WHERE parent_id IS ?1",
            params![parent_id],
            |r| r.get(0),
        )
        .unwrap_or(0);

    conn.execute(
        "INSERT INTO profile_folders (id, name, parent_id, sort_order, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, clean_name, parent_id, sort_order, now],
    )
    .map_err(|e| e.to_string())?;

    Ok(ProfileFolder {
        id,
        name: clean_name.to_string(),
        parent_id: parent_id.map(String::from),
        sort_order,
        created_at: now,
    })
}

pub fn folder_rename(db_path: &Path, id: &str, name: &str) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Folder name cannot be empty".to_string());
    }
    let rows = conn
        .execute(
            "UPDATE profile_folders SET name = ?1 WHERE id = ?2",
            params![clean_name, id],
        )
        .map_err(|e| e.to_string())?;
    if rows == 0 {
        return Err(format!("Folder '{id}' not found"));
    }
    Ok(())
}

pub fn folder_move(db_path: &Path, id: &str, new_parent_id: Option<&str>) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    validate_folder_hierarchy(&conn, Some(id), new_parent_id)?;

    let rows = conn
        .execute(
            "UPDATE profile_folders SET parent_id = ?1 WHERE id = ?2",
            params![new_parent_id, id],
        )
        .map_err(|e| e.to_string())?;
    if rows == 0 {
        return Err(format!("Folder '{id}' not found"));
    }
    Ok(())
}

pub fn folder_delete(db_path: &Path, id: &str) -> Result<(), String> {
    let conn = open_conn(db_path)?;

    // Fetch the folder's parent
    let parent_id: Option<String> = conn
        .query_row(
            "SELECT parent_id FROM profile_folders WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .flatten();

    // 1. Re-parent child folders to grandparent (or root/None)
    conn.execute(
        "UPDATE profile_folders SET parent_id = ?1 WHERE parent_id = ?2",
        params![parent_id, id],
    )
    .map_err(|e| e.to_string())?;

    // 2. Set child profiles folder_id to NULL (moves to root)
    conn.execute(
        "UPDATE profiles SET folder_id = NULL WHERE folder_id = ?1",
        params![id],
    )
    .map_err(|e| e.to_string())?;

    // 3. Delete the folder itself
    conn.execute("DELETE FROM profile_folders WHERE id = ?1", params![id])
        .map_err(|e| e.to_string())?;

    Ok(())
}

// ── Tags Management ────────────────────────────────────────────────────────────

pub fn profile_set_tags(db_path: &Path, profile_id: &str, tags: &[String]) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    migrate_profile_folders_and_tags(&conn)?;

    conn.execute(
        "DELETE FROM profile_tags WHERE profile_id = ?1",
        params![profile_id],
    )
    .map_err(|e| e.to_string())?;

    let mut stmt = conn
        .prepare("INSERT OR IGNORE INTO profile_tags (profile_id, tag) VALUES (?1, ?2)")
        .map_err(|e| e.to_string())?;

    for raw_tag in tags {
        let t = raw_tag.trim().to_lowercase();
        if !t.is_empty() {
            stmt.execute(params![profile_id, t])
                .map_err(|e| e.to_string())?;
        }
    }

    Ok(())
}

pub fn profile_get_tags(db_path: &Path, profile_id: &str) -> Result<Vec<String>, String> {
    let conn = open_conn(db_path)?;
    migrate_profile_folders_and_tags(&conn)?;

    let mut stmt = conn
        .prepare("SELECT tag FROM profile_tags WHERE profile_id = ?1 ORDER BY tag ASC")
        .map_err(|e| e.to_string())?;
    let tags = stmt
        .query_map(params![profile_id], |r| r.get(0))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();

    Ok(tags)
}

pub fn tags_list(db_path: &Path) -> Result<Vec<String>, String> {
    let conn = open_conn(db_path)?;
    migrate_profile_folders_and_tags(&conn)?;

    let mut stmt = conn
        .prepare("SELECT DISTINCT tag FROM profile_tags ORDER BY tag ASC")
        .map_err(|e| e.to_string())?;
    let tags = stmt
        .query_map([], |r| r.get(0))
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();

    Ok(tags)
}

pub fn search_profiles_by_tags(
    db_path: &Path,
    tags: &[String],
    match_all: bool,
) -> Result<Vec<ProfileRecord>, String> {
    let clean_tags: Vec<String> = tags
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    if clean_tags.is_empty() {
        return app_db::list_profiles(db_path);
    }

    let all_profiles = app_db::list_profiles(db_path)?;
    let mut matching_profiles = Vec::new();

    for prof in all_profiles {
        let prof_tags: HashSet<String> = prof.tags.clone().unwrap_or_default().into_iter().collect();
        let matches = if match_all {
            clean_tags.iter().all(|t| prof_tags.contains(t))
        } else {
            clean_tags.iter().any(|t| prof_tags.contains(t))
        };
        if matches {
            matching_profiles.push(prof);
        }
    }

    Ok(matching_profiles)
}

pub fn folders_list(db_path: &Path) -> Result<Vec<ProfileFolder>, String> {
    let conn = open_conn(db_path)?;
    migrate_profile_folders_and_tags(&conn)?;
    let mut stmt = conn
        .prepare("SELECT id, name, parent_id, sort_order, created_at FROM profile_folders ORDER BY sort_order ASC, name ASC")
        .map_err(|e| e.to_string())?;
    let rows: Vec<ProfileFolder> = stmt
        .query_map([], |r| {
            Ok(ProfileFolder {
                id: r.get(0)?,
                name: r.get(1)?,
                parent_id: r.get(2)?,
                sort_order: r.get(3)?,
                created_at: r.get(4)?,
            })
        })
        .map_err(|e| e.to_string())?
        .filter_map(Result::ok)
        .collect();
    Ok(rows)
}

pub fn profile_set_folder(db_path: &Path, profile_id: &str, folder_id: Option<&str>) -> Result<(), String> {
    let conn = open_conn(db_path)?;
    migrate_profile_folders_and_tags(&conn)?;
    conn.execute(
        "UPDATE profiles SET folder_id = ?1 WHERE id = ?2",
        rusqlite::params![folder_id, profile_id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub fn profile_tree_get(db_path: &Path) -> Result<ProfileTree, String> {
    // 1. Fetch folders
    let folders = folders_list(db_path)?;

    // 2. Fetch profiles
    let profiles = app_db::list_profiles(db_path)?;

    // 3. Fetch all distinct tags
    let tags = tags_list(db_path)?;

    Ok(ProfileTree::build(folders, profiles, tags))
}

// ── Tests & Proptests ──────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ProfileInput;

    fn dummy_profile(id: &str, name: &str, folder_id: Option<&str>, tags: Vec<&str>) -> ProfileRecord {
        ProfileRecord {
            id: id.to_string(),
            name: name.to_string(),
            host: "127.0.0.1".into(),
            port: 22,
            username: "user".into(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            allow_remote_exec: false,
            protocol: Some("sftp".into()),
            compression: None,
            transfer_settings: Default::default(),
            created_at: 0,
            updated_at: 0,
            proxy_jump: None,
            identity_file: None,
            folder_id: folder_id.map(String::from),
            tags: Some(tags.into_iter().map(String::from).collect()),
        }
    }

    // 1. Empty tree test
    #[test]
    fn test_empty_tree() {
        let tree = ProfileTree::build(vec![], vec![], vec![]);
        assert_eq!(tree.total_profiles, 0);
        assert!(tree.root_folders.is_empty());
        assert!(tree.root_profiles.is_empty());
        assert!(tree.all_tags.is_empty());
    }

    // 2. Flat list tree test
    #[test]
    fn test_flat_list_tree() {
        let f1 = ProfileFolder {
            id: "f1".into(),
            name: "Alpha".into(),
            parent_id: None,
            sort_order: 1,
            created_at: 100,
        };
        let f2 = ProfileFolder {
            id: "f2".into(),
            name: "Beta".into(),
            parent_id: None,
            sort_order: 0,
            created_at: 100,
        };

        let p1 = dummy_profile("p1", "Profile 1", Some("f1"), vec![]);
        let p2 = dummy_profile("p2", "Root Profile", None, vec![]);

        let tree = ProfileTree::build(vec![f1, f2], vec![p1, p2], vec!["prod".into()]);
        assert_eq!(tree.total_profiles, 2);
        assert_eq!(tree.root_profiles.len(), 1);
        assert_eq!(tree.root_profiles[0].id, "p2");
        assert_eq!(tree.root_folders.len(), 2);
        // f2 has sort_order 0, so Beta appears before Alpha
        assert_eq!(tree.root_folders[0].folder.name, "Beta");
        assert_eq!(tree.root_folders[1].folder.name, "Alpha");
        assert_eq!(tree.root_folders[1].profiles.len(), 1);
    }

    // 3. Nested 3 levels test
    #[test]
    fn test_nested_three_levels_tree() {
        let f1 = ProfileFolder { id: "l1".into(), name: "L1".into(), parent_id: None, sort_order: 0, created_at: 1 };
        let f2 = ProfileFolder { id: "l2".into(), name: "L2".into(), parent_id: Some("l1".into()), sort_order: 0, created_at: 2 };
        let f3 = ProfileFolder { id: "l3".into(), name: "L3".into(), parent_id: Some("l2".into()), sort_order: 0, created_at: 3 };
        let p3 = dummy_profile("p3", "Deep Profile", Some("l3"), vec![]);

        let tree = ProfileTree::build(vec![f1, f2, f3], vec![p3], vec![]);
        assert_eq!(tree.root_folders.len(), 1);
        assert_eq!(tree.root_folders[0].folder.id, "l1");
        assert_eq!(tree.root_folders[0].children.len(), 1);
        assert_eq!(tree.root_folders[0].children[0].folder.id, "l2");
        assert_eq!(tree.root_folders[0].children[0].children.len(), 1);
        assert_eq!(tree.root_folders[0].children[0].children[0].folder.id, "l3");
        assert_eq!(tree.root_folders[0].children[0].children[0].profiles.len(), 1);
    }

    #[test]
    fn no_connection_disappears_from_a_damaged_folder_list() {
        let folder = |id: &str, parent: &str| ProfileFolder { id: id.into(), name: id.into(), parent_id: Some(parent.into()), sort_order: 0, created_at: 1 };
        let folders = vec![folder("a", "b"), folder("b", "a"), folder("orphan", "gone"), folder("below", "orphan")];
        let profiles = vec![dummy_profile("p1", "In a cycle", Some("a"), vec![]), dummy_profile("p2", "Below an orphan", Some("below"), vec![])];
        let tree = ProfileTree::build(folders, profiles, vec![]);
        assert_eq!(tree.root_profiles.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["p1"]);
        assert_eq!(tree.root_folders[0].children[0].profiles[0].id, "p2");
    }

    // 4. Max depth 5 accepted
    #[test]
    fn test_max_depth_five_accepted() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db_path = dir.path().join("depth5.db");
        app_db::init(&db_path).unwrap();

        let mut parent: Option<String> = None;
        for i in 1..=5 {
            let f = folder_create(&db_path, &format!("Folder{i}"), parent.as_deref()).unwrap();
            parent = Some(f.id);
        }

        let depth = {
            let conn = open_conn(&db_path).unwrap();
            folder_depth(&conn, parent.as_ref().unwrap()).unwrap()
        };
        assert_eq!(depth, 5);
    }

    // 5. Depth 6 rejected
    #[test]
    fn test_depth_six_rejected() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db_path = dir.path().join("depth6.db");
        app_db::init(&db_path).unwrap();

        let mut parent: Option<String> = None;
        for i in 1..=5 {
            let f = folder_create(&db_path, &format!("Folder{i}"), parent.as_deref()).unwrap();
            parent = Some(f.id);
        }

        // 6th folder must fail
        let res = folder_create(&db_path, "Folder6", parent.as_deref());
        assert!(res.is_err());
        assert_eq!(res.unwrap_err(), ERR_CYCLE_OR_DEPTH);
    }

    // 6. Cycle attempt A -> B -> A rejected
    #[test]
    fn test_cycle_attempt_two_nodes_rejected() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db_path = dir.path().join("cycle2.db");
        app_db::init(&db_path).unwrap();

        let fa = folder_create(&db_path, "A", None).unwrap();
        let fb = folder_create(&db_path, "B", Some(&fa.id)).unwrap();

        // Attempt to move A under B (A -> B -> A)
        let res = folder_move(&db_path, &fa.id, Some(&fb.id));
        assert!(res.is_err());
        assert_eq!(res.unwrap_err(), ERR_CYCLE_OR_DEPTH);
    }

    // 7. Cycle attempt A -> B -> C -> A rejected
    #[test]
    fn test_cycle_attempt_three_nodes_rejected() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db_path = dir.path().join("cycle3.db");
        app_db::init(&db_path).unwrap();

        let fa = folder_create(&db_path, "A", None).unwrap();
        let fb = folder_create(&db_path, "B", Some(&fa.id)).unwrap();
        let fc = folder_create(&db_path, "C", Some(&fb.id)).unwrap();

        // Attempt to move A under C (A -> B -> C -> A)
        let res = folder_move(&db_path, &fa.id, Some(&fc.id));
        assert!(res.is_err());
        assert_eq!(res.unwrap_err(), ERR_CYCLE_OR_DEPTH);
    }

    // 8. Delete folder moves children to root (SET NULL)
    #[test]
    fn test_delete_folder_moves_children_to_root() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db_path = dir.path().join("delete_folder.db");
        app_db::init(&db_path).unwrap();

        let fa = folder_create(&db_path, "ParentFolder", None).unwrap();
        let fb = folder_create(&db_path, "ChildFolder", Some(&fa.id)).unwrap();

        let prof = dummy_profile("p_child", "ChildProfile", Some(&fa.id), vec![]);
        let input = ProfileInput {
            id: Some(prof.id.clone()),
            name: prof.name.clone(),
            host: prof.host.clone(),
            port: prof.port,
            username: prof.username.clone(),
            auth_kind: prof.auth_kind.clone(),
            default_remote_path: prof.default_remote_path.clone(),
            allow_remote_exec: prof.allow_remote_exec,
            transfer_settings: prof.transfer_settings.clone(),
            protocol: Some(prof.protocol.clone()),
            compression: Some(prof.compression.clone()),
            proxy_jump: None,
            identity_file: None,
            folder_id: Some(Some(fa.id.clone())),
            tags: None,
        };
        app_db::save_profile(&db_path, &input).unwrap();

        // Delete parent folder fa
        folder_delete(&db_path, &fa.id).unwrap();

        // Child folder fb should now be re-parented to None (root)
        let fb_parent: Option<String> = {
            let conn = open_conn(&db_path).unwrap();
            conn.query_row("SELECT parent_id FROM profile_folders WHERE id = ?1", params![fb.id], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(fb_parent, None);

        // Child profile should now have folder_id = NULL
        let updated_prof = app_db::list_profiles(&db_path).unwrap();
        let p = updated_prof.iter().find(|p| p.id == "p_child").unwrap();
        assert_eq!(p.folder_id, None);
    }

    // 9. Tags insert, query, delete
    #[test]
    fn test_tags_insert_query_delete() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db_path = dir.path().join("tags.db");
        app_db::init(&db_path).unwrap();

        let input = ProfileInput {
            id: Some("p_tags".into()),
            name: "Server".into(),
            host: "10.0.0.1".into(),
            port: 22,
            username: "root".into(),
            auth_kind: "password".into(),
            default_remote_path: "/".into(),
            allow_remote_exec: false,
            transfer_settings: Default::default(),
            protocol: None,
            compression: None,
            proxy_jump: None,
            identity_file: None,
            folder_id: None,
            tags: None,
        };
        app_db::save_profile(&db_path, &input).unwrap();

        profile_set_tags(&db_path, "p_tags", &[
            "production".into(),
            "EU-WEST".into(),
            "database".into(),
        ]).unwrap();

        let tags = profile_get_tags(&db_path, "p_tags").unwrap();
        // Lowercase and sorted
        assert_eq!(tags, vec!["database", "eu-west", "production"]);

        let all_tags = tags_list(&db_path).unwrap();
        assert_eq!(all_tags, vec!["database", "eu-west", "production"]);

        // Clear tags
        profile_set_tags(&db_path, "p_tags", &[]).unwrap();
        assert!(profile_get_tags(&db_path, "p_tags").unwrap().is_empty());
    }

    // 10. Tag search with AND and OR semantics
    #[test]
    fn test_tag_search_and_or_semantics() {
        let dir = crate::test_dir::tempdir().unwrap();
        let db_path = dir.path().join("tag_search.db");
        app_db::init(&db_path).unwrap();

        let make_prof = |id: &str, name: &str, tags: Vec<&str>| {
            let input = ProfileInput {
                id: Some(id.into()),
                name: name.into(),
                host: "10.0.0.1".into(),
                port: 22,
                username: "root".into(),
                auth_kind: "password".into(),
                default_remote_path: "/".into(),
                allow_remote_exec: false,
                transfer_settings: Default::default(),
                protocol: None,
                compression: None,
                proxy_jump: None,
                identity_file: None,
                folder_id: None,
                tags: Some(Some(tags.iter().map(|s| s.to_string()).collect())),
            };
            app_db::save_profile(&db_path, &input).unwrap();
            profile_set_tags(&db_path, id, &tags.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
        };

        make_prof("p1", "Server 1", vec!["prod", "web"]);
        make_prof("p2", "Server 2", vec!["prod", "db"]);
        make_prof("p3", "Server 3", vec!["dev", "web"]);

        // OR search for ["db", "dev"] -> p2, p3
        let or_results = search_profiles_by_tags(&db_path, &["db".into(), "dev".into()], false).unwrap();
        assert_eq!(or_results.len(), 2);

        // AND search for ["prod", "web"] -> p1
        let and_results = search_profiles_by_tags(&db_path, &["prod".into(), "web".into()], true).unwrap();
        assert_eq!(and_results.len(), 1);
        assert_eq!(and_results[0].id, "p1");
    }

    // 11. Proptest: arbitrary tree structure never cycles
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn proptest_arbitrary_tree_structure_never_cycles(
            ops in proptest::collection::vec(
                (0..4usize, 0..4usize), // (source_idx, target_idx)
                1..20
            )
        ) {
            let dir = crate::test_dir::tempdir().unwrap();
            let db_path = dir.path().join("prop_tree.db");
            app_db::init(&db_path).unwrap();

            let mut folder_ids = Vec::new();
            for i in 0..4 {
                let f = folder_create(&db_path, &format!("F{i}"), None).unwrap();
                folder_ids.push(f.id);
            }

            for (src_idx, tgt_idx) in ops {
                let src_id = &folder_ids[src_idx];
                let tgt_id = if src_idx == tgt_idx { None } else { Some(folder_ids[tgt_idx].as_str()) };
                // Either succeeds (if valid hierarchy & depth <= 5) or fails with ERR_CYCLE_OR_DEPTH
                let _ = folder_move(&db_path, src_id, tgt_id);
            }

            // Assert that tree can be built without infinite loop/panic
            let tree = profile_tree_get(&db_path).unwrap();
            assert!(tree.root_folders.len() <= 4);
        }
    }

    // Type binding export tests
    #[test]
    fn export_bindings_profile_tree() {
        let path = std::path::Path::new("../src/types/generated");
        let _ = std::fs::create_dir_all(path);
        ProfileFolder::export_all_to(path).unwrap();
        ProfileFolderNode::export_all_to(path).unwrap();
        ProfileTree::export_all_to(path).unwrap();
        FolderCreateInput::export_all_to(path).unwrap();
        FolderRenameInput::export_all_to(path).unwrap();
        FolderMoveInput::export_all_to(path).unwrap();
        ProfileSetTagsInput::export_all_to(path).unwrap();
    }
}

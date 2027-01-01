use std::collections::HashMap;

use crate::models::{Folder, FolderId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderNode {
    pub id: FolderId,
    pub parent: Option<FolderId>,
    pub name: String,
    pub depth: u32,
    pub path: String,
    pub has_children: bool,
    pub playlist_id: Option<String>,
    pub video_count: u64,
    pub total_count: u64,
}

/// Flattens folders into depth-first order with siblings sorted by name (case-insensitive).
pub fn flatten_tree(folders: &[Folder]) -> Vec<FolderNode> {
    let mut children: HashMap<Option<FolderId>, Vec<&Folder>> = HashMap::new();
    for f in folders {
        children.entry(f.parent).or_default().push(f);
    }
    for list in children.values_mut() {
        list.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.id.cmp(&b.id))
        });
    }
    let mut out = Vec::with_capacity(folders.len());
    walk(&children, None, 0, "", &mut out);
    out
}

fn walk(
    children: &HashMap<Option<FolderId>, Vec<&Folder>>,
    parent: Option<FolderId>,
    depth: u32,
    prefix: &str,
    out: &mut Vec<FolderNode>,
) {
    let Some(list) = children.get(&parent) else {
        return;
    };
    for f in list {
        let path = if prefix.is_empty() {
            f.name.clone()
        } else {
            format!("{prefix}/{}", f.name)
        };
        out.push(FolderNode {
            id: f.id,
            parent: f.parent,
            name: f.name.clone(),
            depth,
            path: path.clone(),
            has_children: children.contains_key(&Some(f.id)),
            playlist_id: f.playlist_id.clone(),
            video_count: 0,
            total_count: 0,
        });
        walk(children, Some(f.id), depth + 1, &path, out);
    }
}

/// The folder itself plus all of its descendants.
pub fn subtree_ids(folders: &[Folder], root: FolderId) -> Vec<FolderId> {
    let mut out = vec![root];
    let mut i = 0;
    while i < out.len() {
        let cur = out[i];
        out.extend(
            folders
                .iter()
                .filter(|f| f.parent == Some(cur))
                .map(|f| f.id),
        );
        i += 1;
    }
    out
}

/// Fills `video_count` (direct members) and `total_count` (distinct videos in the subtree).
pub fn apply_counts(nodes: &mut [FolderNode], memberships: &[(FolderId, String)]) {
    use std::collections::HashSet;
    let mut direct: HashMap<FolderId, HashSet<&str>> = HashMap::new();
    for (f, v) in memberships {
        direct.entry(*f).or_default().insert(v.as_str());
    }
    let parents: HashMap<FolderId, Option<FolderId>> =
        nodes.iter().map(|n| (n.id, n.parent)).collect();
    let mut total: HashMap<FolderId, HashSet<&str>> = HashMap::new();
    for (f, vids) in &direct {
        let mut cursor = Some(*f);
        let mut guard = 0;
        while let Some(c) = cursor {
            total.entry(c).or_default().extend(vids.iter().copied());
            cursor = parents.get(&c).copied().flatten();
            guard += 1;
            if guard > parents.len() {
                break;
            }
        }
    }
    for n in nodes {
        n.video_count = direct.get(&n.id).map_or(0, |s| s.len() as u64);
        n.total_count = total.get(&n.id).map_or(0, |s| s.len() as u64);
    }
}

/// Root-first chain of (id, name) from the top level down to `id`; empty if unknown.
pub fn breadcrumb(folders: &[Folder], id: FolderId) -> Vec<(FolderId, String)> {
    let by_id: HashMap<FolderId, &Folder> = folders.iter().map(|f| (f.id, f)).collect();
    let mut out = Vec::new();
    let mut cursor = Some(id);
    while let Some(c) = cursor {
        let Some(f) = by_id.get(&c) else { break };
        if out.len() > folders.len() {
            break;
        }
        out.push((f.id, f.name.clone()));
        cursor = f.parent;
    }
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: FolderId, parent: Option<FolderId>, name: &str) -> Folder {
        Folder {
            id,
            parent,
            name: name.into(),
            playlist_id: None,
        }
    }

    #[test]
    fn flatten_is_depth_first_and_sorted() {
        let fs = vec![
            f(1, None, "b"),
            f(2, None, "A"),
            f(3, Some(1), "z"),
            f(4, Some(1), "c"),
            f(5, Some(4), "x"),
        ];
        let nodes = flatten_tree(&fs);
        let paths: Vec<_> = nodes.iter().map(|n| (n.path.as_str(), n.depth)).collect();
        assert_eq!(
            paths,
            vec![("A", 0), ("b", 0), ("b/c", 1), ("b/c/x", 2), ("b/z", 1)]
        );
        assert!(nodes[1].has_children);
        assert!(!nodes[0].has_children);
        let mut sub = subtree_ids(&fs, 1);
        sub.sort();
        assert_eq!(sub, vec![1, 3, 4, 5]);
    }
}

//! Reads bookmarks and history from other browsers. Never writes to their files: databases
//! are copied to a temporary folder first, which also works while that browser is open.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::store::{Node, Visit};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Chromium,
    Firefox,
}

#[derive(Clone, Debug)]
pub struct Source {
    pub name: String,
    pub path: PathBuf,
    pub kind: Kind,
}

/// Browser profiles found under the given `%LOCALAPPDATA%` and `%APPDATA%`.
pub fn find(local: &Path, roaming: &Path) -> Vec<Source> {
    let mut out = Vec::new();
    for (name, root) in [
        ("Chrome", local.join("Google/Chrome/User Data")),
        ("Edge", local.join("Microsoft/Edge/User Data")),
        ("Brave", local.join("BraveSoftware/Brave-Browser/User Data")),
        ("Vivaldi", local.join("Vivaldi/User Data")),
        ("Opera", roaming.join("Opera Software/Opera Stable")),
    ] {
        let mut profiles: Vec<PathBuf> = subfolders(&root);
        profiles.push(root.clone());
        profiles.retain(|p| p.join("Bookmarks").is_file() || p.join("History").is_file());
        profiles.sort();
        let names = profile_names(&root);
        let several = profiles.len() > 1;
        for path in profiles {
            let dir = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let label = names.iter().find(|(d, _)| *d == dir).map_or(dir, |(_, n)| n.clone());
            let name = if several { format!("{name} ({label})") } else { name.to_string() };
            out.push(Source { name, path, kind: Kind::Chromium });
        }
    }
    let mut profiles = subfolders(&roaming.join("Mozilla/Firefox/Profiles"));
    profiles.retain(|p| p.join("places.sqlite").is_file());
    let several = profiles.len() > 1;
    for path in profiles {
        let dir = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let label = dir.split_once('.').map_or(dir.as_str(), |(_, n)| n);
        let name = if several { format!("Firefox ({label})") } else { "Firefox".to_string() };
        out.push(Source { name, path, kind: Kind::Firefox });
    }
    out
}

pub fn subfolders(p: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()
}

fn profile_names(root: &Path) -> Vec<(String, String)> {
    let v = read_json(&root.join("Local State")).unwrap_or(Value::Null);
    v["profile"]["info_cache"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(dir, p)| Some((dir.clone(), p["name"].as_str()?.to_string())))
        .collect()
}

fn read_json(p: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(p).ok()?).ok()
}

type Res<T> = Result<T, String>;

pub fn bookmarks(s: &Source, temp: &Path) -> Res<Vec<Node>> {
    match s.kind {
        Kind::Chromium => {
            let mut nodes = Vec::new();
            // Chrome keeps bookmarks tied to a signed-in account in a second file.
            for file in ["Bookmarks", "AccountBookmarks"] {
                if let Some(v) = read_json(&s.path.join(file)) {
                    nodes.extend(chromium_bookmarks(&v));
                }
            }
            Ok(nodes)
        }
        Kind::Firefox => with_copy(&s.path.join("places.sqlite"), temp, firefox_bookmarks),
    }
}

pub fn history(s: &Source, temp: &Path) -> Res<Vec<Visit>> {
    match s.kind {
        Kind::Chromium => {
            let file = s.path.join("History");
            if !file.is_file() {
                return Ok(Vec::new());
            }
            with_copy(&file, temp, |db| {
                // Microseconds since 1601.
                visits(db, "SELECT url, title, visit_count, last_visit_time / 1000000 - 11644473600
                            FROM urls WHERE hidden = 0 AND visit_count > 0")
            })
        }
        Kind::Firefox => with_copy(&s.path.join("places.sqlite"), temp, |db| {
            visits(db, "SELECT url, title, visit_count, last_visit_date / 1000000
                        FROM moz_places WHERE hidden = 0 AND visit_count > 0 AND last_visit_date IS NOT NULL")
        }),
    }
}

/// Site logos from a Chromium profile, for the given sites only.
pub fn icons(s: &Source, temp: &Path, sites: &[String]) -> Res<Vec<(String, Vec<u8>)>> {
    let file = s.path.join("Favicons");
    if s.kind != Kind::Chromium || !file.is_file() {
        return Ok(Vec::new());
    }
    with_copy(&file, temp, |db| {
        // Larger ones come later and replace smaller ones.
        let mut q = db.prepare(
            "SELECT m.page_url, b.image_data FROM icon_mapping m JOIN favicon_bitmaps b ON b.icon_id = m.icon_id
             WHERE b.width BETWEEN 16 AND 64 AND length(b.image_data) < 100000 ORDER BY b.width",
        )?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
        let mut found = std::collections::HashMap::new();
        for (url, png) in rows.flatten() {
            if let Some(site) = crate::blocker::site(&url).filter(|s| png.starts_with(b"\x89PNG") && sites.iter().any(|x| x == s)) {
                found.insert(site.to_string(), png);
            }
        }
        Ok(found.into_iter().collect())
    })
}

fn visits(db: &Connection, sql: &str) -> rusqlite::Result<Vec<Visit>> {
    let mut q = db.prepare(sql)?;
    let rows = q.query_map([], |r| {
        Ok(Visit {
            url: r.get(0)?,
            title: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            visits: r.get(2)?,
            last: r.get(3)?,
        })
    })?;
    // Skip the odd damaged row instead of losing everything.
    Ok(rows.flatten().collect())
}

fn with_copy<T>(file: &Path, temp: &Path, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Res<T> {
    let dir = temp.join(format!("import-{}-{}", std::process::id(), crate::store::unix_now()));
    let result = (|| {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let copy = dir.join("db");
        std::fs::copy(file, &copy).map_err(|e| format!("Could not read it ({e}). Close that browser and try again."))?;
        for ext in ["-wal", "-journal"] {
            let mut side = file.as_os_str().to_owned();
            side.push(ext);
            let _ = std::fs::copy(PathBuf::from(side), dir.join(format!("db{ext}")));
        }
        let db = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(|e| e.to_string())?;
        f(&db).map_err(|e| format!("Could not read its database ({e})."))
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn chromium_bookmarks(v: &Value) -> Vec<Node> {
    fn node(v: &Value) -> Option<Node> {
        let title = v["name"].as_str().unwrap_or("").to_string();
        match v["type"].as_str()? {
            "folder" => Some(Node::Folder(title, children(v))),
            "url" => Some(Node::Link { title, url: v["url"].as_str()?.to_string() }),
            _ => None,
        }
    }
    fn children(v: &Value) -> Vec<Node> {
        v["children"].as_array().into_iter().flatten().filter_map(node).collect()
    }
    let roots = &v["roots"];
    let mut out = children(&roots["bookmark_bar"]);
    out.push(Node::Folder("Other bookmarks".into(), children(&roots["other"])));
    out.push(Node::Folder("Mobile bookmarks".into(), children(&roots["synced"])));
    out
}

fn firefox_bookmarks(db: &Connection) -> rusqlite::Result<Vec<Node>> {
    fn children(db: &Connection, parent: i64, depth: u32) -> rusqlite::Result<Vec<Node>> {
        let mut q = db.prepare_cached(
            "SELECT b.id, b.type, ifnull(b.title, ''), p.url FROM moz_bookmarks b
             LEFT JOIN moz_places p ON p.id = b.fk WHERE b.parent = ?1 ORDER BY b.position",
        )?;
        let rows: Vec<(i64, i64, String, Option<String>)> =
            q.query_map([parent], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.flatten().collect();
        let mut out = Vec::new();
        for (id, kind, title, url) in rows {
            match (kind, url) {
                (1, Some(url)) => out.push(Node::Link { title, url }),
                (2, _) if depth < 50 => out.push(Node::Folder(title, children(db, id, depth + 1)?)),
                _ => {}
            }
        }
        Ok(out)
    }
    let mut out = Vec::new();
    for (guid, folder) in [
        ("toolbar_____", None),
        ("menu________", Some("Bookmarks menu")),
        ("unfiled_____", Some("Other bookmarks")),
        ("mobile______", Some("Mobile bookmarks")),
    ] {
        let Ok(id) = db.query_row("SELECT id FROM moz_bookmarks WHERE guid = ?1", [guid], |r| r.get(0)) else { continue };
        let nodes = children(db, id, 0)?;
        match folder {
            None => out.extend(nodes),
            Some(f) => out.push(Node::Folder(f.into(), nodes)),
        }
    }
    Ok(out)
}

/// The bookmarks.html format every browser can export.
pub fn html_bookmarks(html: &str) -> Vec<Node> {
    let mut stack: Vec<(String, Vec<Node>)> = vec![(String::new(), Vec::new())];
    let mut pending: Option<String> = None;
    let mut rest = html;
    while let Some(i) = rest.find('<') {
        rest = &rest[i + 1..];
        let Some(end) = rest.find('>') else { break };
        let (tag, after) = (&rest[..end], &rest[end + 1..]);
        rest = after;
        let name = tag.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        let text = || decode(after[..after.find('<').unwrap_or(after.len())].trim());
        match name.as_str() {
            "h3" => pending = Some(text()),
            "dl" => {
                // The first list has no heading: it is the top level.
                if let Some(title) = pending.take() {
                    stack.push((title, Vec::new()));
                } else if stack.len() > 1 {
                    stack.push((String::new(), Vec::new()));
                }
            }
            "/dl" if stack.len() > 1 => {
                let (title, nodes) = stack.pop().unwrap();
                let parent = &mut stack.last_mut().unwrap().1;
                if title.is_empty() {
                    parent.extend(nodes);
                } else {
                    parent.push(Node::Folder(title, nodes));
                }
            }
            "a" => {
                if let Some(url) = attribute(tag, "href") {
                    stack.last_mut().unwrap().1.push(Node::Link { title: text(), url: decode(&url) });
                }
            }
            _ => {}
        }
    }
    while stack.len() > 1 {
        let (title, nodes) = stack.pop().unwrap();
        stack.last_mut().unwrap().1.push(Node::Folder(title, nodes));
    }
    stack.pop().unwrap().1
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = tag.to_ascii_lowercase().find(&format!("{name}=\""))? + name.len() + 2;
    let value = &tag[at..];
    Some(value[..value.find('"')?].to_string())
}

fn decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.char_indices().take(12).find(|(_, c)| *c == ';').map(|(i, _)| i);
        let c = end.and_then(|e| match &rest[1..e] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            n => {
                let n = n.strip_prefix('#')?;
                let code = match n.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok()?,
                    None => n.parse().ok()?,
                };
                char::from_u32(code)
            }
        });
        match (c, end) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e + 1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(t: &str, u: &str) -> Node {
        Node::Link { title: t.into(), url: u.into() }
    }

    #[test]
    fn chrome_bookmarks_keep_folders() {
        let v: Value = serde_json::from_str(
            r#"{"roots":{"bookmark_bar":{"type":"folder","name":"Bookmarks bar","children":[
                {"type":"url","name":"A","url":"https://a.com/"},
                {"type":"folder","name":"Work","children":[{"type":"url","name":"B","url":"https://b.com/"}]}]},
                "other":{"children":[{"type":"url","name":"C","url":"https://c.com/"}]},"synced":{}}}"#,
        )
        .unwrap();
        let n = chromium_bookmarks(&v);
        assert_eq!(n[0], link("A", "https://a.com/"));
        assert_eq!(n[1], Node::Folder("Work".into(), vec![link("B", "https://b.com/")]));
        assert_eq!(n[2], Node::Folder("Other bookmarks".into(), vec![link("C", "https://c.com/")]));
    }

    #[test]
    fn html_file() {
        let n = html_bookmarks(
            "<!DOCTYPE NETSCAPE-Bookmark-file-1><TITLE>Bookmarks</TITLE><H1>Bookmarks</H1><DL><p>
             <DT><H3 ADD_DATE=\"1\">Work &amp; play</H3><DL><p><DT><A HREF=\"https://a.com/?x=1&amp;y=2\" ICON=\"d\">A &lt;b&gt;</A></DL><p>
             <DT><A HREF=\"https://c.com/\">C&#39;s</A></DL>",
        );
        assert_eq!(n, [
            Node::Folder("Work & play".into(), vec![link("A <b>", "https://a.com/?x=1&y=2")]),
            link("C's", "https://c.com/"),
        ]);
    }

    #[test]
    fn firefox_profile_end_to_end() {
        let root = std::env::temp_dir().join(format!("lb-ff-{}", std::process::id()));
        let profile = root.join("Mozilla/Firefox/Profiles/abc.default");
        std::fs::create_dir_all(&profile).unwrap();
        let db = Connection::open(profile.join("places.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE moz_places(id INTEGER PRIMARY KEY, url TEXT, title TEXT, visit_count INT, hidden INT, last_visit_date INT);
             CREATE TABLE moz_bookmarks(id INTEGER PRIMARY KEY, type INT, fk INT, parent INT, position INT, title TEXT, guid TEXT);
             INSERT INTO moz_places VALUES(1,'https://a.com/','A',3,0,1700000000000000),(2,'https://b.com/',NULL,0,0,NULL);
             INSERT INTO moz_bookmarks VALUES(1,2,NULL,0,0,'','root________'),(2,2,NULL,1,0,'toolbar','toolbar_____'),
               (3,2,NULL,2,0,'Dev','x'),(4,1,1,3,0,'A','y'),(5,1,2,2,1,'B','z');",
        )
        .unwrap();
        // Left open on purpose, like a running browser.
        let found = find(&root.join("none"), &root);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Firefox");
        let b = bookmarks(&found[0], &root).unwrap();
        assert_eq!(b, [Node::Folder("Dev".into(), vec![link("A", "https://a.com/")]), link("B", "https://b.com/")]);
        let h = history(&found[0], &root).unwrap();
        assert_eq!(h, [Visit { url: "https://a.com/".into(), title: "A".into(), visits: 3, last: 1_700_000_000 }]);
        drop(db);
        std::fs::remove_dir_all(&root).unwrap();
    }
}

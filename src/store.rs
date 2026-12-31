//! Bookmarks, history and settings, in one SQLite file.

use std::path::Path;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Result};
use serde::{Deserialize, Serialize};

pub struct Store {
    db: Connection,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Folder(String, Vec<Node>),
    Link { title: String, url: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Bookmark {
    pub id: i64,
    /// 0 is the top level.
    pub parent: i64,
    pub title: String,
    /// `None` for a folder.
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Visit {
    pub url: String,
    pub title: String,
    pub visits: i64,
    /// Unix seconds.
    pub last: i64,
}

/// An open tab, as saved for "Restore".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    /// Missing in tabs saved by older versions.
    #[serde(default)]
    pub keep: bool,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Session {
    pub id: i64,
    pub saved: i64,
    pub tabs: Vec<SavedTab>,
}

const KEEP_SESSIONS: u32 = 5;

/// A line under the address field: an earlier search, or a page if it has an address.
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub text: String,
    pub url: Option<String>,
}

/// A site on the new tab page.
#[derive(Debug, Clone, PartialEq)]
pub struct Shortcut {
    pub site: String,
    pub url: String,
    pub title: String,
}

/// Shown until there is enough history to choose from.
const STARTERS: [(&str, &str); 6] = [
    ("https://www.youtube.com/", "YouTube"),
    ("https://mail.google.com/", "Gmail"),
    ("https://www.facebook.com/", "Facebook"),
    ("https://www.instagram.com/", "Instagram"),
    ("https://github.com/", "GitHub"),
    ("https://www.wikipedia.org/", "Wikipedia"),
];

/// "en.wikipedia.org" -> "Wikipedia"
fn site_name(site: &str) -> String {
    let parts: Vec<&str> = site.split('.').collect();
    let at = match parts.len() {
        0 | 1 => 0,
        // bbc.co.uk
        n if n > 2 && parts[n - 1].len() == 2 && parts[n - 2].len() <= 3 => n - 3,
        n => n - 2,
    };
    if site.parse::<std::net::Ipv4Addr>().is_ok() {
        return site.to_string();
    }
    if let Some((_, name)) = STARTERS.iter().find(|(url, _)| crate::blocker::site(url) == Some(site)) {
        return name.to_string();
    }
    // BBC, CNN, IMDb and the like.
    if parts[at].len() <= 3 {
        return parts[at].to_uppercase();
    }
    let mut c = parts[at].chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn is_web(url: &str) -> bool {
    ["http://", "https://", "file://"].iter().any(|s| url.get(..s.len()).is_some_and(|p| p.eq_ignore_ascii_case(s)))
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let db = Connection::open(path)?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(db)
    }

    /// Nothing is saved. Used if the file cannot be opened, and in tests.
    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(3))?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "cache_size", -1000)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS history(
                url TEXT PRIMARY KEY, title TEXT NOT NULL, visits INTEGER NOT NULL, last INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS history_last ON history(last);
             CREATE TABLE IF NOT EXISTS bookmarks(
                id INTEGER PRIMARY KEY, parent INTEGER NOT NULL, title TEXT NOT NULL, url TEXT, pos INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS bookmarks_parent ON bookmarks(parent, pos);
             CREATE INDEX IF NOT EXISTS bookmarks_url ON bookmarks(url);
             CREATE TABLE IF NOT EXISTS videos(url TEXT PRIMARY KEY, dur REAL NOT NULL, pos REAL NOT NULL, at INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS icons(site TEXT PRIMARY KEY, png BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS shortcuts(site TEXT PRIMARY KEY, url TEXT NOT NULL, title TEXT NOT NULL, hidden INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS searches(text TEXT PRIMARY KEY COLLATE NOCASE, n INTEGER NOT NULL, last INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS sessions(id INTEGER PRIMARY KEY, saved INTEGER NOT NULL, tabs TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);",
        )?;
        let store = Store { db };
        store.collect_searches()?;
        Ok(store)
    }

    /// Fills the list of searches from history that was there before it, such as an import.
    fn collect_searches(&self) -> Result<()> {
        if self.db.query_row("SELECT count(*) FROM searches", [], |r| r.get::<_, i64>(0))? > 0 {
            return Ok(());
        }
        let mut q = self.db.prepare("SELECT url, visits, last FROM history WHERE url LIKE '%q=%'")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
        let found: Vec<_> = rows.flatten().filter_map(|(u, n, at)| Some((crate::address::search_text(&u)?, n, at))).collect();
        if found.is_empty() {
            return Ok(());
        }
        let tx = self.db.unchecked_transaction()?;
        for (text, n, at) in found {
            self.add_search(&text, n, at)?;
        }
        tx.commit()
    }

    pub fn note_search(&self, url: &str) {
        if let Some(text) = crate::address::search_text(url) {
            let _ = self.add_search(&text, 1, unix_now());
        }
    }

    fn add_search(&self, text: &str, n: i64, at: i64) -> Result<()> {
        self.db
            .prepare_cached(
                "INSERT INTO searches VALUES(?1, ?2, ?3)
                 ON CONFLICT(text) DO UPDATE SET n = n + ?2, last = max(last, ?3)",
            )?
            .execute(params![text, n, at])?;
        Ok(())
    }

    /// Earlier searches first, then pages, for what has been typed so far.
    pub fn suggest(&self, typed: &str, limit: usize) -> Result<Vec<Suggestion>> {
        if typed.is_empty() || typed.contains("://") {
            return Ok(Vec::new());
        }
        let any = like(typed);
        let start = &any[1..];
        let mut out = Vec::new();
        let mut q = self.db.prepare_cached(
            "SELECT text FROM searches WHERE text LIKE ?1 ESCAPE '\\' OR text LIKE '% ' || ?1 ESCAPE '\\'
             ORDER BY text LIKE ?1 ESCAPE '\\' DESC, n DESC, last DESC LIMIT ?2",
        )?;
        let searches = q.query_map(params![start, limit as i64 * 5 / 8], |r| r.get::<_, String>(0))?;
        out.extend(searches.flatten().map(|text| Suggestion { text, url: None }));
        let mut q = self.db.prepare_cached(
            "SELECT url, title FROM (
               SELECT url, title, visits AS n, last FROM history
               UNION ALL SELECT url, title, 5, 0 FROM bookmarks WHERE url IS NOT NULL)
             WHERE title LIKE ?1 ESCAPE '\\' OR url LIKE ?1 ESCAPE '\\'
             GROUP BY url ORDER BY sum(n) DESC, max(last) DESC LIMIT 60",
        )?;
        let pages = q.query_map([&any], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for (url, title) in pages.flatten() {
            if out.len() >= limit {
                break;
            }
            // Results pages are already listed as searches, and one title is enough once.
            if crate::address::search_text(&url).is_some() || out.iter().any(|s| s.url.is_some() && s.text == title) {
                continue;
            }
            let text = if title.is_empty() { url.clone() } else { title };
            out.push(Suggestion { text, url: Some(url) });
        }
        Ok(out)
    }

    /// Forgets a search and its results pages.
    pub fn forget_search(&self, text: &str) -> Result<()> {
        self.db.execute("DELETE FROM searches WHERE text = ?1", [text])?;
        let mut q = self.db.prepare("SELECT url FROM history WHERE url LIKE '%q=%'")?;
        let urls: Vec<String> = q.query_map([], |r| r.get(0))?.flatten().collect();
        for url in urls {
            if crate::address::search_text(&url).is_some_and(|t| t.eq_ignore_ascii_case(text)) {
                self.db.execute("DELETE FROM history WHERE url = ?1", [&url])?;
            }
        }
        Ok(())
    }

    // ---- history ----

    pub fn visit(&self, url: &str, title: &str) -> Result<()> {
        if !is_web(url) {
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO history VALUES(?1, ?2, 1, ?3) ON CONFLICT(url) DO UPDATE SET
             visits = visits + 1, last = ?3, title = CASE WHEN ?2 = '' THEN title ELSE ?2 END",
            params![url, title, unix_now()],
        )?;
        if let Some(text) = crate::address::search_text(url) {
            self.add_search(&text, 1, unix_now())?;
        }
        Ok(())
    }

    pub fn set_title(&self, url: &str, title: &str) -> Result<()> {
        self.db.execute("UPDATE history SET title = ?2 WHERE url = ?1 AND ?2 <> ''", params![url, title])?;
        Ok(())
    }

    pub fn history(&self, search: &str, before: i64, limit: u32) -> Result<Vec<Visit>> {
        let like = like(search);
        let mut q = self.db.prepare_cached(
            "SELECT url, title, visits, last FROM history
             WHERE last < ?2 AND (title LIKE ?1 ESCAPE '\\' OR url LIKE ?1 ESCAPE '\\') ORDER BY last DESC LIMIT ?3",
        )?;
        let rows = q.query_map(params![like, before, limit], |r| {
            Ok(Visit { url: r.get(0)?, title: r.get(1)?, visits: r.get(2)?, last: r.get(3)? })
        })?;
        rows.collect()
    }

    pub fn forget(&self, url: &str) -> Result<()> {
        self.db.execute("DELETE FROM history WHERE url = ?1", [url])?;
        self.db.execute("DELETE FROM videos WHERE url = ?1", [url])?;
        if let Some(text) = crate::address::search_text(url) {
            self.db.execute("DELETE FROM searches WHERE text = ?1", [text])?;
        }
        Ok(())
    }

    pub fn clear_history(&self) -> Result<()> {
        self.db.execute_batch("DELETE FROM history; DELETE FROM videos; DELETE FROM searches;
             DELETE FROM icons WHERE site NOT IN (SELECT site FROM shortcuts) AND NOT EXISTS(
               SELECT 1 FROM bookmarks WHERE url LIKE '%://' || site || '/%' OR url LIKE '%://www.' || site || '/%'); PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")
    }

    /// Keeps the larger count and newer date, so importing twice changes nothing.
    pub fn import_history(&mut self, visits: &[Visit]) -> Result<usize> {
        let tx = self.db.transaction()?;
        let before: i64 = tx.query_row("SELECT count(*) FROM history", [], |r| r.get(0))?;
        {
            let mut q = tx.prepare(
                "INSERT INTO history VALUES(?1, ?2, ?3, ?4) ON CONFLICT(url) DO UPDATE SET
                 visits = max(visits, ?3), last = max(last, ?4), title = CASE WHEN title = '' THEN ?2 ELSE title END",
            )?;
            for v in visits.iter().filter(|v| is_web(&v.url)) {
                q.execute(params![v.url, v.title, v.visits.max(1), v.last])?;
            }
        }
        let after: i64 = tx.query_row("SELECT count(*) FROM history", [], |r| r.get(0))?;
        tx.commit()?;
        self.collect_searches()?;
        Ok((after - before) as usize)
    }

    /// Finishes a typed address from history and bookmarks: (text to show, address to open).
    pub fn complete(&self, typed: &str) -> Option<(String, String)> {
        if typed.is_empty() || typed.contains(char::is_whitespace) || typed.contains("://") {
            return None;
        }
        let lower = typed.to_lowercase();
        let mut best: Option<(i64, String, String)> = None;
        for prefix in ["https://", "https://www.", "http://", "http://www."] {
            let from = format!("{prefix}{lower}");
            let to = format!("{from}\u{10FFFF}");
            let found = self
                .db
                .prepare_cached(
                    "SELECT url, sum(n) AS s FROM (
                       SELECT url, visits AS n FROM history WHERE url >= ?1 AND url < ?2
                       UNION ALL SELECT url, 5 FROM bookmarks WHERE url >= ?1 AND url < ?2)
                     GROUP BY url ORDER BY s DESC LIMIT 1",
                )
                .and_then(|mut q| q.query_row([&from, &to], |r| Ok((r.get::<_, String>(0)?, r.get(1)?))).optional());
            let Ok(Some((url, score))) = found else { continue };
            // Until a slash is typed, offer just the site.
            let end = if typed.contains('/') {
                url.len()
            } else {
                url[prefix.len()..].find('/').map_or(url.len(), |i| prefix.len() + i)
            };
            let url = url[..end].to_string();
            if best.as_ref().is_none_or(|b| score > b.0) {
                best = Some((score, url[prefix.len()..].to_string(), url));
            }
        }
        let (_, shown, url) = best?;
        // Keep what was typed exactly, and add the rest.
        let rest = shown.get(lower.len()..)?;
        Some((format!("{typed}{rest}"), url))
    }

    // ---- bookmarks ----

    pub fn bookmarks(&self) -> Result<Vec<Bookmark>> {
        let mut q = self.db.prepare_cached("SELECT id, parent, title, url FROM bookmarks ORDER BY parent, pos, id")?;
        let rows = q.query_map([], |r| {
            Ok(Bookmark { id: r.get(0)?, parent: r.get(1)?, title: r.get(2)?, url: r.get(3)? })
        })?;
        rows.collect()
    }

    pub fn is_bookmarked(&self, url: &str) -> bool {
        self.db
            .prepare_cached("SELECT 1 FROM bookmarks WHERE url = ?1 LIMIT 1")
            .and_then(|mut q| q.exists([url]))
            .unwrap_or(false)
    }

    /// Adds or removes the page. Returns whether it is bookmarked now.
    pub fn toggle_bookmark(&self, url: &str, title: &str) -> Result<bool> {
        if self.db.execute("DELETE FROM bookmarks WHERE url = ?1", [url])? > 0 {
            return Ok(false);
        }
        insert(&self.db, 0, if title.is_empty() { url } else { title }, Some(url))?;
        Ok(true)
    }

    pub fn add_folder(&self, title: &str) -> Result<()> {
        insert(&self.db, 0, title, None).map(|_| ())
    }

    pub fn rename_bookmark(&self, id: i64, title: &str) -> Result<()> {
        self.db.execute("UPDATE bookmarks SET title = ?2 WHERE id = ?1", params![id, title])?;
        Ok(())
    }

    /// Moves into a folder (or 0 for the top level), refusing to put a folder inside itself.
    pub fn move_bookmark(&self, id: i64, parent: i64) -> Result<()> {
        self.db.execute(
            "WITH RECURSIVE up(id) AS (SELECT ?2 UNION SELECT b.parent FROM bookmarks b JOIN up ON b.id = up.id)
             UPDATE bookmarks SET parent = ?2, pos = (SELECT ifnull(max(pos), 0) + 1 FROM bookmarks WHERE parent = ?2)
             WHERE id = ?1 AND ?1 NOT IN up
               AND (?2 = 0 OR EXISTS(SELECT 1 FROM bookmarks WHERE id = ?2 AND url IS NULL))",
            params![id, parent],
        )?;
        Ok(())
    }

    /// Deletes a bookmark, or a folder with everything in it.
    pub fn delete_bookmark(&self, id: i64) -> Result<()> {
        self.db.execute(
            "WITH RECURSIVE down(id) AS (SELECT ?1 UNION SELECT b.id FROM bookmarks b JOIN down ON b.parent = down.id)
             DELETE FROM bookmarks WHERE id IN down",
            [id],
        )?;
        Ok(())
    }

    /// Merges into folders of the same name and skips links already there. Returns how many were added.
    pub fn import_bookmarks(&mut self, nodes: &[Node]) -> Result<usize> {
        fn merge(db: &Connection, parent: i64, nodes: &[Node]) -> Result<usize> {
            let mut added = 0;
            for n in nodes {
                match n {
                    Node::Folder(_, children) if children.is_empty() => {}
                    Node::Folder(title, children) => {
                        let id = db
                            .prepare_cached("SELECT id FROM bookmarks WHERE parent = ?1 AND title = ?2 AND url IS NULL")?
                            .query_row(params![parent, title], |r| r.get(0))
                            .optional()?;
                        let id = match id {
                            Some(id) => id,
                            None => insert(db, parent, title, None)?,
                        };
                        added += merge(db, id, children)?;
                    }
                    Node::Link { title, url } if is_web(url) => {
                        let there = db
                            .prepare_cached("SELECT 1 FROM bookmarks WHERE parent = ?1 AND url = ?2")?
                            .exists(params![parent, url])?;
                        if !there {
                            insert(db, parent, if title.is_empty() { url } else { title }, Some(url))?;
                            added += 1;
                        }
                    }
                    Node::Link { .. } => {}
                }
            }
            Ok(added)
        }
        let tx = self.db.transaction()?;
        let n = merge(&tx, 0, nodes)?;
        tx.commit()?;
        Ok(n)
    }

    // ---- videos ----

    /// Remembers how far a video got. One that was just begun or has finished starts over next time.
    pub fn save_video(&self, url: &str, dur: f64, pos: f64) -> Result<()> {
        if pos < 10.0 || pos > dur - 15.0 {
            self.db.execute("DELETE FROM videos WHERE url = ?1", [url])?;
            return Ok(());
        }
        self.db
            .prepare_cached("INSERT OR REPLACE INTO videos VALUES(?1, ?2, ?3, ?4)")?
            .execute(params![url, dur, pos, unix_now()])?;
        // Keep the newest thousand.
        self.db
            .prepare_cached("DELETE FROM videos WHERE url IN (SELECT url FROM videos ORDER BY at DESC LIMIT -1 OFFSET 1000)")?
            .execute([])?;
        Ok(())
    }

    /// Where to continue. The length must match, because one page can show several videos.
    pub fn video(&self, url: &str, dur: f64) -> Option<f64> {
        self.db
            .query_row("SELECT pos FROM videos WHERE url = ?1 AND abs(dur - ?2) < 2", params![url, dur], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    // ---- new tab page ----

    pub fn save_icon(&self, site: &str, png: &[u8]) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO icons VALUES(?1, ?2)", params![site, png])?;
        Ok(())
    }

    pub fn icon(&self, site: &str) -> Option<Vec<u8>> {
        let mut q = self.db.prepare_cached("SELECT png FROM icons WHERE site = ?1").ok()?;
        q.query_row([site], |r| r.get(0)).optional().ok().flatten()
    }

    /// Sites by visits, most first, with the address and name to show.
    pub fn top_sites(&self, limit: usize) -> Result<Vec<Shortcut>> {
        let mut q = self.db.prepare("SELECT url, title, visits FROM history ORDER BY visits DESC, last DESC LIMIT 2000")?;
        let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?;
        let mut sites: Vec<(i64, Shortcut)> = Vec::new();
        for (url, title, visits) in rows.flatten() {
            let Some(site) = crate::blocker::site(&url) else { continue };
            // scheme://host/ and whatever follows it
            let host_end = url.find("://").and_then(|i| url[i + 3..].find('/').map(|j| i + 3 + j + 1)).unwrap_or(url.len());
            let front = host_end == url.len();
            let name = front && !title.is_empty() && title.chars().count() <= 20;
            match sites.iter_mut().find(|(_, s)| s.site == site) {
                Some((n, s)) => {
                    *n += visits;
                    if name {
                        s.title = title;
                    }
                }
                None => {
                    let shown = if name { title } else { site_name(site) };
                    sites.push((visits, Shortcut { site: site.into(), url: url[..host_end].into(), title: shown }));
                }
            }
        }
        sites.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
        Ok(sites.into_iter().map(|(_, s)| s).take(limit).collect())
    }

    /// The user's own shortcuts, then the most visited sites, then a few starters.
    pub fn shortcuts(&self, limit: usize) -> Result<Vec<Shortcut>> {
        let mut q = self.db.prepare("SELECT site, url, title, hidden FROM shortcuts ORDER BY rowid")?;
        let rows: Vec<(Shortcut, bool)> = q
            .query_map([], |r| Ok((Shortcut { site: r.get(0)?, url: r.get(1)?, title: r.get(2)? }, r.get(3)?)))?
            .flatten()
            .collect();
        let hidden: Vec<String> = rows.iter().filter(|(_, h)| *h).map(|(s, _)| s.site.clone()).collect();
        let mut out: Vec<Shortcut> = rows.into_iter().filter(|(_, h)| !h).map(|(s, _)| s).collect();
        let top = self.top_sites(limit * 3)?;
        let starters = STARTERS.iter().filter_map(|(url, title)| {
            Some(Shortcut { site: crate::blocker::site(url)?.into(), url: url.to_string(), title: title.to_string() })
        });
        for (i, s) in top.into_iter().map(|s| (limit, s)).chain(starters.map(|s| (STARTERS.len(), s))) {
            if out.len() < i && !hidden.contains(&s.site) && !out.iter().any(|o| o.site == s.site) {
                out.push(s);
            }
        }
        out.truncate(limit);
        Ok(out)
    }

    pub fn add_shortcut(&self, url: &str, title: &str) -> Result<()> {
        let Some(site) = crate::blocker::site(url) else { return Ok(()) };
        let short = title.chars().count() <= 24 && !title.is_empty();
        let name = if short { title.to_string() } else { site_name(site) };
        self.db.execute("INSERT OR REPLACE INTO shortcuts VALUES(?1, ?2, ?3, 0)", params![site, url, name])?;
        Ok(())
    }

    pub fn hide_shortcut(&self, site: &str) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO shortcuts VALUES(?1, '', '', 1)", [site])?;
        Ok(())
    }

    // ---- open tabs ----

    /// Saves this window's tabs in its own row. Returns the row to pass in next time.
    pub fn save_session(&self, own: Option<i64>, tabs: &[SavedTab]) -> Result<Option<i64>> {
        if tabs.is_empty() {
            if let Some(id) = own {
                self.delete_session(id)?;
            }
            return Ok(None);
        }
        let json = serde_json::to_string(tabs).unwrap_or_default();
        if let Some(id) = own {
            let n = self.db.execute("UPDATE sessions SET saved = ?2, tabs = ?3 WHERE id = ?1", params![id, unix_now(), json])?;
            if n > 0 {
                return Ok(own);
            }
        }
        self.db.execute("INSERT INTO sessions(saved, tabs) VALUES(?1, ?2)", params![unix_now(), json])?;
        let id = self.db.last_insert_rowid();
        self.db.execute(
            "DELETE FROM sessions WHERE id <> ?1 AND id NOT IN
             (SELECT id FROM sessions WHERE id <> ?1 ORDER BY saved DESC, id DESC LIMIT ?2)",
            params![id, KEEP_SESSIONS],
        )?;
        Ok(Some(id))
    }

    /// Earlier windows, newest first.
    pub fn sessions(&self, own: Option<i64>) -> Result<Vec<Session>> {
        let mut q = self.db.prepare("SELECT id, saved, tabs FROM sessions WHERE id <> ?1 ORDER BY saved DESC, id DESC")?;
        let rows = q.query_map([own.unwrap_or(-1)], |r| {
            let tabs: String = r.get(2)?;
            Ok(Session { id: r.get(0)?, saved: r.get(1)?, tabs: serde_json::from_str(&tabs).unwrap_or_default() })
        })?;
        Ok(rows.flatten().filter(|s| !s.tabs.is_empty()).collect())
    }

    pub fn delete_session(&self, id: i64) -> Result<()> {
        self.db.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        Ok(())
    }

    // ---- settings ----

    pub fn get(&self, key: &str) -> Option<String> {
        self.db.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional().ok().flatten()
    }

    pub fn set(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO settings VALUES(?1, ?2)", [key, value])?;
        Ok(())
    }
}

fn insert(db: &Connection, parent: i64, title: &str, url: Option<&str>) -> Result<i64> {
    db.prepare_cached(
        "INSERT INTO bookmarks(parent, title, url, pos)
         VALUES(?1, ?2, ?3, (SELECT ifnull(max(pos), 0) + 1 FROM bookmarks WHERE parent = ?1))",
    )?
    .execute(params![parent, title, url])?;
    Ok(db.last_insert_rowid())
}

fn like(search: &str) -> String {
    let s = search.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    format!("%{s}%")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(t: &str, u: &str) -> Node {
        Node::Link { title: t.into(), url: u.into() }
    }

    #[test]
    fn history_counts_and_searches() {
        let s = Store::in_memory().unwrap();
        s.visit("https://a.com/", "A").unwrap();
        s.visit("https://a.com/", "").unwrap();
        s.visit("https://b.com/100%", "B").unwrap();
        s.visit("about:blank", "x").unwrap();
        let all = s.history("", i64::MAX, 10).unwrap();
        assert_eq!(all.len(), 2);
        let a = s.history("a.com", i64::MAX, 10).unwrap();
        assert_eq!((a[0].visits, a[0].title.as_str()), (2, "A"));
        assert_eq!(s.history("%", i64::MAX, 10).unwrap().len(), 1);
        s.forget("https://a.com/").unwrap();
        assert_eq!(s.history("", i64::MAX, 10).unwrap().len(), 1);
        s.clear_history().unwrap();
        assert!(s.history("", i64::MAX, 10).unwrap().is_empty());
    }

    #[test]
    fn importing_twice_adds_nothing() {
        let mut s = Store::in_memory().unwrap();
        let nodes = [
            link("A", "https://a.com/"),
            Node::Folder("Work".into(), vec![link("B", "https://b.com/"), link("js", "javascript:alert(1)")]),
            Node::Folder("Empty".into(), vec![]),
        ];
        assert_eq!(s.import_bookmarks(&nodes).unwrap(), 2);
        assert_eq!(s.import_bookmarks(&nodes).unwrap(), 0);
        assert_eq!(s.bookmarks().unwrap().len(), 3);

        let v = [Visit { url: "https://a.com/".into(), title: "A".into(), visits: 7, last: 50 }];
        assert_eq!(s.import_history(&v).unwrap(), 1);
        assert_eq!(s.import_history(&v).unwrap(), 0);
        assert_eq!(s.history("", i64::MAX, 10).unwrap(), v);
    }

    #[test]
    fn folders_move_and_delete_safely() {
        let mut s = Store::in_memory().unwrap();
        s.import_bookmarks(&[Node::Folder("Out".into(), vec![Node::Folder("In".into(), vec![link("A", "https://a.com/")])])])
            .unwrap();
        let id = |s: &Store, t: &str| s.bookmarks().unwrap().into_iter().find(|b| b.title == t).unwrap();
        let (out, inner, a) = (id(&s, "Out"), id(&s, "In"), id(&s, "A"));
        s.move_bookmark(out.id, inner.id).unwrap();
        assert_eq!(id(&s, "Out").parent, 0, "a folder must not go inside itself");
        s.move_bookmark(inner.id, a.id).unwrap();
        assert_eq!(id(&s, "In").parent, out.id, "a link is not a folder");
        s.move_bookmark(a.id, 0).unwrap();
        assert_eq!(id(&s, "A").parent, 0);
        s.delete_bookmark(out.id).unwrap();
        assert_eq!(s.bookmarks().unwrap().len(), 1);
    }

    #[test]
    fn sessions_are_kept_per_window() {
        let s = Store::in_memory().unwrap();
        let tab = |u: &str| SavedTab { url: u.into(), title: "T".into(), pinned: false, keep: true, active: true };
        let old = r#"{"url":"https://a.com/","title":"T","pinned":true,"active":false}"#;
        assert!(!serde_json::from_str::<SavedTab>(old).unwrap().keep);
        let first = s.save_session(None, &[tab("https://a.com/")]).unwrap();
        assert_eq!(s.save_session(first, &[tab("https://b.com/")]).unwrap(), first);
        assert!(s.sessions(first).unwrap().is_empty(), "a window does not offer its own tabs");
        assert_eq!(s.sessions(None).unwrap()[0].tabs, [tab("https://b.com/")]);

        // An empty window must not push out the tabs from before.
        assert_eq!(s.save_session(None, &[]).unwrap(), None);
        assert_eq!(s.sessions(None).unwrap().len(), 1);
        for _ in 0..10 {
            s.save_session(None, &[tab("https://c.com/")]).unwrap();
        }
        assert_eq!(s.sessions(None).unwrap().len(), KEEP_SESSIONS as usize + 1);
    }

    #[test]
    fn searches_come_back_as_suggestions() {
        let mut s = Store::in_memory().unwrap();
        let g = |t: &str| crate::address::search_url(t);
        for t in ["laptop charger", "laptop charger", "Laptop stand", "best laptop"] {
            s.visit(&g(t), "x - Google Search").unwrap();
        }
        s.visit("https://shop.test/laptops", "Laptops on sale").unwrap();
        let texts = |s: &Store, t: &str| s.suggest(t, 8).unwrap().into_iter().map(|x| x.text).collect::<Vec<_>>();
        assert_eq!(texts(&s, "lap"), ["laptop charger", "Laptop stand", "best laptop", "Laptops on sale"]);
        assert_eq!(s.suggest("lap", 8).unwrap()[3].url.as_deref(), Some("https://shop.test/laptops"));
        assert!(texts(&s, "zzz").is_empty() && texts(&s, "").is_empty() && texts(&s, "%").is_empty());
        s.forget_search("laptop charger").unwrap();
        assert_eq!(texts(&s, "laptop c"), Vec::<String>::new());
        s.clear_history().unwrap();
        assert!(texts(&s, "lap").is_empty());
        // Searches made in the other browser count as well.
        s.import_history(&[Visit { url: g("moti sot"), title: String::new(), visits: 3, last: 9 }]).unwrap();
        assert_eq!(texts(&s, "mot"), ["moti sot"]);
    }

    #[test]
    fn videos_continue() {
        let s = Store::in_memory().unwrap();
        let u = "https://www.youtube.com/watch?v=1";
        assert_eq!(s.video(u, 600.0), None);
        s.save_video(u, 600.0, 200.5).unwrap();
        assert_eq!(s.video(u, 600.4), Some(200.5));
        assert_eq!(s.video(u, 90.0), None, "another video on the same page");
        s.save_video(u, 600.0, 599.0).unwrap();
        assert_eq!(s.video(u, 600.0), None, "finished videos start over");
        s.save_video(u, 600.0, 100.0).unwrap();
        s.clear_history().unwrap();
        assert_eq!(s.video(u, 600.0), None);
    }

    #[test]
    fn shortcuts_follow_use() {
        let s = Store::in_memory().unwrap();
        let names = |s: &Store| s.shortcuts(12).unwrap().into_iter().map(|s| s.title).collect::<Vec<_>>();
        assert_eq!(names(&s), STARTERS.map(|s| s.1));
        for _ in 0..3 {
            s.visit("https://www.bbc.co.uk/news/1", "A very long headline about something").unwrap();
        }
        s.visit("https://www.twitch.tv/", "Twitch").unwrap();
        s.visit("https://www.youtube.com/watch?v=1", "x").unwrap();
        let all = s.shortcuts(12).unwrap();
        assert_eq!((all[0].title.as_str(), all[0].url.as_str()), ("BBC", "https://www.bbc.co.uk/"));
        assert_eq!(all.iter().filter(|x| x.site == "youtube.com").count(), 1);
        assert!(names(&s).contains(&"Twitch".to_string()));
        s.hide_shortcut("bbc.co.uk").unwrap();
        assert!(!names(&s).contains(&"BBC".to_string()));
        s.add_shortcut("https://www.bbc.co.uk/sport", "Sport").unwrap();
        assert_eq!(names(&s)[0], "Sport");
        assert_eq!(site_name("en.wikipedia.org"), "Wikipedia");
        assert_eq!(site_name("localhost"), "Localhost");
        assert_eq!(site_name("192.168.1.1"), "192.168.1.1");
    }

    #[test]
    fn star_toggles() {
        let s = Store::in_memory().unwrap();
        assert!(s.toggle_bookmark("https://a.com/", "A").unwrap());
        assert!(s.is_bookmarked("https://a.com/"));
        assert!(!s.toggle_bookmark("https://a.com/", "A").unwrap());
        assert!(!s.is_bookmarked("https://a.com/"));
    }

    #[test]
    fn addresses_complete_from_history() {
        let s = Store::in_memory().unwrap();
        for _ in 0..3 {
            s.visit("https://www.youtube.com/watch?v=1", "").unwrap();
        }
        s.visit("http://yours.local/page", "").unwrap();
        let c = |t: &str| s.complete(t);
        assert_eq!(c("yo"), Some(("youtube.com".into(), "https://www.youtube.com".into())));
        assert_eq!(c("You"), Some(("Youtube.com".into(), "https://www.youtube.com".into())));
        assert_eq!(c("your"), Some(("yours.local".into(), "http://yours.local".into())));
        assert_eq!(c("youtube.com/w").unwrap().1, "https://www.youtube.com/watch?v=1");
        assert_eq!(c("zzz"), None);
        assert_eq!(c("yo yo"), None);
    }
}

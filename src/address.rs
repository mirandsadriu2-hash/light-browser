//! Turns what the user typed into the address bar into a URL.

use std::cell::Cell;

/// Name in the settings, name on screen, address.
pub const ENGINES: [(&str, &str, &str); 4] = [
    ("google", "Google", "https://www.google.com/search?q="),
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q="),
    ("bing", "Bing", "https://www.bing.com/search?q="),
    ("brave", "Brave Search", "https://search.brave.com/search?q="),
];

thread_local! {
    static SEARCH: Cell<&'static str> = const { Cell::new(ENGINES[0].2) };
}

/// Unknown names fall back to the first engine.
pub fn set_engine(name: &str) {
    let e = ENGINES.iter().find(|e| e.0 == name).unwrap_or(&ENGINES[0]);
    SEARCH.set(e.2);
}

/// Makes any text safe as one part of an address.
pub fn encode(text: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~".contains(&b);
    text.bytes().map(|b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn search_url(text: &str) -> String {
    let mut out = String::from(SEARCH.get());
    for b in text.trim().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The words searched for, if this is a results page of a search engine.
pub fn search_text(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let (place, query) = rest.split('#').next()?.split_once('?')?;
    let (host, path) = place.split_once('/').unwrap_or((place, ""));
    let host = host.strip_prefix("www.").unwrap_or(host);
    let known = match path {
        "search" => host.starts_with("google.") || host == "bing.com" || host == "search.brave.com",
        "" => host == "duckduckgo.com",
        _ => false,
    };
    if !known {
        return None;
    }
    let raw = query.split('&').find_map(|p| p.strip_prefix("q="))?;
    let mut bytes = Vec::with_capacity(raw.len());
    let mut it = raw.bytes();
    while let Some(b) = it.next() {
        bytes.push(match b {
            b'+' => b' ',
            b'%' => {
                let hex = [it.next()?, it.next()?];
                u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?
            }
            _ => b,
        });
    }
    let text = String::from_utf8(bytes).ok()?;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty() && text.len() <= 200).then_some(text)
}

/// Returns `None` when there is nothing to open.
pub fn resolve(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();

    if ["http://", "https://", "file://"].iter().any(|s| lower.starts_with(s)) {
        return Some(text.replace(' ', "%20"));
    }
    if ["about:", "edge:", "data:", "view-source:"].iter().any(|s| lower.starts_with(s)) {
        return Some(text.to_string());
    }
    // A Windows path such as C:\page.html
    let b = text.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
        let path = text.replace('\\', "/").replace('%', "%25").replace(' ', "%20").replace('#', "%23");
        return Some(format!("file:///{path}"));
    }
    if text.chars().any(char::is_whitespace) {
        return Some(search_url(text));
    }

    let authority = text.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok());
    if port_ok && !authority.contains('@') {
        if host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::Ipv4Addr>().is_ok() {
            // Local servers and routers rarely have a certificate.
            return Some(format!("http://{text}"));
        }
        if looks_like_domain(host) {
            return Some(format!("https://{text}"));
        }
    }
    Some(search_url(text))
}

fn looks_like_domain(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    let labels_ok = labels
        .iter()
        .all(|l| !l.is_empty() && l.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_'));
    let tld = labels.last().copied().unwrap_or("");
    labels.len() >= 2 && labels_ok && tld.chars().count() >= 2 && !tld.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> String {
        resolve(s).unwrap()
    }

    #[test]
    fn empty_opens_nothing() {
        assert_eq!(resolve("   "), None);
    }

    #[test]
    fn full_urls_are_kept() {
        assert_eq!(r("https://a.com/x?y=1#z"), "https://a.com/x?y=1#z");
        assert_eq!(r("HTTP://a.com"), "HTTP://a.com");
        assert_eq!(r("about:blank"), "about:blank");
    }

    #[test]
    fn domains_get_https() {
        assert_eq!(r("example.com"), "https://example.com");
        assert_eq!(r(" example.co.uk/a b"), search_url("example.co.uk/a b"));
        assert_eq!(r("example.com:8443/x"), "https://example.com:8443/x");
        assert_eq!(r("münchen.de"), "https://münchen.de");
    }

    #[test]
    fn local_addresses_get_http() {
        assert_eq!(r("localhost:3000/app"), "http://localhost:3000/app");
        assert_eq!(r("192.168.1.1"), "http://192.168.1.1");
    }

    #[test]
    fn everything_else_searches() {
        assert_eq!(r("rust tabs"), "https://www.google.com/search?q=rust+tabs");
        assert_eq!(r("hello"), search_url("hello"));
        assert_eq!(r("3.14"), search_url("3.14"));
        assert_eq!(r("c++ & ë"), "https://www.google.com/search?q=c%2B%2B+%26+%C3%AB");
        assert_eq!(r("me@example.com"), search_url("me@example.com"));
        assert_eq!(r("javascript:alert(1)"), search_url("javascript:alert(1)"));
    }

    #[test]
    fn searches_are_recognised() {
        for text in ["moti sot", "c++ & ë 100%"] {
            assert_eq!(search_text(&search_url(text)).as_deref(), Some(text));
        }
        assert_eq!(search_text("https://www.google.de/search?client=x&q=a%20b&hl=de").as_deref(), Some("a b"));
        assert_eq!(search_text("https://duckduckgo.com/?q=hi&t=h").as_deref(), Some("hi"));
        assert_eq!(search_text("https://example.com/search?q=a"), None);
        assert_eq!(search_text("https://www.google.com/search?q=%zz"), None);
        assert_eq!(search_text("https://www.google.com/maps?q=a"), None);
    }

    #[test]
    fn search_engine_can_change() {
        set_engine("duckduckgo");
        assert_eq!(r("a b"), "https://duckduckgo.com/?q=a+b");
        set_engine("nonsense");
        assert_eq!(r("a b"), "https://www.google.com/search?q=a+b");
    }

    #[test]
    fn windows_paths_become_file_urls() {
        assert_eq!(r(r"C:\my docs\a#1.html"), "file:///C:/my%20docs/a%231.html");
    }
}

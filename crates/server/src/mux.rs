//! Go 1.22+ `net/http.ServeMux` routing, ported rule for rule.
//!
//! The client and the contract depend on ServeMux's exact behaviour, which no
//! Rust router reproduces: literal segments beat wildcards per segment, HEAD
//! falls back to GET, a path that matches only under other methods gets 405 with
//! a sorted `Allow` (HEAD added next to GET), unclean paths (`//`, `..`) and a
//! missing trailing slash on a subtree pattern get a 307 to the clean URL.
//! Sources: net/http/server.go (findHandler, matchOrRedirect, matchingMethods,
//! exactMatch, cleanPath) and net/http/routing_tree.go (Go 1.26).

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(String),
    Wild,
    /// `{name...}` or the anonymous tail of a pattern ending in "/".
    Multi {
        named: bool,
    },
}

fn parse_segments(pattern: &str) -> Vec<Segment> {
    assert!(
        pattern.starts_with('/'),
        "pattern must start with /: {pattern}"
    );
    let mut segments = Vec::new();
    let mut rest = &pattern[1..];
    loop {
        if rest.is_empty() {
            // Pattern ended in "/": an anonymous multi wildcard matches the subtree.
            segments.push(Segment::Multi { named: false });
            break;
        }
        let (seg, tail) = match rest.find('/') {
            Some(i) => (&rest[..i], Some(&rest[i + 1..])),
            None => (rest, None),
        };
        if seg == "{$}" {
            segments.push(Segment::Literal("/".into()));
            break;
        } else if seg.starts_with('{') && seg.ends_with("...}") {
            segments.push(Segment::Multi { named: true });
            break;
        } else if seg.starts_with('{') && seg.ends_with('}') {
            segments.push(Segment::Wild);
        } else {
            segments.push(Segment::Literal(path_unescape(seg)));
        }
        match tail {
            Some(t) => rest = t,
            None => break,
        }
    }
    segments
}

#[derive(Default)]
struct Node {
    route: Option<(usize, usize)>, // (route index, segment count)
    last_multi: bool,
    /// The multi wildcard is named (`{x...}`), so it yields a match value.
    named_multi: bool,
    children: HashMap<String, Node>,
    empty_child: Option<Box<Node>>,
    multi_child: Option<Box<Node>>,
}

impl Node {
    fn add(&mut self, segs: &[Segment], route: usize, count: usize) {
        match segs.first() {
            None => {
                assert!(self.route.is_none(), "duplicate pattern");
                self.route = Some((route, count));
                self.last_multi = false;
            }
            Some(Segment::Multi { named }) => {
                let child = self.multi_child.get_or_insert_with(Default::default);
                assert!(child.route.is_none(), "duplicate pattern");
                child.route = Some((route, count));
                child.last_multi = true;
                child.named_multi = *named;
            }
            Some(Segment::Wild) => {
                self.empty_child
                    .get_or_insert_with(Default::default)
                    .add(&segs[1..], route, count)
            }
            Some(Segment::Literal(s)) => {
                self.children
                    .entry(s.clone())
                    .or_default()
                    .add(&segs[1..], route, count)
            }
        }
    }

    /// routing_tree.go matchPath.
    fn match_path<'a>(
        &'a self,
        path: &str,
        mut matches: Vec<String>,
    ) -> Option<(&'a Node, Vec<String>)> {
        if path.is_empty() {
            return self.route.map(|_| (self, matches));
        }
        let (seg, rest) = first_segment(path);
        if let Some(child) = self.children.get(&seg)
            && let Some(found) = child.match_path(rest, matches.clone())
        {
            return Some(found);
        }
        if seg != "/"
            && let Some(child) = &self.empty_child
        {
            let mut with = matches.clone();
            with.push(seg.clone());
            if let Some(found) = child.match_path(rest, with) {
                return Some(found);
            }
        }
        if let Some(child) = &self.multi_child {
            if child.named_multi {
                matches.push(path_unescape(&path[1..]));
            }
            return Some((child, matches));
        }
        None
    }
}

fn first_segment(path: &str) -> (String, &str) {
    if path == "/" {
        return ("/".into(), "");
    }
    let p = &path[1..];
    let i = p.find('/').unwrap_or(p.len());
    (path_unescape(&p[..i]), &p[i..])
}

/// url.PathUnescape, returning the input unchanged when an escape is
/// malformed.
///
/// Go's result is raw bytes and may not be UTF-8; a Rust String cannot hold
/// that, so each byte of an invalid sequence becomes a NUL. That keeps what
/// Go's handlers observe: the byte length and rune count, TrimSpace (neither
/// is a space), and inequality with every real id; and PostgreSQL refuses a
/// NUL in text exactly as it refuses invalid UTF-8 (SQLSTATE 22021), so a
/// handler that reaches the database fails as Go's does.
pub fn path_unescape(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = |b: u8| (b as char).to_digit(16);
            match (
                bytes.get(i + 1).and_then(|b| hex(*b)),
                bytes.get(i + 2).and_then(|b| hex(*b)),
            ) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                }
                _ => return s.to_string(),
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    bytes_with_nul(&out)
}

/// `bytes` as a String, each byte of an invalid UTF-8 sequence a NUL.
pub(crate) fn bytes_with_nul(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
        out.extend(std::iter::repeat_n('\0', chunk.invalid().len()));
    }
    out
}

/// Go path.Clean.
pub(crate) fn path_clean(p: &str) -> String {
    if p.is_empty() {
        return ".".into();
    }
    let rooted = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in p.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    match (rooted, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".into(),
        (false, false) => joined,
    }
}

/// net/http cleanPath: path.Clean that keeps a trailing slash.
pub fn clean_path(p: &str) -> String {
    if p.is_empty() {
        return "/".into();
    }
    let p = if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    };
    let mut np = path_clean(&p);
    if p.ends_with('/') && np != "/" {
        if p.len() == np.len() + 1 && p.starts_with(&np) {
            np = p;
        } else {
            np.push('/');
        }
    }
    np
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Matched route index and the wildcard values in order.
    Route(usize, Vec<String>),
    /// 307 to this URL (clean path or trailing slash).
    Redirect(String),
    /// 405 with this `Allow` value.
    MethodNotAllowed(String),
    NotFound,
}

pub struct Mux {
    methods: HashMap<String, Node>,
}

impl Mux {
    pub fn new(routes: &[(&str, &str)]) -> Self {
        let mut methods: HashMap<String, Node> = HashMap::new();
        for (index, (method, pattern)) in routes.iter().enumerate() {
            let segs = parse_segments(pattern);
            let count = segs.len();
            methods
                .entry(method.to_string())
                .or_default()
                .add(&segs, index, count);
        }
        Mux { methods }
    }

    fn match_method_and_path(&self, method: &str, path: &str) -> Option<(&Node, Vec<String>)> {
        if let Some(found) = self
            .methods
            .get(method)
            .and_then(|n| n.match_path(path, Vec::new()))
        {
            return Some(found);
        }
        if method == "HEAD" {
            return self
                .methods
                .get("GET")
                .and_then(|n| n.match_path(path, Vec::new()));
        }
        None
    }

    fn exact_match(node: Option<&Node>, path: &str) -> bool {
        let Some(n) = node else { return false };
        if !n.last_multi {
            return true;
        }
        if !path.is_empty() && !path.ends_with('/') {
            return false;
        }
        let (_, count) = n.route.expect("matched node has a route");
        count == path.matches('/').count()
    }

    fn matching_methods(&self, path: &str) -> String {
        let mut set: Vec<&str> = Vec::new();
        for (method, node) in &self.methods {
            let hit = node.match_path(path, Vec::new()).is_some()
                || (!path.ends_with('/')
                    && node.match_path(&format!("{path}/"), Vec::new()).is_some());
            if hit {
                set.push(method);
            }
        }
        if set.contains(&"GET") && !set.contains(&"HEAD") {
            set.push("HEAD");
        }
        set.sort_unstable();
        set.join(", ")
    }

    /// server.go findHandler. `escaped_path` is the request path as sent;
    /// `raw_query` is appended to redirects. A CONNECT path is matched as it
    /// is: only the trailing-slash redirect applies to it, so the empty path
    /// of `CONNECT host:port` is not found where any other method is sent
    /// to "/".
    pub fn find(&self, method: &str, escaped_path: &str, raw_query: Option<&str>) -> Outcome {
        // findHandler: "CONNECT requests are not canonicalized".
        let connect = method == "CONNECT";
        let path = if connect {
            escaped_path.to_string()
        } else {
            clean_path(escaped_path)
        };
        let with_query = |p: &str| match raw_query {
            Some(q) if !q.is_empty() => format!("{p}?{q}"),
            _ => p.to_string(),
        };
        // matchOrRedirect
        let found = self.match_method_and_path(method, &path);
        if !Self::exact_match(found.as_ref().map(|(n, _)| *n), &path)
            && !path.ends_with('/')
            && !path.is_empty()
        {
            let slashed = format!("{path}/");
            let n2 = self.match_method_and_path(method, &slashed);
            if Self::exact_match(n2.as_ref().map(|(n, _)| *n), &slashed) {
                return Outcome::Redirect(with_query(&slashed));
            }
        }
        if !connect && path != escaped_path {
            return Outcome::Redirect(with_query(&path));
        }
        match found {
            Some((node, matches)) => Outcome::Route(node.route.expect("route").0, matches),
            None => {
                let allow = self.matching_methods(&path);
                if allow.is_empty() {
                    Outcome::NotFound
                } else {
                    Outcome::MethodNotAllowed(allow)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescape_keeps_go_bytes() {
        assert_eq!(path_unescape("a%20b"), "a b");
        // A malformed escape leaves the segment as it is.
        assert_eq!(path_unescape("a%zzb"), "a%zzb");
        // Each byte of an invalid sequence is one NUL: Go's length and rune
        // count stay the same, and PostgreSQL refuses it as it refuses the
        // raw bytes.
        assert_eq!(path_unescape("%FF"), "\0");
        assert_eq!(path_unescape("ab%C3"), "ab\0");
        assert_eq!(path_unescape("%E2%82%20"), "\0\0 ");
        assert_eq!(path_unescape("%C3%A9"), "\u{e9}");
    }

    fn mux() -> Mux {
        Mux::new(&[
            ("GET", "/api/health"),
            ("POST", "/api/auth/login"),
            ("GET", "/api/users/{userId}/profile"),
            ("PATCH", "/api/users/me/profile"),
            ("GET", "/api/uploads/"),
            ("GET", "/api/files/{path...}"),
            ("DELETE", "/api/servers/{serverId}"),
            ("POST", "/api/servers/join"),
        ])
    }

    #[test]
    fn clean_path_matches_go() {
        for (input, want) in [
            ("", "/"),
            ("/", "/"),
            ("/a//b", "/a/b"),
            ("/a/../b", "/b"),
            ("/a/./b/", "/a/b/"),
            ("/a/b//", "/a/b/"),
            ("/..", "/"),
            ("a", "/a"),
            ("/api/auth/../health", "/api/health"),
        ] {
            assert_eq!(clean_path(input), want, "{input}");
        }
    }

    #[test]
    fn routes_redirects_and_errors_like_servemux() {
        let m = mux();
        assert_eq!(
            m.find("GET", "/api/health", None),
            Outcome::Route(0, vec![])
        );
        assert_eq!(
            m.find("HEAD", "/api/health", None),
            Outcome::Route(0, vec![])
        );
        assert_eq!(
            m.find("POST", "/api/health", None),
            Outcome::MethodNotAllowed("GET, HEAD".into())
        );
        assert_eq!(
            m.find("OPTIONS", "/api/auth/login", None),
            Outcome::MethodNotAllowed("POST".into())
        );
        assert_eq!(m.find("GET", "/api/health/", None), Outcome::NotFound);
        assert_eq!(m.find("GET", "/API/HEALTH", None), Outcome::NotFound);
        assert_eq!(
            m.find("GET", "/api//health", Some("x=1")),
            Outcome::Redirect("/api/health?x=1".into())
        );
        assert_eq!(
            m.find("GET", "/api/auth/../health", None),
            Outcome::Redirect("/api/health".into())
        );
        // A wildcard pattern under another method catches the path: 405 names it.
        assert_eq!(
            m.find("GET", "/api/users/me/profile", None),
            Outcome::Route(2, vec!["me".into()])
        );
        assert_eq!(
            m.find("PUT", "/api/users/me/profile", None),
            Outcome::MethodNotAllowed("GET, HEAD, PATCH".into())
        );
        // Literal beats wildcard per segment; other methods on the literal path give 405.
        assert_eq!(
            m.find("POST", "/api/servers/join", None),
            Outcome::Route(7, vec![])
        );
        assert_eq!(
            m.find("GET", "/api/servers/join", None),
            Outcome::MethodNotAllowed("DELETE, POST".into())
        );
        // Subtree patterns: missing slash redirects, deeper paths match.
        assert_eq!(
            m.find("GET", "/api/uploads", None),
            Outcome::Redirect("/api/uploads/".into())
        );
        assert_eq!(
            m.find("GET", "/api/uploads/a/b", None),
            Outcome::Route(4, vec![])
        );
        assert_eq!(
            m.find("GET", "/api/files/a%2Fb/c", None),
            Outcome::Route(5, vec!["a/b/c".into()])
        );
    }

    /// findHandler: "CONNECT requests are not canonicalized". Measured on
    /// Go: `CONNECT host:port` (an empty path) and `CONNECT /api//health`
    /// are 404, where GET is sent to the cleaned path.
    #[test]
    fn a_connect_path_is_not_cleaned() {
        let m = mux();
        assert_eq!(m.find("GET", "", None), Outcome::Redirect("/".into()));
        assert_eq!(
            m.find("GET", "", Some("x=1")),
            Outcome::Redirect("/?x=1".into())
        );
        assert_eq!(m.find("CONNECT", "", None), Outcome::NotFound);
        assert_eq!(m.find("CONNECT", "/", None), Outcome::NotFound);
        assert_eq!(m.find("CONNECT", "/api//health", None), Outcome::NotFound);
        assert_eq!(
            m.find("CONNECT", "/api/auth/../health", None),
            Outcome::NotFound
        );
        // What is left for CONNECT: the methods of a pattern its path
        // matches as sent, with or without the subtree's slash.
        assert_eq!(
            m.find("CONNECT", "/api/health", None),
            Outcome::MethodNotAllowed("GET, HEAD".into())
        );
        assert_eq!(
            m.find("CONNECT", "/api/uploads", None),
            Outcome::MethodNotAllowed("GET, HEAD".into())
        );
    }
}

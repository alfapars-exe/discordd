//! models/profile_showcase.go: the document, its Go struct decoding and
//! encoding, and Validate. Vectors from Go itself:
//! tools/showcase-vectors.go.

use crate::gojson::{self, Value};
use crate::goresp::{Obj, json_string};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Theme {
    pub primary: String,
    pub secondary: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Widget {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub game: String,
    pub url: String,
    pub items: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Link {
    pub id: String,
    pub label: String,
    pub url: String,
    pub visible: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Showcase {
    pub scope_server_id: String,
    pub theme: Theme,
    pub watching: String,
    pub widgets: Option<Vec<Widget>>,
    pub links: Option<Vec<Link>>,
    pub version: i64,
    pub updated_at: String,
}

// ---------------------------------------------------------------- decoding

/// encoding/json struct decoding state: a type error (or, when `strict`, an
/// unknown field) is remembered and decoding goes on, as Go does.
pub struct Decoder {
    pub strict: bool,
    pub failed: bool,
}

impl Decoder {
    /// The field `key` names: an exact match, else a case-folded one.
    fn field(&mut self, names: &[&str], key: &str) -> Option<usize> {
        let found = names.iter().position(|n| *n == key).or_else(|| {
            let folded = gojson::fold(key);
            names.iter().position(|n| gojson::fold(n) == folded)
        });
        if found.is_none() && self.strict {
            self.failed = true;
        }
        found
    }

    fn string(&mut self, dst: &mut String, v: Value) {
        match v {
            Value::Null => {}
            Value::Str(s) => *dst = s,
            _ => self.failed = true,
        }
    }

    fn boolean(&mut self, dst: &mut bool, v: Value) {
        match v {
            Value::Null => {}
            Value::Bool(b) => *dst = b,
            _ => self.failed = true,
        }
    }

    /// An int64 field: strconv.ParseInt of the literal.
    pub fn int(&mut self, dst: &mut i64, v: Value) {
        match v {
            Value::Null => {}
            Value::Num(n) => match n.parse::<i64>() {
                Ok(i) => *dst = i,
                Err(_) => self.failed = true,
            },
            _ => self.failed = true,
        }
    }

    /// A slice: null makes it nil; an array decodes element i into the
    /// existing element i when there is one, then cuts the slice to length.
    fn slice<T: Default>(
        &mut self,
        dst: &mut Option<Vec<T>>,
        v: Value,
        mut elem: impl FnMut(&mut Self, &mut T, Value),
    ) {
        match v {
            Value::Null => *dst = None,
            Value::Array(items) => {
                let vec = dst.get_or_insert_with(Vec::new);
                let n = items.len();
                for (i, item) in items.into_iter().enumerate() {
                    if i >= vec.len() {
                        vec.push(T::default());
                    }
                    elem(self, &mut vec[i], item);
                }
                vec.truncate(n);
            }
            _ => self.failed = true,
        }
    }

    fn object(&mut self, v: Value, mut member: impl FnMut(&mut Self, String, Value)) {
        match v {
            Value::Null => {}
            Value::Object(members) => {
                for (k, v) in members {
                    member(self, k, v);
                }
            }
            _ => self.failed = true,
        }
    }

    fn theme(&mut self, t: &mut Theme, v: Value) {
        self.object(v, |d, k, v| match d.field(&["primary", "secondary"], &k) {
            Some(0) => d.string(&mut t.primary, v),
            Some(_) => d.string(&mut t.secondary, v),
            None => {}
        });
    }

    fn widget(&mut self, w: &mut Widget, v: Value) {
        const F: [&str; 6] = ["id", "type", "title", "game", "url", "items"];
        self.object(v, |d, k, v| match d.field(&F, &k) {
            Some(0) => d.string(&mut w.id, v),
            Some(1) => d.string(&mut w.kind, v),
            Some(2) => d.string(&mut w.title, v),
            Some(3) => d.string(&mut w.game, v),
            Some(4) => d.string(&mut w.url, v),
            Some(_) => d.slice(&mut w.items, v, |d, s, v| d.string(s, v)),
            None => {}
        });
    }

    fn link(&mut self, l: &mut Link, v: Value) {
        self.object(v, |d, k, v| {
            match d.field(&["id", "label", "url", "visible"], &k) {
                Some(0) => d.string(&mut l.id, v),
                Some(1) => d.string(&mut l.label, v),
                Some(2) => d.string(&mut l.url, v),
                Some(_) => d.boolean(&mut l.visible, v),
                None => {}
            }
        });
    }

    pub fn showcase(&mut self, s: &mut Showcase, v: Value) {
        const F: [&str; 7] = [
            "scope_server_id",
            "theme",
            "watching",
            "widgets",
            "links",
            "version",
            "updated_at",
        ];
        self.object(v, |d, k, v| match d.field(&F, &k) {
            Some(0) => d.string(&mut s.scope_server_id, v),
            Some(1) => d.theme(&mut s.theme, v),
            Some(2) => d.string(&mut s.watching, v),
            Some(3) => d.slice(&mut s.widgets, v, |d, w, v| d.widget(w, v)),
            Some(4) => d.slice(&mut s.links, v, |d, l, v| d.link(l, v)),
            Some(5) => d.int(&mut s.version, v),
            Some(_) => d.string(&mut s.updated_at, v),
            None => {}
        });
    }
}

/// json.Unmarshal(raw, &out) for a stored document; None on any error.
pub fn unmarshal(raw: &[u8]) -> Option<Showcase> {
    let doc = gojson::parse_document(raw)?;
    let mut d = Decoder {
        strict: false,
        failed: false,
    };
    let mut s = Showcase::default();
    d.showcase(&mut s, doc);
    (!d.failed).then_some(s)
}

/// The PUT body: struct{ExpectedVersion int64; Showcase ProfileShowcase}
/// decoded with DisallowUnknownFields from the first JSON value of `body`.
pub fn decode_put(body: &[u8]) -> Option<(i64, Showcase)> {
    let gojson::Scan::Complete(end) = gojson::scan_first(body) else {
        return None;
    };
    let doc = gojson::parse_document(&body[..end])?;
    let mut d = Decoder {
        strict: true,
        failed: false,
    };
    let (mut expected, mut showcase) = (0i64, Showcase::default());
    d.object(doc, |d, k, v| {
        match d.field(&["expected_version", "showcase"], &k) {
            Some(0) => d.int(&mut expected, v),
            Some(_) => d.showcase(&mut showcase, v),
            None => {}
        }
    });
    (!d.failed).then_some((expected, showcase))
}

// ---------------------------------------------------------------- encoding

fn omit(o: Obj, key: &str, value: &str) -> Obj {
    if value.is_empty() {
        o
    } else {
        o.str(key, value)
    }
}

fn array<T>(items: &Option<Vec<T>>, each: impl Fn(&T) -> String) -> String {
    match items {
        None => "null".into(),
        Some(v) => format!("[{}]", v.iter().map(each).collect::<Vec<_>>().join(",")),
    }
}

/// json.Marshal(models.ProfileShowcase).
pub fn marshal(s: &Showcase) -> String {
    let theme = Obj::new()
        .str("primary", &s.theme.primary)
        .str("secondary", &s.theme.secondary)
        .finish();
    let widgets = array(&s.widgets, |w| {
        let mut o = Obj::new().str("id", &w.id).str("type", &w.kind);
        o = omit(o, "title", &w.title);
        o = omit(o, "game", &w.game);
        o = omit(o, "url", &w.url);
        if let Some(items) = w.items.as_ref().filter(|i| !i.is_empty()) {
            let list: Vec<String> = items.iter().map(|i| json_string(i)).collect();
            o = o.raw("items", &format!("[{}]", list.join(",")));
        }
        o.finish()
    });
    let links = array(&s.links, |l| {
        Obj::new()
            .str("id", &l.id)
            .str("label", &l.label)
            .str("url", &l.url)
            .bool("visible", l.visible)
            .finish()
    });
    let mut o = omit(Obj::new(), "scope_server_id", &s.scope_server_id).raw("theme", &theme);
    o = omit(o, "watching", &s.watching)
        .raw("widgets", &widgets)
        .raw("links", &links)
        .raw("version", &s.version.to_string());
    omit(o, "updated_at", &s.updated_at).finish()
}

// ---------------------------------------------------------------- validation

const WIDGET_TYPES: [&str; 5] = [
    "favorite_game",
    "liked_games",
    "rotation_games",
    "wishlist",
    "game_link",
];

/// strings.TrimSpace.
fn trim(s: &str) -> String {
    s.trim_matches(char::is_whitespace).to_string()
}

fn runes(s: &str) -> usize {
    s.chars().count()
}

/// NormalizeCollections.
pub fn normalize(s: &mut Showcase) {
    s.widgets.get_or_insert_with(Vec::new);
    s.links.get_or_insert_with(Vec::new);
}

fn valid_optional_hex(s: &str) -> bool {
    s.is_empty()
        || (s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit()))
}

/// ProfileShowcase.Validate: false is ErrProfileShowcaseInvalid. Trims in
/// place as Go does.
pub fn validate(s: &mut Showcase) -> bool {
    normalize(s);
    let (widgets, links) = (s.widgets.as_mut().unwrap(), s.links.as_mut().unwrap());
    if runes(&trim(&s.watching)) > 80 || widgets.len() > 12 || links.len() > 12 {
        return false;
    }
    if !valid_optional_hex(&s.theme.primary) || !valid_optional_hex(&s.theme.secondary) {
        return false;
    }
    let mut ids = std::collections::HashSet::new();
    for w in widgets.iter_mut() {
        w.id = trim(&w.id);
        w.kind = trim(&w.kind);
        w.title = trim(&w.title);
        w.game = trim(&w.game);
        w.url = trim(&w.url);
        let items = w.items.as_deref().unwrap_or(&[]);
        if w.id.is_empty()
            || w.id.len() > 64
            || ids.contains(&w.id)
            || !WIDGET_TYPES.contains(&w.kind.as_str())
            || runes(&w.title) > 80
            || runes(&w.game) > 100
            || items.len() > 50
        {
            return false;
        }
        ids.insert(w.id.clone());
        if !w.url.is_empty() && !public_profile_url(&w.url) {
            return false;
        }
        if items.iter().any(|i| runes(&trim(i)) > 100) {
            return false;
        }
    }
    let mut ids = std::collections::HashSet::new();
    for l in links.iter_mut() {
        l.id = trim(&l.id);
        l.label = trim(&l.label);
        l.url = trim(&l.url);
        let label = runes(&l.label);
        if l.id.is_empty()
            || l.id.len() > 64
            || ids.contains(&l.id)
            || !(1..=40).contains(&label)
            || !public_profile_url(&l.url)
        {
            return false;
        }
        ids.insert(l.id.clone());
    }
    s.watching = trim(&s.watching);
    true
}

// ---------------------------------------------------------------- net/url
// Go 1.27.5 (the production toolchain), urlstrictcolons on (go.mod 1.26).

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Host,
    Zone,
    Other,
}

fn unhex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// shouldEscape(c, encodeHost) (encodeZone is the same set).
fn host_escapes(c: u8) -> bool {
    !(c.is_ascii_alphanumeric() || b"-_.~!$&'()*+,;=:[]<>\"".contains(&c))
}

/// net/url's unescape for the given mode; Err where Go fails.
fn unescape(s: &str, mode: Mode) -> Result<Vec<u8>, ()> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let (Some(h), Some(l)) = (
                b.get(i + 1).and_then(|c| unhex(*c)),
                b.get(i + 2).and_then(|c| unhex(*c)),
            ) else {
                return Err(());
            };
            let pct25 = &b[i..i + 3] == b"%25";
            let v = h << 4 | l;
            if mode == Mode::Host && h < 8 && !pct25 {
                return Err(());
            }
            if mode == Mode::Zone && !pct25 && v != b' ' && host_escapes(v) {
                return Err(());
            }
            out.push(v);
            i += 3;
        } else {
            if mode != Mode::Other && b[i] < 0x80 && host_escapes(b[i]) {
                return Err(());
            }
            out.push(b[i]);
            i += 1;
        }
    }
    Ok(out)
}

/// validOptionalPort.
fn valid_port(p: &str) -> bool {
    p.is_empty() || (p.starts_with(':') && p[1..].bytes().all(|c| c.is_ascii_digit()))
}

/// netip.ParseAddr(s) succeeding with an address that is not IPv4.
fn ipv6_literal(s: &[u8]) -> bool {
    let Ok(s) = std::str::from_utf8(s) else {
        return false;
    };
    let addr = match s.split_once('%') {
        Some((_, "")) => return false,
        Some((addr, _)) => addr,
        None => s,
    };
    addr.contains(':') && addr.parse::<std::net::Ipv6Addr>().is_ok()
}

/// parseHost for an http(s) URL: the unescaped host, else Err.
fn parse_host(host: &str) -> Result<Vec<u8>, ()> {
    match host.rfind('[') {
        Some(i) if i > 0 => Err(()),
        Some(_) => {
            let close = host.rfind(']').ok_or(())?;
            let port = &host[close + 1..];
            if !valid_port(port) {
                return Err(());
            }
            let port = unescape(port, Mode::Host)?;
            let inner = &host[1..close.max(1)];
            let mut name = match inner.find("%25") {
                Some(z) => {
                    let mut h = unescape(&inner[..z], Mode::Host)?;
                    h.extend(unescape(&inner[z..], Mode::Zone)?);
                    h
                }
                None => unescape(inner, Mode::Host)?,
            };
            if close == 0 || !ipv6_literal(&name) {
                return Err(());
            }
            let mut out = vec![b'['];
            out.append(&mut name);
            out.push(b']');
            out.extend(port);
            Ok(out)
        }
        None => {
            // Strict colons: the port starts at the first colon.
            if let Some(i) = host.find(':')
                && !valid_port(&host[i..])
            {
                return Err(());
            }
            unescape(host, Mode::Host)
        }
    }
}

/// URL.Hostname.
fn hostname(host: &[u8]) -> &[u8] {
    let mut h = host;
    if let Some(i) = h.iter().rposition(|&c| c == b':')
        && h[i + 1..].iter().all(u8::is_ascii_digit)
    {
        h = &h[..i];
    }
    if h.len() >= 2 && h[0] == b'[' && h[h.len() - 1] == b']' {
        h = &h[1..h.len() - 1];
    }
    h
}

/// validPublicProfileURL: url.Parse succeeds, the scheme is http or https,
/// there is a host name and no user info, at most 2048 bytes.
pub fn public_profile_url(raw: &str) -> bool {
    if raw.len() > 2048 {
        return false;
    }
    let (rest, fragment) = raw.split_once('#').unwrap_or((raw, ""));
    if rest.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    // getScheme.
    let Some(colon) =
        rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    else {
        return false;
    };
    if rest.as_bytes()[colon] != b':' || colon == 0 || !rest.as_bytes()[0].is_ascii_alphabetic() {
        return false;
    }
    let scheme = rest[..colon].to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return false;
    }
    let rest = &rest[colon + 1..];
    let rest = if rest.ends_with('?') && rest.matches('?').count() == 1 {
        &rest[..rest.len() - 1]
    } else {
        rest.split_once('?').map_or(rest, |(r, _)| r)
    };
    // Without "//" there is no host (opaque or path-only URL).
    let Some(after) = rest.strip_prefix("//") else {
        return false;
    };
    let (authority, path) = match after.find('/') {
        Some(i) => after.split_at(i),
        None => (after, ""),
    };
    // Any "@" means user info: a parse error or a URL with User set.
    if authority.contains('@') {
        return false;
    }
    let Ok(host) = parse_host(authority) else {
        return false;
    };
    unescape(path, Mode::Other).is_ok()
        && unescape(fragment, Mode::Other).is_ok()
        && !hostname(&host).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `op<TAB>hex input<TAB>Go's result` from tools/showcase-vectors.go.
    const GO_VECTORS: &str = include_str!("../../tests/showcase_go_vectors.txt");

    #[test]
    fn matches_go() {
        let mut n = 0;
        for line in GO_VECTORS.lines().filter(|l| !l.is_empty()) {
            let mut parts = line.splitn(3, '\t');
            let (op, input, want) = (
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
            );
            let input = hex::decode(input).unwrap();
            let text = String::from_utf8_lossy(&input).into_owned();
            let got = match op {
                "url" => {
                    let mut s = Showcase {
                        links: Some(vec![Link {
                            id: "a".into(),
                            label: "a".into(),
                            url: text.clone(),
                            visible: false,
                        }]),
                        ..Default::default()
                    };
                    validate(&mut s).to_string()
                }
                "unmarshal" => unmarshal(&input).map_or("ERR".into(), |mut s| {
                    normalize(&mut s);
                    marshal(&s)
                }),
                "put" => decode_put(&input).map_or("ERR".into(), |(v, mut s)| {
                    let ok = validate(&mut s);
                    format!("{v} {ok} {}", marshal(&s))
                }),
                _ => panic!("op {op}"),
            };
            assert_eq!(got, want, "{op} {text:?}");
            n += 1;
        }
        assert!(n > 40, "{n} vectors");
    }
}

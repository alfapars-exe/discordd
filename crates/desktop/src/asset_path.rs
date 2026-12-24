//! Maps `app://hichat/<path>` to a file under the client build.
//! Port of electron/resolve-path.ts.
use std::path::{Path, PathBuf};
use url::Url;

use crate::navigation::{APP_HOST, APP_SCHEME};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Rejected {
    MalformedUrl,
    WrongScheme,
    WrongHost,
    MalformedEncoding,
    NullByte,
    Traversal,
    AbsolutePath,
    /// Names Windows does not read as a plain file: `a:stream`, `NUL`, `a.`.
    ReservedName,
}

pub fn resolve(raw_url: &str, root: &Path) -> Result<PathBuf, Rejected> {
    let url = Url::parse(raw_url).map_err(|_| Rejected::MalformedUrl)?;
    if url.scheme() != APP_SCHEME {
        return Err(Rejected::WrongScheme);
    }
    if url.host_str() != Some(APP_HOST) {
        return Err(Rejected::WrongHost);
    }
    let decoded = percent_decode(url.path()).ok_or(Rejected::MalformedEncoding)?;
    if decoded.contains('\0') {
        return Err(Rejected::NullByte);
    }
    // The URL parser has already collapsed plain and %2e%2e dot segments; one
    // that got here was hidden behind an encoded separator.
    if decoded.split(['/', '\\']).any(|s| s == ".." || s == ".") {
        return Err(Rejected::Traversal);
    }
    let relative = decoded.trim_start_matches('/');
    let drive = relative.as_bytes();
    if relative.starts_with('\\')
        || (drive.len() > 1 && drive[0].is_ascii_alphabetic() && drive[1] == b':')
    {
        return Err(Rejected::AbsolutePath);
    }
    let mut path = root.to_path_buf();
    let mut segments = relative
        .split(['/', '\\'])
        .filter(|s| !s.is_empty())
        .peekable();
    if segments.peek().is_none() {
        return Ok(root.join("index.html"));
    }
    for segment in segments {
        if is_reserved(segment) {
            return Err(Rejected::ReservedName);
        }
        path.push(segment);
    }
    Ok(path)
}

fn is_reserved(segment: &str) -> bool {
    if segment.contains(':') || segment.ends_with(['.', ' ']) {
        return true;
    }
    let stem = segment.split('.').next().unwrap_or("").trim_end();
    let stem = stem.to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || (stem.chars().count() == 4
        && (stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³')))
}

/// `decodeURIComponent`: one pass, and an error for a bad escape or bad UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = |b: u8| char::from(b).to_digit(16);
            let high = hex(*bytes.get(at + 1)?)?;
            let low = hex(*bytes.get(at + 2)?)?;
            out.push(u8::try_from(high * 16 + low).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = r"C:\dist";

    fn check(url: &str) -> Result<PathBuf, Rejected> {
        resolve(url, Path::new(ROOT))
    }

    fn resolves(url: &str, relative: &str) {
        assert_eq!(check(url), Ok(Path::new(ROOT).join(relative)), "{url}");
    }

    #[test]
    fn root_is_index_html() {
        for url in [
            "app://hichat",
            "app://hichat/",
            "app://hichat//",
            "app://hichat/index.html",
        ] {
            resolves(url, "index.html");
        }
    }

    #[test]
    fn nested_encoded_and_decorated_paths() {
        resolves("app://hichat/assets/css/theme.css", r"assets\css\theme.css");
        resolves(
            "app://hichat/assets/space%20name.png",
            r"assets\space name.png",
        );
        resolves("app://hichat//assets///main.js", r"assets\main.js");
        resolves("app://hichat/index.html?v=1", "index.html");
        resolves("app://hichat/index.html#section", "index.html");
        resolves("app://hichat/a/b/c/d/e.html", r"a\b\c\d\e.html");
    }

    #[test]
    fn dot_segments_the_url_parser_removes_stay_inside() {
        resolves("app://hichat/../etc/passwd", r"etc\passwd");
        resolves("app://hichat/%2e%2e/etc/passwd", r"etc\passwd");
        resolves("app://hichat/../../../etc/passwd", r"etc\passwd");
        resolves("app://hichat/assets/../secret", "secret");
        // One decode only: the name is odd but it is not a traversal.
        resolves("app://hichat/%252e%252e/etc/passwd", r"%2e%2e\etc\passwd");
    }

    #[test]
    fn hidden_traversal_is_refused() {
        for url in [
            "app://hichat/foo%2f..%2fbar",
            "app://hichat/foo%5c..%5cbar",
            "app://hichat/..%5c..%5cWindows",
            "app://hichat/a%2f.%2fb",
        ] {
            assert_eq!(check(url), Err(Rejected::Traversal), "{url}");
        }
    }

    #[test]
    fn other_refusals() {
        for (url, reason) in [
            ("app://hichat/index.html%00.evil", Rejected::NullByte),
            (
                "app://hichat/C:/Windows/System32/config",
                Rejected::AbsolutePath,
            ),
            ("app://hichat/%5C%5Cserver%5Cshare", Rejected::AbsolutePath),
            ("app://hichat/%zz", Rejected::MalformedEncoding),
            ("app://hichat/%ff", Rejected::MalformedEncoding),
            ("app://hichat/%", Rejected::MalformedEncoding),
            ("file:///dist/index.html", Rejected::WrongScheme),
            ("http://hichat/index.html", Rejected::WrongScheme),
            ("app://evil/index.html", Rejected::WrongHost),
            ("not a url", Rejected::MalformedUrl),
            ("app://hichat/index.html::$DATA", Rejected::ReservedName),
            ("app://hichat/NUL", Rejected::ReservedName),
            ("app://hichat/assets/com1.js", Rejected::ReservedName),
            ("app://hichat/index.html.", Rejected::ReservedName),
        ] {
            assert_eq!(check(url), Err(reason), "{url}");
        }
        resolves("app://hichat/assets/common.js", r"assets\common.js");
    }
}

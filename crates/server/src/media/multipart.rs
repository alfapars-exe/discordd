//! A private port of what Go's `r.ParseMultipartForm` (via
//! pkg.LimitedParseMultipartForm) accepts and yields for the soundboard and
//! entrance uploads: net/http's multipartReader, mime.ParseMediaType,
//! mime/multipart's Reader.NextPart, scanUntilBoundary and ReadForm,
//! textproto.ReadMIMEHeader, quoted-printable parts and Part.FormName /
//! FileName (Go 1.27). Every failure is one error, as the handlers answer
//! every failure the same way. The body is buffered whole (it is capped at
//! the limit + 1 MiB, as MaxBytesReader caps it). parity-notes/media.md
//! lists what is simplified, for the uploads module to unify.

/// One file part: FileHeader's name, size (data.len()) and Content-Type.
pub struct FilePart {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct Form {
    pub values: Vec<(String, String)>,
    pub files: Vec<(String, FilePart)>,
}

impl Form {
    /// MultipartForm.Value[name][0].
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// MultipartForm.File[name][0].
    pub fn file(&self, name: &str) -> Option<&FilePart> {
        self.files.iter().find(|(k, _)| k == name).map(|(_, f)| f)
    }
}

// ---------------------------------------------------------------- mime

fn is_tspecial(c: u8) -> bool {
    b"()<>@,;:\\\"/[]?=".contains(&c)
}

fn is_token_char(c: u8) -> bool {
    c > b' ' && c < 0x7f && !is_tspecial(c)
}

fn consume_token(v: &[u8]) -> (&[u8], &[u8]) {
    let i = v.iter().position(|c| !is_token_char(*c)).unwrap_or(v.len());
    (&v[..i], &v[i..])
}

fn consume_value(v: &[u8]) -> (Vec<u8>, &[u8]) {
    if v.is_empty() {
        return (Vec::new(), v);
    }
    if v[0] != b'"' {
        let (t, r) = consume_token(v);
        return (t.to_vec(), r);
    }
    let mut buf = Vec::new();
    let mut i = 1;
    while i < v.len() {
        let r = v[i];
        if r == b'"' {
            return (buf, &v[i + 1..]);
        }
        if r == b'\\' && i + 1 < v.len() && is_tspecial(v[i + 1]) {
            buf.push(v[i + 1]);
            i += 2;
            continue;
        }
        if r == b'\r' || r == b'\n' {
            return (Vec::new(), v);
        }
        buf.push(r);
        i += 1;
    }
    (Vec::new(), v)
}

/// strings.TrimLeftFunc(v, unicode.IsSpace) over bytes (the ASCII spaces;
/// U+0085 and U+00A0 as UTF-8 too).
fn trim_left_space(mut v: &[u8]) -> &[u8] {
    loop {
        match v {
            [b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r', rest @ ..] => v = rest,
            [0xC2, 0x85 | 0xA0, rest @ ..] => v = rest,
            _ => return v,
        }
    }
}

/// consumeMediaParam: (lower-cased key, value, rest), or None.
fn consume_param(v: &[u8]) -> Option<(String, Vec<u8>, &[u8])> {
    let rest = trim_left_space(v);
    let rest = rest.strip_prefix(b";")?;
    let rest = trim_left_space(rest);
    let (param, rest) = consume_token(rest);
    if param.is_empty() {
        return None;
    }
    let rest = trim_left_space(rest);
    let rest = rest.strip_prefix(b"=")?;
    let rest = trim_left_space(rest);
    let (value, rest2) = consume_value(rest);
    if value.is_empty() && rest2.len() == rest.len() {
        return None;
    }
    Some((
        String::from_utf8_lossy(param).to_ascii_lowercase(),
        value,
        rest2,
    ))
}

/// NextParam: Ok(None) at the end (a lone trailing ';' included).
#[allow(clippy::type_complexity)]
fn next_param(v: &[u8]) -> Result<Option<(String, Vec<u8>, &[u8])>, ()> {
    let v = trim_left_space(v);
    if v.is_empty() {
        return Ok(None);
    }
    match consume_param(v) {
        Some(p) => Ok(Some(p)),
        None if v.trim_ascii() == b";" => Ok(None),
        None => Err(()),
    }
}

/// mediatype.Parse: the lower-cased type and the parameter text.
fn parse_type(v: &[u8]) -> Result<(String, &[u8]), ()> {
    let cut = v.iter().position(|c| *c == b';').unwrap_or(v.len());
    let base = String::from_utf8_lossy(&v[..cut]).to_lowercase();
    let media = base.trim().to_string();
    let (typ, rest) = consume_token(media.as_bytes());
    if typ.is_empty() {
        return Err(());
    }
    if !rest.is_empty() {
        let rest = rest.strip_prefix(b"/").ok_or(())?;
        let (sub, rest) = consume_token(rest);
        if sub.is_empty() || !rest.is_empty() {
            return Err(());
        }
    }
    Ok((media, &v[cut..]))
}

fn unhex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

/// PercentHexUnescape.
fn percent_unescape(s: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'%' {
            let h = unhex(*s.get(i + 1)?)?;
            let l = unhex(*s.get(i + 2)?)?;
            out.push(h << 4 | l);
            i += 3;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    Some(out)
}

/// DecodeExtValue: charset'language'value for us-ascii and utf-8.
fn decode_ext(v: &[u8]) -> Option<Vec<u8>> {
    let q = v.iter().position(|c| *c == b'\'')?;
    let charset = String::from_utf8_lossy(&v[..q]).to_lowercase();
    let rest = &v[q + 1..];
    let q2 = rest.iter().position(|c| *c == b'\'')?;
    if charset != "us-ascii" && charset != "utf-8" {
        return None;
    }
    percent_unescape(&rest[q2 + 1..])
}

/// mime.ParseMediaType for a request Content-Type: the boundary of a
/// multipart/form-data body, or None (ErrNotMultipart / missing boundary).
/// RFC 2231 continuations of the boundary are left out.
pub fn form_boundary(content_type: &[u8]) -> Option<Vec<u8>> {
    if content_type.is_empty() {
        return None;
    }
    let (media, mut params) = parse_type(content_type).ok()?;
    if media != "multipart/form-data" {
        return None;
    }
    let mut seen: Vec<(String, Vec<u8>)> = Vec::new();
    while let Some((key, value, rest)) = next_param(params).ok()? {
        if let Some((_, v)) = seen.iter().find(|(k, _)| *k == key) {
            if *v != value {
                return None;
            }
        } else {
            seen.push((key, value));
        }
        params = rest;
    }
    seen.into_iter()
        .find(|(k, _)| k == "boundary")
        .map(|(_, v)| v)
}

/// Part.parseContentDisposition: (form name, file name).
fn disposition(v: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let Ok((d, mut params)) = parse_type(v) else {
        return (Vec::new(), Vec::new());
    };
    let mut name: Option<Vec<u8>> = None;
    let mut file: Option<Vec<u8>> = None;
    let mut file_ext: Option<Vec<u8>> = None;
    loop {
        let Ok(next) = next_param(params) else {
            return (Vec::new(), Vec::new());
        };
        let Some((key, value, rest)) = next else {
            break;
        };
        params = rest;
        let (key, ext) = match key.strip_suffix('*') {
            Some(k) => (k.to_string(), true),
            None => (key, false),
        };
        let slot = match (key.as_str(), ext) {
            ("name", false) => &mut name,
            ("filename", false) => &mut file,
            ("filename", true) => &mut file_ext,
            _ => continue,
        };
        if let Some(old) = slot
            && *old != value
        {
            return (Vec::new(), Vec::new());
        }
        *slot = Some(value);
    }
    if let Some(ext) = file_ext
        && let Some(dec) = decode_ext(&ext)
    {
        file = Some(dec);
    }
    let form_name = if d == "form-data" {
        name.unwrap_or_default()
    } else {
        Vec::new()
    };
    let file_name = match file {
        Some(f) if !f.is_empty() => base_name(&f),
        _ => Vec::new(),
    };
    (form_name, file_name)
}

/// filepath.Base for the platform the server runs on: on Windows `\\` is
/// a separator too and a leading drive letter ("C:") is dropped (a UNC
/// volume prefix is not; an upload's file name never carries one in
/// practice).
fn base_name(p: &[u8]) -> Vec<u8> {
    let sep = |c: u8| c == b'/' || (cfg!(windows) && c == b'\\');
    let mut path = p;
    while let [rest @ .., last] = path {
        if !sep(*last) {
            break;
        }
        path = rest;
    }
    if cfg!(windows) && path.len() >= 2 && path[1] == b':' && path[0].is_ascii_alphabetic() {
        path = &path[2..];
    }
    let base = match path.iter().rposition(|c| sep(*c)) {
        Some(i) => &path[i + 1..],
        None => path,
    };
    if base.is_empty() {
        return if cfg!(windows) {
            b"\\".to_vec()
        } else {
            b"/".to_vec()
        };
    }
    base.to_vec()
}

// ---------------------------------------------------------------- reader

/// A part's lower-cased headers and its raw body.
type RawPart<'a> = (Vec<(String, Vec<u8>)>, &'a [u8]);

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    nl: &'static [u8],
    dash_boundary: Vec<u8>,
    nl_dash_boundary: Vec<u8>,
    dash_boundary_dash: Vec<u8>,
    parts_read: usize,
}

fn skip_lwsp(mut v: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = v {
        v = rest;
    }
    v
}

impl Reader<'_> {
    /// bufio.Reader.ReadSlice('\n') over a 4096-byte buffer: the line and
    /// whether the input ended before a newline; Err for a longer line.
    fn read_slice(&mut self) -> Result<(&[u8], bool), ()> {
        let rest = &self.data[self.pos..];
        match rest.iter().position(|c| *c == b'\n') {
            Some(i) if i < 4096 => {
                self.pos += i + 1;
                Ok((&rest[..=i], false))
            }
            Some(_) => Err(()),
            None if rest.len() >= 4096 => Err(()),
            None => {
                self.pos = self.data.len();
                Ok((rest, true))
            }
        }
    }

    fn is_final_boundary(&self, line: &[u8]) -> bool {
        let Some(rest) = line.strip_prefix(self.dash_boundary_dash.as_slice()) else {
            return false;
        };
        let rest = skip_lwsp(rest);
        rest.is_empty() || rest == self.nl
    }

    fn is_boundary_delimiter_line(&mut self, line: &[u8]) -> bool {
        let Some(rest) = line.strip_prefix(self.dash_boundary.as_slice()) else {
            return false;
        };
        let rest = skip_lwsp(rest);
        if self.parts_read == 0 && rest == b"\n" {
            self.nl = b"\n";
            self.nl_dash_boundary = [b"\n".as_slice(), &self.dash_boundary].concat();
        }
        rest == self.nl
    }

    /// NextPart: Ok(None) at the final boundary.
    fn next_part(&mut self) -> Result<Option<RawPart<'_>>, ()> {
        let mut expect_new_part = false;
        loop {
            let (line, eof) = self.read_slice()?;
            let line = line.to_vec();
            if eof && self.is_final_boundary(&line) {
                return Ok(None);
            }
            if eof {
                return Err(());
            }
            if self.is_boundary_delimiter_line(&line) {
                self.parts_read += 1;
                let headers = self.read_mime_header()?;
                let start = self.pos;
                let end = self.body_end(start)?;
                self.pos = end;
                return Ok(Some((headers, &self.data[start..end])));
            }
            if self.is_final_boundary(&line) {
                return Ok(None);
            }
            if expect_new_part {
                return Err(());
            }
            if self.parts_read == 0 {
                continue;
            }
            if line == self.nl {
                expect_new_part = true;
                continue;
            }
            return Err(());
        }
    }

    /// A header line without its "\n" or "\r\n"; Err at the end of input.
    fn header_line(&mut self) -> Result<&[u8], ()> {
        let rest = &self.data[self.pos..];
        let i = rest.iter().position(|c| *c == b'\n').ok_or(())?;
        self.pos += i + 1;
        let line = &rest[..i];
        Ok(line.strip_suffix(b"\r").unwrap_or(line))
    }

    /// textproto.Reader.ReadMIMEHeader: canonical-insensitive keys (lower
    /// case here) and values, in order.
    fn read_mime_header(&mut self) -> Result<Vec<(String, Vec<u8>)>, ()> {
        let mut out = Vec::new();
        if matches!(self.data.get(self.pos), Some(b' ' | b'\t')) {
            return Err(());
        }
        loop {
            let first = trim_ascii_ws(self.header_line()?).to_vec();
            if first.is_empty() {
                return Ok(out);
            }
            if !first.contains(&b':') {
                return Err(());
            }
            let mut kv = first;
            while matches!(self.data.get(self.pos), Some(b' ' | b'\t')) {
                let more = trim_ascii_ws(self.header_line()?).to_vec();
                kv.push(b' ');
                kv.extend_from_slice(&more);
            }
            let colon = kv.iter().position(|c| *c == b':').ok_or(())?;
            let (k, v) = (&kv[..colon], &kv[colon + 1..]);
            if !k.iter().all(|c| is_token_char(*c)) {
                return Err(());
            }
            if v.iter().any(|c| (*c < b' ' && *c != b'\t') || *c == 0x7f) {
                return Err(());
            }
            let mut value = v;
            while let [b' ' | b'\t', rest @ ..] = value {
                value = rest;
            }
            out.push((
                String::from_utf8_lossy(k).to_ascii_lowercase(),
                value.to_vec(),
            ));
            if out.len() > 10_000 {
                return Err(());
            }
        }
    }

    /// matchAfterPrefix with the whole input at hand.
    fn match_after(buf: &[u8], prefix_len: usize) -> i8 {
        if buf.len() == prefix_len {
            return 1;
        }
        match buf[prefix_len] {
            b' ' | b'\t' | b'\r' | b'\n' => 1,
            b'-' => match buf.get(prefix_len + 1) {
                None => -1,
                Some(b'-') => 1,
                Some(_) => -1,
            },
            _ => -1,
        }
    }

    /// Where a part's body ends (scanUntilBoundary over the whole input);
    /// Err for an input that ends inside it.
    fn body_end(&self, start: usize) -> Result<usize, ()> {
        let buf = &self.data[start..];
        let mut from = 0;
        if buf.starts_with(&self.dash_boundary) {
            match Self::match_after(buf, self.dash_boundary.len()) {
                1 => return Ok(start),
                _ => from = self.dash_boundary.len(),
            }
        } else if self.dash_boundary.starts_with(buf) {
            return Err(());
        }
        let nldb = &self.nl_dash_boundary;
        loop {
            let hay = &buf[from..];
            let Some(i) = hay.windows(nldb.len()).position(|w| w == nldb.as_slice()) else {
                return Err(());
            };
            if Self::match_after(&hay[i..], nldb.len()) == 1 {
                return Ok(start + from + i);
            }
            from += i + nldb.len();
        }
    }
}

fn trim_ascii_ws(v: &[u8]) -> &[u8] {
    v.trim_ascii_start().trim_ascii_end()
}

/// mime/quotedprintable's reader over a whole part body.
fn quoted_printable(body: &[u8]) -> Result<Vec<u8>, ()> {
    let mut out = Vec::with_capacity(body.len());
    for raw in body.split_inclusive(|c| *c == b'\n') {
        let has_lf = raw.ends_with(b"\n");
        let mut line = raw.strip_suffix(b"\n").unwrap_or(raw);
        line = line.strip_suffix(b"\r").unwrap_or(line);
        // Trailing whitespace is not part of the content.
        let mut end = line.len();
        while end > 0 && matches!(line[end - 1], b' ' | b'\t') {
            end -= 1;
        }
        let line = &line[..end];
        let (content, soft) = match line.strip_suffix(b"=") {
            Some(c) => (c, true),
            None => (line, false),
        };
        let mut i = 0;
        while i < content.len() {
            let c = content[i];
            if c == b'=' {
                let h = content.get(i + 1).and_then(|b| unhex(*b)).ok_or(())?;
                let l = content.get(i + 2).and_then(|b| unhex(*b)).ok_or(())?;
                out.push(h << 4 | l);
                i += 3;
            } else {
                if !(c == b'\t' || (b' '..=b'~').contains(&c) || c >= 0x80) && c != b'\r' {
                    return Err(());
                }
                out.push(c);
                i += 1;
            }
        }
        if has_lf && !soft {
            out.extend_from_slice(if raw.ends_with(b"\r\n") {
                b"\r\n"
            } else {
                b"\n"
            });
        }
    }
    Ok(out)
}

fn header<'h>(headers: &'h [(String, Vec<u8>)], key: &str) -> &'h [u8] {
    headers
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_slice())
        .unwrap_or(b"")
}

/// Reader.ReadForm over the whole body.
pub fn read_form(body: &[u8], boundary: &[u8]) -> Result<Form, ()> {
    if boundary.is_empty() {
        return Err(());
    }
    let mut r = Reader {
        data: body,
        pos: 0,
        nl: b"\r\n",
        dash_boundary: [b"--".as_slice(), boundary].concat(),
        nl_dash_boundary: [b"\r\n--".as_slice(), boundary].concat(),
        dash_boundary_dash: [b"--".as_slice(), boundary, b"--"].concat(),
        parts_read: 0,
    };
    let mut form = Form::default();
    let mut parts = 0;
    while let Some((headers, raw)) = r.next_part()? {
        parts += 1;
        if parts > 1000 {
            return Err(());
        }
        let data = if header(&headers, "content-transfer-encoding")
            .eq_ignore_ascii_case(b"quoted-printable")
        {
            quoted_printable(raw)?
        } else {
            raw.to_vec()
        };
        let (name, filename) = disposition(header(&headers, "content-disposition"));
        if name.is_empty() {
            continue;
        }
        let name = crate::mux::bytes_with_nul(&name);
        if filename.is_empty() {
            form.values.push((name, crate::mux::bytes_with_nul(&data)));
        } else {
            form.files.push((
                name,
                FilePart {
                    filename: crate::mux::bytes_with_nul(&filename),
                    content_type: crate::mux::bytes_with_nul(header(&headers, "content-type")),
                    data,
                },
            ));
        }
    }
    Ok(form)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundary_rules() {
        assert_eq!(
            form_boundary(b"multipart/form-data; boundary=abc").as_deref(),
            Some(&b"abc"[..])
        );
        assert_eq!(
            form_boundary(b"Multipart/Form-Data;boundary=\"a b\";").as_deref(),
            Some(&b"a b"[..])
        );
        assert!(form_boundary(b"multipart/mixed; boundary=abc").is_none());
        assert!(form_boundary(b"multipart/form-data").is_none());
        assert!(form_boundary(b"multipart/form-data; boundary=a; boundary=b").is_none());
        assert!(form_boundary(b"multipart/form-data; boundary").is_none());
    }

    #[test]
    fn reads_values_and_files() {
        let body = b"preamble\r\n--XX\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nhello\r\n--XX\r\n\
Content-Disposition: form-data; name=\"file\"; filename=\"dir/a.mp3\"\r\nContent-Type: audio/mpeg\r\n\r\nID3data\r\n--XX--\r\n";
        let f = read_form(body, b"XX").unwrap();
        assert_eq!(f.value("name"), Some("hello"));
        let file = f.file("file").unwrap();
        assert_eq!(
            (file.filename.as_str(), file.content_type.as_str()),
            ("a.mp3", "audio/mpeg")
        );
        assert_eq!(file.data, b"ID3data");
        // LF only, an unnamed part skipped, no final boundary is an error.
        let lf = b"--XX\nContent-Disposition: form-data\n\nx\n--XX\nContent-Disposition: form-data; name=a\n\nv\n--XX--";
        let f = read_form(lf, b"XX").unwrap();
        assert_eq!(f.values, vec![("a".to_string(), "v".to_string())]);
        assert!(
            read_form(
                b"--XX\r\nContent-Disposition: form-data; name=a\r\n\r\nv",
                b"XX"
            )
            .is_err()
        );
        assert!(read_form(b"", b"XX").is_err());
    }
}

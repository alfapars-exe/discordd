//! multipart/form-data parsing as Go 1.27 runs it for an upload handler:
//! pkg.LimitedParseMultipartForm(N) (server/pkg/multipart.go) around
//! Request.ParseMultipartForm, mime/multipart's Reader and ReadForm,
//! textproto's MIME header reader, mime/quotedprintable and
//! internal/mediatype.
//!
//! The body is parsed as it arrives, through Go's MaxBytesReader cap, with
//! the reader's rules: the boundary from the Content-Type, the preamble,
//! LF-only bodies, the 4096-byte line buffer of the boundary lines, the part
//! header grammar, quoted-printable parts, the 1000-part and 10000-header
//! limits, parts without a form name skipped, and a part with a filename
//! kept as a file. Nothing is read past the point where the form ends or
//! fails, so what is left of the body is the connection layer's to deal with
//! (`linger::Turn::respond`), as it is net/http's in Go. Every failure is one
//! error: the handlers answer it with the same 400 whatever went wrong.
//!
//! A file's bytes are copied once, from the socket's chunk to where the part
//! is kept. With [`parse_limited_n_spooled`] that is ReadForm's own split:
//! files stay in memory while they fit in `maxMemory` together, and every
//! file past that is a section of one temp file.

use crate::web::Ctx;
use axum::body::Bytes;
use futures_util::{Stream, StreamExt};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::AsyncWriteExt;

/// pkg.multipartHeaderOverhead.
pub const HEADER_OVERHEAD: i64 = 1 << 20;
/// mime/multipart peekBufferSize (the bufio.Reader size).
const PEEK_BUFFER: usize = 4096;
const MAX_PARTS: usize = 1000;
const MAX_HEADERS: i64 = 10000;

/// One file part of the form (multipart.FileHeader with its content).
#[derive(Debug, Clone)]
pub struct FilePart {
    /// FileHeader.Filename: filepath.Base of the filename parameter.
    pub filename: String,
    /// The part's MIME header, canonical keys, values in order.
    pub header: Vec<(String, String)>,
    pub data: Vec<u8>,
}

impl FilePart {
    /// FileHeader.Size.
    pub fn size(&self) -> i64 {
        self.data.len() as i64
    }

    /// textproto.MIMEHeader.Get.
    pub fn header_get(&self, key: &str) -> &str {
        let key = canonical_key(key.as_bytes()).0;
        self.header
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }
}

/// One file part where ReadForm left its bytes (multipart.FileHeader): in
/// memory, or a section of the form's temp file.
#[derive(Debug)]
pub struct SpooledFile {
    /// FileHeader.Filename: filepath.Base of the filename parameter.
    pub filename: String,
    /// The part's MIME header, canonical keys, values in order.
    #[allow(dead_code)] // kept as FileHeader keeps it; no handler reads it yet
    pub header: Vec<(String, String)>,
    content: Content,
}

#[derive(Debug)]
enum Content {
    /// FileHeader.content.
    Memory(Vec<u8>),
    /// FileHeader.tmpfile, tmpoff and Size.
    Disk {
        spool: Arc<Spool>,
        offset: u64,
        size: u64,
    },
}

/// ReadForm's temp file, "multipart-{number}" in the temp directory. net/http
/// means to remove it when the request ends (Form.RemoveAll), and ReadForm
/// removes it when the form fails; here it goes with the last part that
/// points into it. (The Go server in fact leaves it behind after a form that
/// parsed: see parity-notes/w8-forms.md.)
#[derive(Debug)]
struct Spool {
    path: PathBuf,
}

impl Drop for Spool {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl SpooledFile {
    /// A part held in memory.
    #[cfg(test)]
    pub fn in_memory(filename: &str, data: Vec<u8>) -> Self {
        SpooledFile {
            filename: filename.into(),
            header: Vec::new(),
            content: Content::Memory(data),
        }
    }

    /// FileHeader.Size.
    pub fn size(&self) -> i64 {
        match &self.content {
            Content::Memory(data) => data.len() as i64,
            Content::Disk { size, .. } => *size as i64,
        }
    }

    /// The temp file the part is a section of, when it is not in memory.
    pub fn temp_path(&self) -> Option<&Path> {
        match &self.content {
            Content::Memory(_) => None,
            Content::Disk { spool, .. } => Some(&spool.path),
        }
    }

    /// FileHeader.Open: the content from its start. A part on disk opens
    /// the temp file (blocking), which is the one step that can fail.
    pub fn open(&self) -> io::Result<Opened<'_>> {
        use std::io::{Read, Seek, SeekFrom};
        match &self.content {
            Content::Memory(data) => Ok(Opened::Memory(data)),
            Content::Disk {
                spool,
                offset,
                size,
            } => {
                let mut file = std::fs::File::open(&spool.path)?;
                file.seek(SeekFrom::Start(*offset))?;
                Ok(Opened::Disk(file.take(*size)))
            }
        }
    }
}

/// multipart.File: an opened part.
pub enum Opened<'a> {
    Memory(&'a [u8]),
    Disk(io::Take<std::fs::File>),
}

impl io::Read for Opened<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Opened::Memory(data) => data.read(buf),
            Opened::Disk(file) => file.read(buf),
        }
    }
}

/// multipart.Form. `F` is how a file part's bytes are held.
#[derive(Debug)]
pub struct Form<F = FilePart> {
    pub values: HashMap<String, Vec<String>>,
    pub files: HashMap<String, Vec<F>>,
    /// The first value of a key as the bytes Go keeps in its string, held
    /// only when they are not UTF-8 (`values` has them decoded lossily).
    pub raw_first: HashMap<String, Vec<u8>>,
}

impl<F> Default for Form<F> {
    fn default() -> Self {
        Form {
            values: HashMap::new(),
            files: HashMap::new(),
            raw_first: HashMap::new(),
        }
    }
}

impl<F> Form<F> {
    /// handlers.formField: the first body value of key, "" when absent.
    pub fn value(&self, key: &str) -> &str {
        self.values
            .get(key)
            .and_then(|v| v.first())
            .map(String::as_str)
            .unwrap_or("")
    }

    /// The first body value of key as Go's string holds it: the bytes as
    /// sent, which need not be UTF-8.
    pub fn value_bytes(&self, key: &str) -> &[u8] {
        match self.raw_first.get(key) {
            Some(raw) => raw,
            None => self.value(key).as_bytes(),
        }
    }

    /// r.FormFile(key): the first file of key.
    pub fn file(&self, key: &str) -> Option<&F> {
        self.files.get(key).and_then(|v| v.first())
    }

    /// Every file of every field, as LimitedParseMultipartFormN counts them.
    pub fn file_count(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }
}

/// Why a parse failed. Handlers map both to their own text.
#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    /// Anything ParseMultipartForm or the MaxBytesReader refused.
    Invalid,
    /// LimitedParseMultipartFormN: "too many files (max n)".
    TooManyFiles(usize),
}

/// pkg.LimitedParseMultipartForm(w, r, maxBytes), every file in memory.
pub async fn parse_limited(ctx: &mut Ctx, max_bytes: i64) -> Result<Form, ParseError> {
    let cap = max_bytes.saturating_add(HEADER_OVERHEAD);
    Ok(in_memory(parse(ctx, cap, max_bytes, false).await?))
}

/// pkg.LimitedParseMultipartFormN(w, r, maxBytesPerFile, n): a cap of
/// per-file × n + 1 MiB, then the file count over every field name. Every
/// file is in memory.
pub async fn parse_limited_n(
    ctx: &mut Ctx,
    max_bytes_per_file: i64,
    n: usize,
) -> Result<Form, ParseError> {
    Ok(in_memory(parse_n(ctx, max_bytes_per_file, n, false).await?))
}

/// [`parse_limited_n`] with ReadForm's own storage: files stay in memory
/// while they fit in `max_bytes_per_file` together, and the ones past that
/// go to the form's temp file. What the request holds in memory is then
/// Go's: at most `max_bytes_per_file` of files and 10 MiB of everything
/// else, whatever the cap.
pub async fn parse_limited_n_spooled(
    ctx: &mut Ctx,
    max_bytes_per_file: i64,
    n: usize,
) -> Result<Form<SpooledFile>, ParseError> {
    parse_n(ctx, max_bytes_per_file, n, true).await
}

async fn parse_n(
    ctx: &mut Ctx,
    max_bytes_per_file: i64,
    n: usize,
    spool: bool,
) -> Result<Form<SpooledFile>, ParseError> {
    let n = n.max(1);
    let cap = max_bytes_per_file
        .saturating_mul(n as i64)
        .saturating_add(HEADER_OVERHEAD);
    let form = parse(ctx, cap, max_bytes_per_file, spool).await?;
    if form.file_count() > n {
        // Dropping the form is its RemoveAll.
        return Err(ParseError::TooManyFiles(n));
    }
    Ok(form)
}

/// The form of a parse that had no temp file to write to.
fn in_memory(form: Form<SpooledFile>) -> Form {
    let files = form.files.into_iter().map(|(name, parts)| {
        let parts = parts.into_iter().map(|part| FilePart {
            filename: part.filename,
            header: part.header,
            data: match part.content {
                Content::Memory(data) => data,
                Content::Disk { .. } => unreachable!("a part on disk without a temp file"),
            },
        });
        (name, parts.collect())
    });
    Form {
        files: files.collect(),
        values: form.values,
        raw_first: form.raw_first,
    }
}

async fn parse(
    ctx: &mut Ctx,
    cap: i64,
    max_memory: i64,
    spool: bool,
) -> Result<Form<SpooledFile>, ParseError> {
    let content_type = ctx
        .request
        .headers()
        .get("content-type")
        .map(|v| crate::gojson::go_lossy(v.as_bytes()))
        .unwrap_or_default();
    // ParseForm first: a bad query string is returned once the form parsed.
    let query_ok = query_parses(ctx.request.uri().query());
    let boundary = boundary_of(&content_type).ok_or(ParseError::Invalid)?;
    let body = std::mem::replace(ctx.request.body_mut(), axum::body::Body::empty());
    let form = read_body(
        body.into_data_stream(),
        cap,
        boundary.as_bytes(),
        max_memory,
        // os.TempDir(), as ReadForm's os.CreateTemp("", ...) uses it.
        spool.then(std::env::temp_dir),
    )
    .await
    .ok_or(ParseError::Invalid)?;
    if !query_ok {
        return Err(ParseError::Invalid);
    }
    Ok(form)
}

/// ReadForm over a body stream behind http.MaxBytesReader(cap). With
/// `temp_dir`, files past the memory budget go to a temp file there.
async fn read_body<S, E>(
    stream: S,
    cap: i64,
    boundary: &[u8],
    max_memory: i64,
    temp_dir: Option<PathBuf>,
) -> Option<Form<SpooledFile>>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    let mut input = Input {
        stream,
        buf: Vec::new(),
        pos: 0,
        room: usize::try_from(cap.max(0)).unwrap_or(usize::MAX),
        end: None,
    };
    let mut disk = temp_dir.map(Disk::new);
    let form = read_form(&mut input, boundary, max_memory, disk.as_mut()).await;
    // ReadForm's deferred file.Close(): its error fails the form. A form
    // that is dropped here takes its temp file with it.
    let closed = match disk {
        Some(disk) => disk.close().await,
        None => true,
    };
    form.filter(|_| closed)
}

/// A form from bytes with its temp file in `dir`, for the tests of the
/// handlers that store spooled parts.
#[cfg(test)]
pub(crate) async fn spooled_form(
    dir: &Path,
    boundary: &str,
    body: &[u8],
    max_memory: i64,
) -> Option<Form<SpooledFile>> {
    let chunks = [Ok::<_, ()>(Bytes::copy_from_slice(body))];
    let stream = futures_util::stream::iter(chunks);
    let dir = Some(dir.to_path_buf());
    read_body(stream, i64::MAX, boundary.as_bytes(), max_memory, dir).await
}

/// ReadForm's `file`: one temp file for every part past the memory budget,
/// each a section of it (the default, combined, layout).
struct Disk {
    dir: PathBuf,
    file: Option<(tokio::fs::File, Arc<Spool>)>,
    /// fileOff: where the next part starts.
    offset: u64,
}

impl Disk {
    fn new(dir: PathBuf) -> Self {
        Disk {
            dir,
            file: None,
            offset: 0,
        }
    }

    /// The temp file, created by the first part that needs it, and where
    /// that part starts in it.
    async fn begin(&mut self) -> Option<(Arc<Spool>, u64)> {
        if self.file.is_none() {
            let (file, path) = create_temp(&self.dir).await.ok()?;
            self.file = Some((file, Arc::new(Spool { path })));
        }
        let (_, spool) = self.file.as_ref()?;
        Some((spool.clone(), self.offset))
    }

    async fn write(&mut self, data: &[u8]) -> Option<()> {
        let (file, _) = self.file.as_mut()?;
        file.write_all(data).await.ok()?;
        self.offset += data.len() as u64;
        Some(())
    }

    /// False when what was written did not reach the file.
    async fn close(self) -> bool {
        match self.file {
            Some((mut file, _)) => file.flush().await.is_ok(),
            None => true,
        }
    }
}

/// os.CreateTemp(dir, "multipart-"): a new file named with a random 32-bit
/// number, for its owner only.
async fn create_temp(dir: &Path) -> io::Result<(tokio::fs::File, PathBuf)> {
    let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
    for _ in 0..10000 {
        let mut raw = [0u8; 4];
        getrandom::fill(&mut raw).map_err(io::Error::other)?;
        let path = dir.join(format!("multipart-{}", u32::from_le_bytes(raw)));
        let mut options = tokio::fs::OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        match options.open(&path).await {
            Ok(file) => return Ok((file, path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

/// url.ParseQuery's error: a ';' in a pair or a malformed escape.
fn query_parses(raw: Option<&str>) -> bool {
    let unescapes = |s: &str| {
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' {
                let ok =
                    b.len() > i + 2 && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit();
                if !ok {
                    return false;
                }
                i += 3;
            } else {
                i += 1;
            }
        }
        true
    };
    raw.unwrap_or("").split('&').all(|pair| {
        if pair.is_empty() {
            return true;
        }
        if pair.contains(';') {
            return false;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        unescapes(k) && unescapes(v)
    })
}

/// Request.multipartReader: multipart/form-data with a boundary parameter.
fn boundary_of(content_type: &str) -> Option<String> {
    if content_type.is_empty() {
        return None;
    }
    let (media, params) = media_parse(content_type)?;
    if media != "multipart/form-data" {
        return None;
    }
    let mut set = [Param::new("boundary", false)];
    parse_params(params, &mut set)?;
    if !set[0].is_set {
        return None;
    }
    Some(set[0].value.clone())
}

// ---------------------------------------------------------------- internal/mediatype

fn is_token_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`{|}~".contains(&c)
}

fn is_tspecial(c: u8) -> bool {
    b"()<>@,;:\\\"/[]?=".contains(&c)
}

fn consume_token(v: &str) -> (&str, &str) {
    let i = v.bytes().position(|c| !is_token_char(c)).unwrap_or(v.len());
    (&v[..i], &v[i..])
}

/// mediatype.Parse: the lower-cased type and the raw parameter text.
pub fn media_parse(v: &str) -> Option<(String, &str)> {
    let (base, params) = match v.find(';') {
        Some(i) => (&v[..i], &v[i..]),
        None => (v, ""),
    };
    let media = base.to_lowercase().trim().to_string();
    let (typ, rest) = consume_token(&media);
    if typ.is_empty() {
        return None;
    }
    if !rest.is_empty() {
        let rest = rest.strip_prefix('/')?;
        let (sub, rest) = consume_token(rest);
        if sub.is_empty() || !rest.is_empty() {
            return None;
        }
    }
    Some((media, params))
}

fn trim_left_space(s: &str) -> &str {
    s.trim_start()
}

fn consume_value(v: &str) -> (String, &str) {
    if v.is_empty() {
        return (String::new(), v);
    }
    if !v.starts_with('"') {
        let (t, rest) = consume_token(v);
        return (t.to_string(), rest);
    }
    let b = v.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 1;
    while i < b.len() {
        let r = b[i];
        if r == b'"' {
            return (String::from_utf8_lossy(&out).into_owned(), &v[i + 1..]);
        }
        if r == b'\\' && i + 1 < b.len() && is_tspecial(b[i + 1]) {
            out.push(b[i + 1]);
            i += 2;
            continue;
        }
        if r == b'\r' || r == b'\n' {
            return (String::new(), v);
        }
        out.push(r);
        i += 1;
    }
    (String::new(), v)
}

/// consumeMediaParam: (name, value, rest); an empty name leaves v whole.
fn consume_param(v: &str) -> (String, String, &str) {
    let rest = trim_left_space(v);
    let Some(rest) = rest.strip_prefix(';') else {
        return (String::new(), String::new(), v);
    };
    let rest = trim_left_space(rest);
    let (param, rest) = consume_token(rest);
    let param = param.to_lowercase();
    if param.is_empty() {
        return (String::new(), String::new(), v);
    }
    let rest = trim_left_space(rest);
    let Some(rest) = rest.strip_prefix('=') else {
        return (String::new(), String::new(), v);
    };
    let rest = trim_left_space(rest);
    let (value, rest2) = consume_value(rest);
    if value.is_empty() && rest2.len() == rest.len() {
        return (String::new(), String::new(), v);
    }
    (param, value, rest2)
}

pub struct Param {
    name: &'static str,
    allow_ext: bool,
    pub is_set: bool,
    pub value: String,
    ext_value: String,
    ext_is_set: bool,
}

impl Param {
    pub fn new(name: &'static str, allow_ext: bool) -> Self {
        Param {
            name,
            allow_ext,
            is_set: false,
            value: String::new(),
            ext_value: String::new(),
            ext_is_set: false,
        }
    }
}

/// mediatype.ParseParams: None on a malformed or conflicting parameter.
pub fn parse_params(mut v: &str, params: &mut [Param]) -> Option<()> {
    loop {
        let t = trim_left_space(v);
        if t.is_empty() {
            break;
        }
        let (name, val, rest) = consume_param(t);
        if name.is_empty() {
            if rest.trim() == ";" {
                break;
            }
            return None;
        }
        v = rest;
        let (name, is_ext) = match name.strip_suffix('*') {
            Some(n) => (n.to_string(), true),
            None => (name, false),
        };
        if let Some(p) = params.iter_mut().find(|p| p.name == name) {
            if is_ext {
                if p.allow_ext {
                    if p.ext_is_set && p.ext_value != val {
                        return None;
                    }
                    p.ext_value = val;
                    p.ext_is_set = true;
                }
            } else {
                if p.is_set && p.value != val {
                    return None;
                }
                p.value = val;
                p.is_set = true;
            }
        }
    }
    for p in params.iter_mut() {
        if p.ext_is_set
            && let Some(dec) = decode_ext_value(&p.ext_value)
        {
            p.value = dec;
            p.is_set = true;
        }
    }
    Some(())
}

fn decode_ext_value(v: &str) -> Option<String> {
    let (charset, rest) = v.split_once('\'')?;
    let (_, value) = rest.split_once('\'')?;
    if !matches!(charset.to_lowercase().as_str(), "us-ascii" | "utf-8") {
        return None;
    }
    let b = value.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if i + 2 >= b.len() || !b[i + 1].is_ascii_hexdigit() || !b[i + 2].is_ascii_hexdigit() {
                return None;
            }
            let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
            out.push(hex(b[i + 1]) << 4 | hex(b[i + 2]));
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(crate::gojson::go_lossy(&out))
}

// ---------------------------------------------------------------- path/filepath.Base

fn is_sep(c: u8) -> bool {
    c == b'/' || (cfg!(windows) && c == b'\\')
}

/// filepath.Base as the Go binary's platform runs it.
pub fn filepath_base(path: &str) -> String {
    if path.is_empty() {
        return ".".into();
    }
    let mut p = path;
    while let Some(&last) = p.as_bytes().last() {
        if !is_sep(last) {
            break;
        }
        p = &p[..p.len() - 1];
    }
    if cfg!(windows) {
        p = &p[volume_len(p)..];
    }
    if let Some(i) = p.bytes().rposition(is_sep) {
        p = &p[i + 1..];
    }
    if p.is_empty() {
        return if cfg!(windows) {
            "\\".into()
        } else {
            "/".into()
        };
    }
    p.to_string()
}

/// filepath.VolumeName's length on Windows: "C:" or a UNC \\host\share.
fn volume_len(p: &str) -> usize {
    let b = p.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return 2;
    }
    if b.len() > 2 && is_sep(b[0]) && is_sep(b[1]) && !is_sep(b[2]) && b[2] != b'.' {
        // \\host\share
        let mut n = 3;
        while n < b.len() && !is_sep(b[n]) {
            n += 1;
        }
        if n < b.len() {
            n += 1;
            while n < b.len() && !is_sep(b[n]) {
                n += 1;
            }
            return n;
        }
    }
    0
}

// ---------------------------------------------------------------- textproto

fn valid_field_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)
}

fn valid_value_byte(c: u8) -> bool {
    c >= 0x80 || (c >= 0x20 && c != 0x7f) || c == b'\t'
}

/// canonicalMIMEHeaderKey: (key, ok).
fn canonical_key(a: &[u8]) -> (String, bool) {
    if a.is_empty() {
        return (String::new(), false);
    }
    let mut no_canon = false;
    for &c in a {
        if valid_field_byte(c) {
            continue;
        }
        if c == b' ' {
            no_canon = true;
            continue;
        }
        return (String::from_utf8_lossy(a).into_owned(), false);
    }
    if no_canon {
        return (String::from_utf8_lossy(a).into_owned(), true);
    }
    let mut upper = true;
    let out: Vec<u8> = a
        .iter()
        .map(|&c| {
            let c = if upper {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            };
            upper = c == b'-';
            c
        })
        .collect();
    (String::from_utf8_lossy(&out).into_owned(), true)
}

fn trim_sp(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

/// The request body as the parser's bufio.Reader has it: the bytes read and
/// not yet used, more on demand, and how the input ended.
struct Input<S> {
    stream: S,
    buf: Vec<u8>,
    pos: usize,
    /// What is left of http.MaxBytesReader's limit.
    room: usize,
    end: Option<End>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    /// io.EOF.
    Eof,
    /// Any other read error: the body went on past the cap, or the read
    /// failed. The bytes before it are still handed out, as bufio hands
    /// them out before the error.
    Failed,
}

impl<S, E> Input<S>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    fn window(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    fn consume(&mut self, n: usize) {
        self.pos += n;
    }

    fn failed(&self) -> bool {
        self.end == Some(End::Failed)
    }

    /// Reads on. False once nothing was added and nothing more can come.
    async fn more(&mut self) -> bool {
        if self.end.is_some() {
            return false;
        }
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        loop {
            match self.stream.next().await {
                None => {
                    self.end = Some(End::Eof);
                    return false;
                }
                Some(Err(_)) => {
                    self.end = Some(End::Failed);
                    return false;
                }
                Some(Ok(chunk)) if chunk.is_empty() => {}
                Some(Ok(chunk)) if chunk.len() > self.room => {
                    // The MaxBytesReader's limit: the bytes under it, then
                    // its error. Go's reader has taken one byte past the cap
                    // here and this one the whole chunk, so the connection
                    // layer sees less of the body left unread than net/http
                    // does (parity-notes/w8-forms.md, "Open").
                    let room = std::mem::take(&mut self.room);
                    self.buf.extend_from_slice(&chunk[..room]);
                    self.end = Some(End::Failed);
                    return room > 0;
                }
                Some(Ok(chunk)) => {
                    self.room -= chunk.len();
                    self.buf.extend_from_slice(&chunk);
                    return true;
                }
            }
        }
    }

    /// bufio.Reader.Peek(1).
    async fn peek(&mut self) -> Option<u8> {
        while self.window().is_empty() && self.more().await {}
        self.window().first().copied()
    }

    /// bufio.Reader.ReadSlice('\n') with the 4096-byte buffer: (line,
    /// hit io.EOF); None once a line overflows the buffer or the read fails.
    async fn read_slice(&mut self) -> Option<(Vec<u8>, bool)> {
        loop {
            let rest = self.window();
            match rest.iter().take(PEEK_BUFFER).position(|&c| c == b'\n') {
                Some(i) => {
                    let line = rest[..=i].to_vec();
                    self.consume(i + 1);
                    return Some((line, false));
                }
                None if rest.len() >= PEEK_BUFFER => return None,
                None => {}
            }
            if !self.more().await {
                if self.failed() {
                    return None;
                }
                let line = self.window().to_vec();
                self.consume(line.len());
                return Some((line, true));
            }
        }
    }

    /// textproto's readLineSlice(lim): a line of at most `lim` bytes without
    /// its "\n" / "\r\n"; the last line may end at the end of the input.
    /// Once nothing is left the input's own end is the error: io.EOF, or
    /// the read error.
    async fn read_line(&mut self, lim: i64) -> Result<Vec<u8>, HeaderEnd> {
        let over = |n: usize| n as i64 > lim;
        let mut scanned = 0;
        loop {
            let rest = self.window();
            if let Some(i) = rest[scanned..].iter().position(|&c| c == b'\n') {
                let line = &rest[..scanned + i];
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                let line = (!over(line.len())).then(|| line.to_vec());
                self.consume(scanned + i + 1);
                return line.ok_or(HeaderEnd::Refused);
            }
            // A line already over the limit, whatever its end ("\r\n" takes
            // one byte off), is refused without reading the rest of it.
            if over(rest.len().saturating_sub(1)) {
                return Err(HeaderEnd::Refused);
            }
            scanned = rest.len();
            if !self.more().await {
                let rest = self.window();
                if rest.is_empty() {
                    return Err(if self.failed() {
                        HeaderEnd::Refused
                    } else {
                        HeaderEnd::Eof
                    });
                }
                if over(rest.len()) {
                    return Err(HeaderEnd::Refused);
                }
                let line = rest.to_vec();
                self.consume(line.len());
                return Ok(line);
            }
        }
    }

    /// textproto's skipSpace: how many spaces and tabs were passed.
    async fn skip_space(&mut self) -> usize {
        let mut skipped = 0;
        loop {
            let rest = self.window();
            let n = rest
                .iter()
                .take_while(|c| matches!(c, b' ' | b'\t'))
                .count();
            let all = n == rest.len();
            self.consume(n);
            skipped += n;
            if !all || !self.more().await {
                return skipped;
            }
        }
    }
}

/// How a part's header block failed to read.
#[derive(Debug, PartialEq, Eq)]
enum HeaderEnd {
    /// The input ended inside the block. textproto hands back io.EOF,
    /// which ReadForm takes for the end of the form: the parts read so far
    /// are the form.
    Eof,
    Refused,
}

/// textproto's per-entry cost of a header key and of a form field.
const MAP_ENTRY_OVERHEAD: i64 = 200;

/// readMIMEHeader(r, maxMemory, maxHeaders): `max_memory` is what is left
/// of ReadForm's memory budget, `max_headers` of its header budget.
async fn read_mime_header<S, E>(
    inp: &mut Input<S>,
    max_memory: i64,
    max_headers: i64,
) -> Result<Vec<(String, String)>, HeaderEnd>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    use HeaderEnd::Refused;
    if max_memory < 0 {
        return Err(Refused);
    }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut memory = max_memory;
    let mut budget = max_headers;
    if matches!(inp.peek().await, Some(b' ' | b'\t')) {
        return Err(Refused);
    }
    loop {
        // readContinuedLineSlice(maxMemory, mustHaveFieldNameColon).
        let first = inp.read_line(memory).await?;
        if first.is_empty() {
            return Ok(out);
        }
        if !first.contains(&b':') {
            return Err(Refused);
        }
        let mut kv = trim_sp(&first).to_vec();
        let lim = memory - kv.len() as i64;
        // A continuation: skipSpace passes its leading blanks, then the
        // rest of the line is read. When the input ends right after the
        // blanks that read is io.EOF, and the pair collected so far is
        // dropped unseen: the form ends there with the parts before it.
        while inp.skip_space().await > 0 {
            kv.push(b' ');
            if kv.len() as i64 >= lim {
                return Err(Refused);
            }
            let cont = inp.read_line(lim - kv.len() as i64).await?;
            kv.extend_from_slice(trim_sp(&cont));
        }
        let colon = kv.iter().position(|&c| c == b':').ok_or(Refused)?;
        let (k, v) = (&kv[..colon], &kv[colon + 1..]);
        let (key, ok) = canonical_key(k);
        if !ok || !v.iter().all(|&c| valid_value_byte(c)) {
            return Err(Refused);
        }
        budget -= 1;
        if budget < 0 {
            return Err(Refused);
        }
        let mut value = v;
        while let [b' ' | b'\t', rest @ ..] = value {
            value = rest;
        }
        if !out.iter().any(|(seen, _)| *seen == key) {
            memory -= key.len() as i64 + MAP_ENTRY_OVERHEAD;
        }
        memory -= value.len() as i64;
        if memory < 0 {
            return Err(Refused);
        }
        out.push((key, crate::gojson::go_lossy(value)));
    }
}

/// matchAfterPrefix once the bytes after the prefix are known (two of them,
/// or the input ended, where the read error makes a bare prefix a match).
fn match_after_prefix(buf: &[u8], prefix_len: usize) -> i8 {
    if buf.len() == prefix_len {
        return 1;
    }
    let c = buf[prefix_len];
    if matches!(c, b' ' | b'\t' | b'\r' | b'\n') {
        return 1;
    }
    if c == b'-' {
        if buf.len() == prefix_len + 1 {
            return -1;
        }
        if buf[prefix_len + 1] == b'-' {
            return 1;
        }
    }
    -1
}

/// Where a part's bytes go.
trait Sink {
    /// None refuses the form.
    async fn write(&mut self, data: &[u8]) -> Option<()>;
}

/// A part without a form name: the next nextPart closes it unread.
struct Skip;

impl Sink for Skip {
    async fn write(&mut self, _: &[u8]) -> Option<()> {
        Some(())
    }
}

/// A quoted-printable part without a form name. The next nextPart closes it
/// with io.Copy(io.Discard, part), which reads through the decoder: on a
/// decode error the copy stops, and whatever of the part the decoder's
/// bufio.Reader had not taken is left for nextPart, which refuses it as an
/// unexpected line. That reader holds at most 4096 bytes from the start of
/// the line it failed on, and has always taken that line whole, so a part
/// that goes on past that line's start plus 4096 is refused, and one that
/// ends with the failing line is not. In between, what Go's reader had
/// taken depends on the length of the request head, on the fields before
/// the part and on how the body arrived, measured against hichat-go.exe
/// in `w8-forms.md`; there the form is kept.
#[derive(Default)]
struct QuotedSkip {
    line: Vec<u8>,
    decoded: Vec<u8>,
    /// Bytes of the part seen so far, and where the current line starts.
    seen: usize,
    line_start: usize,
    /// The start of the line the decoder failed on.
    failed_at: Option<usize>,
}

impl Sink for QuotedSkip {
    async fn write(&mut self, mut data: &[u8]) -> Option<()> {
        while !data.is_empty() {
            if self.failed_at.is_some() {
                self.seen = self.seen.saturating_add(data.len());
                break;
            }
            let take = data.len().min(Quoted::BUFFER - self.line.len());
            match data[..take].iter().position(|&c| c == b'\n') {
                Some(i) => {
                    self.line.extend_from_slice(&data[..=i]);
                    data = &data[i + 1..];
                    self.seen = self.seen.saturating_add(i + 1);
                    self.decoded.clear();
                    if quoted_line(&self.line, false, &mut self.decoded).is_none() {
                        self.failed_at = Some(self.line_start);
                    }
                    self.line_start = self.seen;
                    self.line.clear();
                }
                None => {
                    self.line.extend_from_slice(&data[..take]);
                    data = &data[take..];
                    self.seen = self.seen.saturating_add(take);
                    // bufio.ErrBufferFull.
                    if self.line.len() == Quoted::BUFFER {
                        self.failed_at = Some(self.line_start);
                    }
                }
            }
        }
        Some(())
    }
}

impl QuotedSkip {
    /// After the part's end: None when nextPart would find bytes the
    /// decoder never took.
    fn verdict(mut self) -> Option<()> {
        let failed = self.failed_at.or_else(|| {
            self.decoded.clear();
            quoted_line(&self.line, true, &mut self.decoded)
                .is_none()
                .then_some(self.line_start)
        });
        match failed {
            Some(at) if self.seen > at.saturating_add(Quoted::BUFFER) => None,
            _ => Some(()),
        }
    }
}

/// A value: io.CopyN(&b, p, maxMemoryBytes+1), where one byte past the
/// budget refuses the form.
struct Value {
    data: Vec<u8>,
    limit: i64,
}

impl Sink for Value {
    async fn write(&mut self, data: &[u8]) -> Option<()> {
        self.data.extend_from_slice(data);
        (self.data.len() as i64 <= self.limit).then_some(())
    }
}

/// A file: in memory up to maxFileMemoryBytes, and with a temp file to
/// write to the whole of it there once it is past that.
struct FileSink<'a> {
    memory: Vec<u8>,
    max_file_memory: i64,
    disk: Option<&'a mut Disk>,
    /// The part's temp file, start and size, once it is on disk.
    spooled: Option<(Arc<Spool>, u64, u64)>,
}

impl Sink for FileSink<'_> {
    async fn write(&mut self, data: &[u8]) -> Option<()> {
        let Some(disk) = self.disk.as_deref_mut() else {
            self.memory.extend_from_slice(data);
            return Some(());
        };
        if let Some((_, _, size)) = &mut self.spooled {
            disk.write(data).await?;
            *size += data.len() as u64;
            return Some(());
        }
        self.memory.extend_from_slice(data);
        if self.memory.len() as i64 > self.max_file_memory {
            let (spool, offset) = disk.begin().await?;
            disk.write(&self.memory).await?;
            self.spooled = Some((spool, offset, self.memory.len() as u64));
            self.memory = Vec::new();
        }
        Some(())
    }
}

/// partReader up to the part's closing delimiter, which stays unread: the
/// part's bytes go to `sink`, through the quoted-printable reader when the
/// part asked for one. None when the body ends inside the part, or the sink
/// or the decoder refuses.
async fn part_body<S, E>(
    inp: &mut Input<S>,
    dash: &[u8],
    nl_dash: &[u8],
    mut quoted: Option<Quoted>,
    sink: &mut impl Sink,
) -> Option<()>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    // At the part's first byte a bare "--boundary" ends it too.
    while inp.window().len() < dash.len() + 2 && inp.more().await {}
    let start = inp.window();
    if start.starts_with(dash) && match_after_prefix(start, dash.len()) == 1 {
        return match quoted {
            Some(q) => q.finish(sink).await,
            None => Some(()),
        };
    }
    // Scanned and found to be data: window[..from].
    let mut from = 0;
    loop {
        let window = inp.window();
        let (data, done) = match find(&window[from..], nl_dash) {
            Some(off) => {
                let at = from + off;
                if window.len() < at + nl_dash.len() + 2 && inp.end.is_none() {
                    // What follows the delimiter decides: read on.
                    (at, false)
                } else if match_after_prefix(&window[at..], nl_dash.len()) == 1 {
                    (at, true)
                } else {
                    from = at + nl_dash.len();
                    continue;
                }
            }
            None if inp.end.is_some() => return None,
            // All but a tail that may be the start of the delimiter.
            None => (
                window.len().saturating_sub(nl_dash.len() - 1).max(from),
                false,
            ),
        };
        match &mut quoted {
            Some(q) => q.feed(&inp.window()[..data], sink).await?,
            None => sink.write(&inp.window()[..data]).await?,
        }
        inp.consume(data);
        from = 0;
        if done {
            return match quoted {
                Some(q) => q.finish(sink).await,
                None => Some(()),
            };
        }
        inp.more().await;
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

/// mime/quotedprintable.Reader over a part's bytes as they arrive.
#[derive(Default)]
struct Quoted {
    /// The line being collected, as the reader's bufio.Reader holds it.
    line: Vec<u8>,
    decoded: Vec<u8>,
}

impl Quoted {
    /// bufio.NewReader's buffer: a line that fills it without its "\n" is
    /// bufio.ErrBufferFull, which fails the part.
    const BUFFER: usize = 4096;

    async fn feed(&mut self, mut data: &[u8], sink: &mut impl Sink) -> Option<()> {
        self.decoded.clear();
        while !data.is_empty() {
            let take = data.len().min(Self::BUFFER - self.line.len());
            match data[..take].iter().position(|&c| c == b'\n') {
                Some(i) => {
                    self.line.extend_from_slice(&data[..=i]);
                    data = &data[i + 1..];
                    quoted_line(&self.line, false, &mut self.decoded)?;
                    self.line.clear();
                }
                None => {
                    self.line.extend_from_slice(&data[..take]);
                    data = &data[take..];
                    if self.line.len() == Self::BUFFER {
                        return None;
                    }
                }
            }
        }
        sink.write(&self.decoded).await
    }

    /// The part's io.EOF: what is left is the last line.
    async fn finish(mut self, sink: &mut impl Sink) -> Option<()> {
        self.decoded.clear();
        quoted_line(&self.line, true, &mut self.decoded)?;
        sink.write(&self.decoded).await
    }
}

/// One line of Reader.Read: `whole` as ReadSlice('\n') returned it, `eof`
/// when it came with io.EOF. None on any of the reader's errors.
fn quoted_line(whole: &[u8], eof: bool, out: &mut Vec<u8>) -> Option<()> {
    let has_lf = whole.ends_with(b"\n");
    let has_cr = whole.ends_with(b"\r\n");
    let mut line = whole;
    while let [rest @ .., b'\n' | b'\r' | b' ' | b'\t'] = line {
        line = rest;
    }
    let mut end: &[u8] = b"";
    if let [rest @ .., b'='] = line {
        // A soft line break: "=" and the line end, or "=" as the last byte
        // of a part that has other bytes on its last line.
        let mut stripped = &whole[line.len()..];
        while let [b' ' | b'\t', rest @ ..] = stripped {
            stripped = rest;
        }
        line = rest;
        let soft = stripped.starts_with(b"\n")
            || stripped.starts_with(b"\r\n")
            || (stripped.is_empty() && !line.is_empty() && eof);
        if !soft {
            return None;
        }
    } else if has_lf {
        end = if has_cr { b"\r\n" } else { b"\n" };
    }
    let hex = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'A'..=b'F' => Some(c - b'A' + 10),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut i = 0;
    while i < line.len() {
        let c = line[i];
        // What follows in the reader's line: the rest and the line end.
        let next = |n: usize| line.get(i + n).or_else(|| end.get(i + n - line.len()));
        match c {
            b'=' => match (next(1).and_then(|c| hex(*c)), next(2).and_then(|c| hex(*c))) {
                (Some(high), Some(low)) => {
                    out.push(high << 4 | low);
                    i += 2;
                }
                // "=" without two hex digits is itself, but not right
                // before the line end.
                _ if matches!(next(1), Some(c) if !matches!(c, b'\r' | b'\n')) => out.push(c),
                _ => return None,
            },
            b'\t' | b'\r' | b'\n' | b' '..=b'~' | 0x80.. => out.push(c),
            _ => return None,
        }
        i += 1;
    }
    out.extend_from_slice(end);
    Some(())
}

/// mime/multipart mimeHeaderSize: what a file part's header costs the
/// memory budget.
fn mime_header_size(header: &[(String, String)]) -> i64 {
    let mut size = 400;
    for (i, (key, value)) in header.iter().enumerate() {
        if !header[..i].iter().any(|(seen, _)| seen == key) {
            size += key.len() as i64 + MAP_ENTRY_OVERHEAD;
        }
        size += value.len() as i64;
    }
    size
}

/// Reader.ReadForm(maxMemory) over the body.
///
/// The memory budget is Go's: `max_memory` plus 10 MiB for everything kept
/// in memory (field names, values, file headers and the files that fit in
/// `max_memory` together); a form that needs more is refused. A file past
/// `max_memory` costs nothing there: it goes to `disk`, or stays in memory
/// when the caller gave none.
async fn read_form<S, E>(
    inp: &mut Input<S>,
    boundary: &[u8],
    max_memory: i64,
    mut disk: Option<&mut Disk>,
) -> Option<Form<SpooledFile>>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
{
    if boundary.is_empty() {
        return None;
    }
    let max_memory = max_memory.max(0);
    let mut max_file_memory = if max_memory == i64::MAX {
        max_memory - 1
    } else {
        max_memory
    };
    let mut max_memory_bytes = max_memory
        .checked_add(10 << 20)
        .filter(|v| *v > 0)
        .unwrap_or(i64::MAX);
    let mut nl: &[u8] = b"\r\n";
    let mut dash = b"--".to_vec();
    dash.extend_from_slice(boundary);
    let mut dash_dash = dash.clone();
    dash_dash.extend_from_slice(b"--");
    let mut form = Form::default();
    let mut parts_read = 0usize;
    let mut max_parts = MAX_PARTS;
    let mut max_headers = MAX_HEADERS;
    let skip_lwsp = |mut b: &[u8]| -> Vec<u8> {
        while let [b' ' | b'\t', rest @ ..] = b {
            b = rest;
        }
        b.to_vec()
    };
    loop {
        // nextPart
        let mut expect_new = false;
        let header = loop {
            let (line, eof) = inp.read_slice().await?;
            let line = line.as_slice();
            let is_final = |line: &[u8], nl: &[u8]| {
                line.starts_with(&dash_dash) && {
                    let rest = skip_lwsp(&line[dash_dash.len()..]);
                    rest.is_empty() || rest == nl
                }
            };
            if eof && is_final(line, nl) {
                return Some(form);
            }
            if eof {
                return None;
            }
            if line.starts_with(&dash) {
                let rest = skip_lwsp(&line[dash.len()..]);
                if parts_read == 0 && rest == b"\n" {
                    nl = b"\n";
                }
                if rest == nl {
                    parts_read += 1;
                    match read_mime_header(inp, max_memory_bytes, max_headers).await {
                        Ok(h) => break h,
                        Err(HeaderEnd::Eof) => return Some(form),
                        Err(HeaderEnd::Refused) => return None,
                    }
                }
            }
            if is_final(line, nl) {
                return Some(form);
            }
            if expect_new {
                return None;
            }
            if parts_read == 0 {
                continue;
            }
            if line == nl {
                expect_new = true;
                continue;
            }
            return None;
        };
        if max_parts == 0 {
            return None;
        }
        max_parts -= 1;
        let get = |key: &str| {
            header
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .unwrap_or("")
        };
        let quoted = get("Content-Transfer-Encoding").eq_ignore_ascii_case("quoted-printable");
        let (name, filename) = content_disposition(get("Content-Disposition"));
        let mut nl_dash = nl.to_vec();
        nl_dash.extend_from_slice(&dash);
        if name.is_empty() {
            // The next nextPart closes the part, and a body that ends
            // inside it fails there. Plain data is passed over; quoted data
            // goes through the decoder, whose failure can leave bytes
            // behind (QuotedSkip).
            if quoted {
                let mut skip = QuotedSkip::default();
                part_body(inp, &dash, &nl_dash, None, &mut skip).await?;
                skip.verdict()?;
            } else {
                part_body(inp, &dash, &nl_dash, None, &mut Skip).await?;
            }
            continue;
        }
        max_memory_bytes -= name.len() as i64 + MAP_ENTRY_OVERHEAD;
        if max_memory_bytes < 0 {
            return None;
        }
        let mut header = header;
        if quoted {
            header.retain(|(k, _)| k != "Content-Transfer-Encoding");
        }
        let decoder = || quoted.then(Quoted::default);
        if filename.is_empty() {
            let mut value = Value {
                data: Vec::new(),
                limit: max_memory_bytes,
            };
            part_body(inp, &dash, &nl_dash, decoder(), &mut value).await?;
            let data = value.data;
            max_memory_bytes -= data.len() as i64;
            let values = form.values.entry(name.clone()).or_default();
            match String::from_utf8(data) {
                Ok(text) => values.push(text),
                Err(e) => {
                    let data = e.into_bytes();
                    values.push(crate::gojson::go_lossy(&data));
                    if values.len() == 1 {
                        form.raw_first.insert(name, data);
                    }
                }
            }
            continue;
        }
        max_memory_bytes -= mime_header_size(&header) + MAP_ENTRY_OVERHEAD + 100;
        if max_memory_bytes < 0 {
            return None;
        }
        max_headers -= header.len() as i64;
        let mut file = FileSink {
            memory: Vec::new(),
            max_file_memory,
            disk: disk.as_deref_mut(),
            spooled: None,
        };
        part_body(inp, &dash, &nl_dash, decoder(), &mut file).await?;
        let content = match file.spooled {
            Some((spool, offset, size)) => Content::Disk {
                spool,
                offset,
                size,
            },
            None => {
                let size = file.memory.len() as i64;
                if size <= max_file_memory {
                    max_file_memory -= size;
                    max_memory_bytes -= size;
                }
                Content::Memory(file.memory)
            }
        };
        form.files.entry(name).or_default().push(SpooledFile {
            filename,
            header,
            content,
        });
    }
}

/// Part.parseContentDisposition: (form name, file name).
fn content_disposition(v: &str) -> (String, String) {
    let Some((d, params)) = media_parse(v) else {
        return (String::new(), String::new());
    };
    let mut set = [Param::new("name", false), Param::new("filename", true)];
    if parse_params(params, &mut set).is_none() {
        return (String::new(), String::new());
    }
    let name = if d == "form-data" {
        set[0].value.clone()
    } else {
        String::new()
    };
    let file = if set[1].value.is_empty() {
        String::new()
    } else {
        filepath_base(&set[1].value)
    };
    (name, file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    /// The body arriving in the given pieces, then io.EOF, or the cap's
    /// error when `cut`. Without a temp directory nothing waits.
    fn pieces(body: &[&[u8]], max_memory: i64, cut: bool) -> Option<Form<SpooledFile>> {
        let total: usize = body.iter().map(|p| p.len()).sum();
        let mut chunks: Vec<Result<Bytes, ()>> =
            body.iter().map(|p| Ok(Bytes::copy_from_slice(p))).collect();
        let mut cap = i64::MAX;
        if cut {
            chunks.push(Ok(Bytes::from_static(b"x")));
            cap = total as i64;
        }
        read_body(
            futures_util::stream::iter(chunks),
            cap,
            b"XB",
            max_memory,
            None,
        )
        .now_or_never()
        .expect("a parse without a temp file never waits")
    }

    fn read(body: &[u8], max_memory: i64, cut: bool) -> Option<Form> {
        pieces(&[body], max_memory, cut).map(in_memory)
    }

    fn form(body: &str) -> Option<Form> {
        read(body.as_bytes(), 1 << 20, false)
    }

    #[test]
    fn reads_values_and_files() {
        let f = form(concat!(
            "preamble\r\n--XB\r\n",
            "Content-Disposition: form-data; name=\"display_name\"\r\n\r\n",
            "Party\r\n--XB\r\n",
            "Content-Disposition: form-data; name=\"file\"; filename=\"C:\\\\x\\\\a.png\"\r\n",
            "Content-Type: image/png\r\n\r\n",
            "PNG\r\n--XBnot\r\n--XB--\r\n",
        ))
        .unwrap();
        assert_eq!(f.value("display_name"), "Party");
        let file = f.file("file").unwrap();
        assert_eq!(file.data, b"PNG\r\n--XBnot");
        assert_eq!(file.header_get("content-type"), "image/png");
        if cfg!(windows) {
            assert_eq!(file.filename, "a.png");
        }
    }

    #[test]
    fn lf_only_and_refusals() {
        let f = form("--XB\nContent-Disposition: form-data; name=a\n\nv\n--XB--\n").unwrap();
        assert_eq!(f.value("a"), "v");
        assert!(form("--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv").is_none());
        assert!(form("--XB\r\nbad header\r\n\r\nv\r\n--XB--").is_none());
        // A part without a name is skipped.
        let f = form("--XB\r\nX-A: 1\r\n\r\nv\r\n--XB--").unwrap();
        assert!(f.values.is_empty());
        assert_eq!(
            boundary_of("multipart/form-data; boundary=\"a b\""),
            Some("a b".into())
        );
        assert_eq!(boundary_of("multipart/form-data"), None);
        assert_eq!(boundary_of("application/json; boundary=x"), None);
        assert_eq!(
            boundary_of("multipart/form-data; boundary=x; boundary=y"),
            None
        );
    }

    #[test]
    fn memory_budget_is_gos() {
        let field = |name: &str, len: usize| {
            format!(
                "--XB\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{}\r\n",
                "v".repeat(len)
            )
        };
        let file = |len: usize| {
            format!(
                "--XB\r\nContent-Disposition: form-data; name=\"f\"; filename=\"a\"\r\n\r\n{}\r\n",
                "d".repeat(len)
            )
        };
        let ten_mib = 10usize << 20;
        let read = |body: String, max: i64| read(body.as_bytes(), max, false);
        // A value costs its name, 200 and its bytes out of max + 10 MiB.
        let fits = ten_mib + 100 - 1 - 200;
        assert!(read(field("a", fits) + "--XB--\r\n", 100).is_some());
        assert!(read(field("a", fits + 1) + "--XB--\r\n", 100).is_none());
        // Two values share the budget, and the second part's header must
        // fit what is left when it is read: its key, 200 and its value
        // (19 + 200 + 19), though only the name and 200 are then charged.
        let second = |first: usize| read(field("a", first) + &field("b", 0) + "--XB--\r\n", 100);
        assert!(second(fits - 238).is_some());
        assert!(second(fits - 237).is_none());
        // A file that fits in max_memory is charged, with its header
        // (400 + key 19 + 200 + value) and 300 more; a larger one goes to
        // disk in Go and costs only the header.
        let header_cost = 400 + 19 + 200 + "form-data; name=\"f\"; filename=\"a\"".len();
        let after_file = ten_mib + 100 - (1 + 200) - (header_cost + 300);
        // In memory (100 bytes fit max_memory 100): they leave the budget.
        let room = after_file - 100 - (1 + 200);
        assert!(read(file(100) + &field("a", room) + "--XB--\r\n", 100).is_some());
        assert!(read(file(100) + &field("a", room + 1) + "--XB--\r\n", 100).is_none());
        // On disk (101 bytes): they do not.
        let room = after_file - (1 + 200);
        assert!(read(file(101) + &field("a", room) + "--XB--\r\n", 100).is_some());
        assert!(read(file(101) + &field("a", room + 1) + "--XB--\r\n", 100).is_none());
        // A header block larger than what is left is refused.
        let big = format!(
            "--XB\r\nContent-Disposition: form-data; name=a\r\nX-Pad: {}\r\n\r\nv\r\n--XB--\r\n",
            "p".repeat(ten_mib + 200)
        );
        assert!(read(big, 100).is_none());
    }

    #[test]
    fn input_that_ends_in_a_header_block_ends_the_form() {
        let one = "--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n";
        let read = |body: String, cut: bool| read(body.as_bytes(), 1 << 20, cut);
        // io.EOF from the header reader is ReadForm's end of the form.
        for tail in [
            "--XB\r\n",
            "--XB\r\nContent-Disposition: form-data; name=b",
            "--XB\r\nContent-Disposition: form-data; name=b\r\n",
            "--XB\r\nContent-Disposition: form-data; name=b\r\n continued",
            // The blanks of a continuation and then nothing: io.EOF before
            // the pair is looked at, however wrong it is.
            "--XB\r\nX-Bad@Key: \x01\r\n \t",
        ] {
            let f = read(format!("{one}{tail}"), false).unwrap_or_else(|| panic!("{tail:?}"));
            assert_eq!(f.value("a"), "v");
            assert!(!f.values.contains_key("b"));
            // The same bytes followed by the cap's error are refused.
            assert!(read(format!("{one}{tail}"), true).is_none(), "{tail:?}");
        }
        // A wrong pair that the reader does get to look at refuses the form.
        for tail in [
            "--XB\r\nX-Bad@Key: v",
            "--XB\r\nX-Bad@Key: v\r\n more",
            "--XB\r\nX-Bad@Key: v\r\n \r\n",
        ] {
            assert!(read(format!("{one}{tail}"), false).is_none(), "{tail:?}");
        }
        // A part's data that ends without its boundary is an error.
        assert!(
            read(
                format!("{one}--XB\r\nContent-Disposition: form-data; name=b\r\n\r\nv"),
                false
            )
            .is_none()
        );
        // The final boundary inside the cap: what follows is never read.
        let f = read(format!("{one}--XB--\r\n"), true).unwrap();
        assert_eq!(f.value("a"), "v");
        // Without its line end the final boundary needs io.EOF.
        assert!(read(format!("{one}--XB--"), false).is_some());
        assert!(read(format!("{one}--XB--"), true).is_none());
    }

    #[test]
    fn keeps_the_bytes_of_a_value_that_is_not_utf8() {
        let mut body = b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nx\xffy\r\n".to_vec();
        body.extend_from_slice(b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\n\xfe\r\n");
        body.extend_from_slice(
            b"--XB\r\nContent-Disposition: form-data; name=b\r\n\r\nok\r\n--XB--\r\n",
        );
        let f = read(&body, 1 << 20, false).unwrap();
        assert_eq!(f.value("a"), "x\u{fffd}y");
        assert_eq!(f.value_bytes("a"), b"x\xffy");
        assert_eq!(f.value_bytes("b"), b"ok");
        assert_eq!(f.value_bytes("none"), b"");
        assert_eq!(f.raw_first.len(), 1);
    }

    #[test]
    fn extended_filename() {
        let (n, f) = content_disposition("form-data; name=file; filename*=UTF-8''%C3%A7a.png");
        assert_eq!((n.as_str(), f.as_str()), ("file", "ça.png"));
    }

    #[test]
    fn nothing_is_read_past_the_end_of_the_form() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let one = b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n";
        let taken = AtomicUsize::new(0);
        let run = |chunks: Vec<&'static [u8]>| {
            taken.store(0, Ordering::Relaxed);
            let stream = futures_util::stream::iter(chunks).map(|c| {
                taken.fetch_add(1, Ordering::Relaxed);
                Ok::<_, ()>(Bytes::from_static(c))
            });
            let form = read_body(stream, i64::MAX, b"XB", 1 << 20, None)
                .now_or_never()
                .unwrap();
            (form.is_some(), taken.load(Ordering::Relaxed))
        };
        // The final boundary: the chunks after it stay in the body.
        assert_eq!(run(vec![one, b"--XB--\r\n", b"more", b"more"]), (true, 2));
        // A refused header: the same.
        assert_eq!(
            run(vec![b"--XB\r\nno colon\r\n", one, b"--XB--\r\n"]),
            (false, 1)
        );
    }

    /// The oracle's own rendering of a name, a value or a file's bytes.
    fn show(b: &[u8]) -> String {
        use sha2::Digest;
        if b.len() > 64 {
            let sum = sha2::Sha256::digest(b);
            let hex: String = sum[..4].iter().map(|c| format!("{c:02x}")).collect();
            return format!("{}#{hex}", b.len());
        }
        b.iter()
            .map(|&c| match c {
                b'\\' | b',' | b';' | b'=' | b'|' | b':' => format!("\\x{c:02x}"),
                0x20..=0x7e => (c as char).to_string(),
                _ => format!("\\x{c:02x}"),
            })
            .collect()
    }

    /// A form as the oracle prints it: "ERR", or its values and files.
    fn summary(form: Option<Form<SpooledFile>>) -> String {
        use std::io::Read;
        let Some(form) = form else {
            return "ERR".into();
        };
        let mut out = Vec::new();
        for (name, values) in &form.values {
            let mut items: Vec<String> = values.iter().map(|v| show(v.as_bytes())).collect();
            if let Some(raw) = form.raw_first.get(name) {
                items[0] = show(raw);
            }
            out.push(format!("V {}={}", show(name.as_bytes()), items.join(",")));
        }
        for (name, files) in &form.files {
            let items: Vec<String> = files
                .iter()
                .map(|file| {
                    let mut data = Vec::new();
                    file.open().unwrap().read_to_end(&mut data).unwrap();
                    assert_eq!(data.len() as i64, file.size());
                    let mut keys: Vec<&String> = file.header.iter().map(|(k, _)| k).collect();
                    keys.sort();
                    keys.dedup();
                    let header: Vec<String> = keys
                        .iter()
                        .map(|key| {
                            let values: Vec<&str> = file
                                .header
                                .iter()
                                .filter(|(k, _)| k == *key)
                                .map(|(_, v)| v.as_str())
                                .collect();
                            format!("{key}={}", values.join("+"))
                        })
                        .collect();
                    format!(
                        "{}:{}:{}",
                        show(file.filename.as_bytes()),
                        show(&data),
                        show(header.join("&").as_bytes())
                    )
                })
                .collect();
            out.push(format!("F {}={}", show(name.as_bytes()), items.join(",")));
        }
        out.sort();
        format!("OK {}", out.join(";"))
    }

    /// (name, maxMemory, whether the cap's error follows the bytes, the
    /// body, Go's answer). The answers are what
    /// `multipart.NewReader(body, "XB").ReadForm(maxMemory)` of Go 1.27.5
    /// returned for these bytes, printed by a small program around it: the
    /// values and the files' names, bytes and headers, or ERR.
    fn vectors() -> Vec<(&'static str, i64, bool, Vec<u8>, &'static str)> {
        vec![
        (
            "cont_blanks_eof",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX-Bad@Key: v\r\n  ".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "cont_tabs_eof",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX-Bad@Key: v\r\n\t \t".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "cont_text_eof",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX-Bad@Key: v\r\n  more".as_slice()].concat(),
            "ERR",
        ),
        (
            "cont_blank_line",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX-Bad@Key: v\r\n  \r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "cont_valid_text_eof",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=b\r\n continued".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "cont_blanks_cut",
            1048576,
            true,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX-Ok: v\r\n ".as_slice()].concat(),
            "ERR",
        ),
        (
            "cont_bad_value_eof",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX: \x01\r\n ".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "cont_two_blank_lines",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX: v\r\n \r\n \r\n".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "cont_bad_two_blank_lines",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX@: v\r\n \r\n \r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "cont_blank_then_blanks_eof",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX@: v\r\n \r\n  ".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "cont_folded",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data;\r\n \t name=a\r\n\r\nv\r\n--XB--\r\n".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "cont_no_colon_first",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nno colon\r\n  ".as_slice()].concat(),
            "ERR",
        ),
        (
            "header_eof_no_newline",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX@: v".as_slice()].concat(),
            "ERR",
        ),
        (
            "header_leading_space",
            1048576,
            false,
            [b"--XB\r\n X: v\r\n\r\nv\r\n--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "header_long_line",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\nX-Pad: ".as_slice(), &[b'p'; 9000], b"\r\n\r\nv\r\n--XB--\r\n".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "empty_value",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\n--XB--\r\n".as_slice()].concat(),
            "OK V a=",
        ),
        (
            "empty_value_crlf",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\n\r\n--XB--\r\n".as_slice()].concat(),
            "OK V a=",
        ),
        (
            "dash_prefix_data",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\n--XBx\r\n--XB--\r\n".as_slice()].concat(),
            "OK V a=--XBx",
        ),
        (
            "delimiter_lookalike",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\n\r\n".as_slice(), b"x\r\n--XBnot\r\n--XB-\r\n--XB \r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n--XB--".as_slice()].concat(),
            "OK V a=v;V q=x\\x0d\\x0a--XBnot\\x0d\\x0a--XB-",
        ),
        (
            "bare_delimiter_eof",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\n\r\n".as_slice(), b"v\r\n--XB".as_slice()].concat(),
            "ERR",
        ),
        (
            "delimiter_dash_eof",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\n\r\n".as_slice(), b"v\r\n--XB-".as_slice()].concat(),
            "ERR",
        ),
        (
            "delimiter_dashdash_eof",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\n\r\n".as_slice(), b"v\r\n--XB--".as_slice()].concat(),
            "OK V q=v",
        ),
        (
            "bare_delimiter_cut",
            1048576,
            true,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\n\r\n".as_slice(), b"v\r\n--XB".as_slice()].concat(),
            "ERR",
        ),
        (
            "data_cr_before_delimiter",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\n\r\n".as_slice(), b"v\r\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=v\\x0d",
        ),
        (
            "data_partial_delimiters",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\n\r\n".as_slice(), b"\r\n-\r\n--\r\n--X\r\n--XA\r\n--XB--".as_slice()].concat(),
            "OK V q=\\x0d\\x0a-\\x0d\\x0a--\\x0d\\x0a--X\\x0d\\x0a--XA",
        ),
        (
            "data_long",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\n\r\n".as_slice(), &[b'z'; 10000], b"\r\n-".as_slice(), &[b'y'; 5000], b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=15003#b2fc4bc0",
        ),
        (
            "boundary_trailing_blanks",
            1048576,
            false,
            [b"--XB \t\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n--XB-- \t\r\n".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "preamble_long_line",
            1048576,
            false,
            [&[b'p'; 5000], b"\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "preamble_4095_line",
            1048576,
            false,
            [&[b'p'; 4095], b"\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB--\r\n".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "preamble_4096_line",
            1048576,
            false,
            [&[b'p'; 4096], b"\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "epilogue",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB--\r\nafter\r\n--XB\r\nX@: 1\r\n".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "lf_only",
            1048576,
            false,
            [b"--XB\nContent-Disposition: form-data; name=a\n\nv\r\n--XB\nContent-Disposition: form-data; name=b\n\nw\n--XB--\n".as_slice()].concat(),
            "OK V a=v\\x0d;V b=w",
        ),
        (
            "no_name_skipped",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: attachment; name=x\r\n\r\nskipped\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB--\r\n".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "no_headers",
            1048576,
            false,
            [b"--XB\r\n\r\nskipped\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB--\r\n".as_slice()].concat(),
            "OK V a=v",
        ),
        (
            "no_name_unterminated",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\nX: 1\r\n\r\nnever ends".as_slice()].concat(),
            "ERR",
        ),
        (
            "files_and_values",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB\r\ncontent-disposition: form-data; name=f; filename=\"a.png\"\r\ncontent-type: image/png\r\n\r\nPNG\x00\xff\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nsecond\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=f; filename=b.txt\r\n\r\n\r\n--XB--\r\n".as_slice()].concat(),
            "OK F f=a.png:PNG\\x00\\xff:78#df992d6f,b.txt::Content-Disposition\\x3dform-data\\x3b name\\x3df\\x3b filename\\x3db.txt;V a=v,second",
        ),
        (
            "unexpected_line",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"junk\r\n--XB--\r\n".as_slice()].concat(),
            "OK V a=v\\x0d\\x0ajunk",
        ),
        (
            "missing_final",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "budget_files",
            10,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=f; filename=one\r\n\r\n0123456\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=f; filename=two\r\n\r\nabcdefgh\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=g; filename=three\r\n\r\n".as_slice(), &[b't'; 5000], b"\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=f; filename=four\r\n\r\nxyz\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB--\r\n".as_slice()].concat(),
            "OK F f=one:0123456:Content-Disposition\\x3dform-data\\x3b name\\x3df\\x3b filename\\x3done,two:abcdefgh:Content-Disposition\\x3dform-data\\x3b name\\x3df\\x3b filename\\x3dtwo,four:xyz:Content-Disposition\\x3dform-data\\x3b name\\x3df\\x3b filename\\x3dfour;F g=three:5000#b55c73dd:Content-Disposition\\x3dform-data\\x3b name\\x3dg\\x3b filename\\x3dthree;V a=v",
        ),
        (
            "qp_literal_equals",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a=ZZb".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=a\\x3dZZb",
        ),
        (
            "qp_short_hex",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a=4".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=a\\x3d4",
        ),
        (
            "qp_soft_at_end",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a=".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=a",
        ),
        (
            "qp_lone_equals",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"=".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "qp_double_equals",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"==".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "qp_soft_crlf",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a=3D=\r\nb".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=a\\x3db",
        ),
        (
            "qp_soft_lf",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a=\nb".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=ab",
        ),
        (
            "qp_bare_lf",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"line1\nline2".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=line1\\x0aline2",
        ),
        (
            "qp_crlf",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"line1\r\nline2\r\n".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=line1\\x0d\\x0aline2\\x0d\\x0a",
        ),
        (
            "qp_trailing_blanks",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"trail \t\r\nx \t".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=trail\\x0d\\x0ax",
        ),
        (
            "qp_control_byte",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a\x01b".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "qp_del_byte",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a\x7fb".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "qp_high_bytes",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"caf\xc3\xa9 \xff".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=caf\\xc3\\xa9 \\xff",
        ),
        (
            "qp_soft_blanks",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a= \t\r\nb".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=ab",
        ),
        (
            "qp_soft_cr_cr_lf",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a=\r\r\nb".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "qp_equals_cr",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"x=\rY".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "qp_equals_before_line_end",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"x=A\r\ny".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=x\\x3dA\\x0d\\x0ay",
        ),
        (
            "qp_lower_hex",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"=e9=C3=a9".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=\\xe9\\xc3\\xa9",
        ),
        (
            "qp_cr_alone",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"a\rb\r\r\nc".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=a\\x0db\\x0d\\x0ac",
        ),
        (
            "qp_line_4095",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), &[b'a'; 4095], b"\nb".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=4097#d3c51d9b",
        ),
        (
            "qp_line_4097",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), &[b'a'; 4097], b"\nb".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "qp_line_5000_no_end",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), &[b'a'; 5000], b"\r\n--XB--\r\n".as_slice()].concat(),
            "ERR",
        ),
        (
            "qp_empty",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=q\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(), b"".as_slice(), b"\r\n--XB--\r\n".as_slice()].concat(),
            "OK V q=",
        ),
        (
            "qp_file",
            1048576,
            false,
            [b"--XB\r\nContent-Disposition: form-data; name=f; filename=q.png\r\ncontent-transfer-encoding: Quoted-Printable\r\n\r\nP=4EG=\r\n!\r\n--XB--\r\n".as_slice()].concat(),
            "OK F f=q.png:PNG!:Content-Disposition\\x3dform-data\\x3b name\\x3df\\x3b filename\\x3dq.png",
        ),
        (
            "qp_no_name_invalid",
            1048576,
            false,
            [b"--XB\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n==\r\n".as_slice(), b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n".as_slice(), b"--XB--\r\n".as_slice()].concat(),
            "OK V a=v",
        ),
        // A nameless quoted part the decoder fails on: Go's Close stops
        // there, and nextPart refuses what the decoder had not taken.
        (
            "qp_no_name_invalid_then_9600",
            1048576,
            false,
            no_name_qp([b"==\r\n".as_slice(), &long_qp_lines()].concat()),
            "ERR",
        ),
        (
            "qp_no_name_invalid_last_line",
            1048576,
            false,
            no_name_qp([long_qp_lines().as_slice(), b"=="].concat()),
            "OK V a=v",
        ),
        (
            "qp_no_name_line_4500",
            1048576,
            false,
            no_name_qp(vec![b'a'; 4500]),
            "ERR",
        ),
        (
            "qp_no_name_line_4096",
            1048576,
            false,
            no_name_qp(vec![b'a'; 4096]),
            "OK V a=v",
        ),
        (
            "qp_no_name_valid_9600",
            1048576,
            false,
            no_name_qp(long_qp_lines()),
            "OK V a=v",
        ),
        ]
    }

    /// A nameless quoted-printable part, then a value a=v.
    fn no_name_qp(part: Vec<u8>) -> Vec<u8> {
        [
            b"--XB\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".as_slice(),
            &part,
            b"\r\n--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n--XB--\r\n",
        ]
        .concat()
    }

    /// 120 lines of 78 "a" and CRLF: 9600 valid bytes.
    fn long_qp_lines() -> Vec<u8> {
        [[b'a'; 78].as_slice(), b"\r\n"].concat().repeat(120)
    }

    #[test]
    fn answers_are_gos() {
        for (name, max_memory, cut, body, want) in vectors() {
            assert_eq!(summary(pieces(&[&body], max_memory, cut)), want, "{name}");
        }
    }

    /// However the body is cut into reads, the form is the same.
    #[test]
    fn answers_do_not_depend_on_how_the_body_arrives() {
        // A fixed pseudo-random sequence.
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for (name, max_memory, cut, body, want) in vectors() {
            let check = |cuts: &[usize]| {
                let mut parts = Vec::new();
                let mut from = 0;
                for &at in cuts {
                    parts.push(&body[from..at]);
                    from = at;
                }
                parts.push(&body[from..]);
                assert_eq!(
                    summary(pieces(&parts, max_memory, cut)),
                    want,
                    "{name} cut at {cuts:?}"
                );
            };
            if body.len() <= 600 {
                // Every single cut, and a byte at a time.
                for at in 0..=body.len() {
                    check(&[at]);
                }
                check(&(1..body.len()).collect::<Vec<_>>());
            }
            for _ in 0..40 {
                let mut cuts: Vec<usize> = (0..1 + next(4)).map(|_| next(body.len() + 1)).collect();
                cuts.sort();
                check(&cuts);
            }
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hichat-multipart-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    async fn spooled(dir: &Path, body: &[&[u8]], max_memory: i64) -> Option<Form<SpooledFile>> {
        let chunks: Vec<Result<Bytes, ()>> =
            body.iter().map(|p| Ok(Bytes::copy_from_slice(p))).collect();
        let stream = futures_util::stream::iter(chunks);
        read_body(stream, i64::MAX, b"XB", max_memory, Some(dir.to_path_buf())).await
    }

    #[tokio::test]
    async fn answers_are_gos_with_a_temp_file() {
        let dir = temp_dir("answers");
        for (name, max_memory, cut, body, want) in vectors() {
            if cut {
                continue;
            }
            let form = spooled(&dir, &[&body], max_memory).await;
            assert_eq!(summary(form), want, "{name}");
            // The form is gone, and its temp file with it.
            assert!(listing(&dir).is_empty(), "{name}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn files_past_the_budget_are_sections_of_one_temp_file() {
        let dir = temp_dir("spool");
        let file = |name: &str, data: &[u8]| {
            let mut part =
                format!("--XB\r\nContent-Disposition: form-data; name=f; filename={name}\r\n\r\n")
                    .into_bytes();
            part.extend_from_slice(data);
            part.extend_from_slice(b"\r\n");
            part
        };
        // maxMemory 10: "one" (7 bytes) stays in memory and leaves 3;
        // "two" (8) and "three" (5000) do not fit and go to the file one
        // after the other; "four" (3) fits again.
        let three = vec![b't'; 5000];
        let mut body = [
            file("one", b"0123456"),
            file("two", b"abcdefgh"),
            file("three", &three),
            file("four", b"xyz"),
        ]
        .concat();
        body.extend_from_slice(b"--XB--\r\n");
        // In pieces, so that a part reaches the file in several writes.
        let parts: Vec<&[u8]> = body.chunks(700).collect();
        let form = spooled(&dir, &parts, 10).await.unwrap();
        let files = &form.files["f"];
        let place = |f: &SpooledFile| match &f.content {
            Content::Memory(data) => format!("memory {}", data.len()),
            Content::Disk { offset, size, .. } => format!("disk {offset}+{size}"),
        };
        assert_eq!(
            files.iter().map(place).collect::<Vec<_>>(),
            ["memory 7", "disk 0+8", "disk 8+5000", "memory 3"]
        );
        // os.CreateTemp("", "multipart-"): one file for the form.
        let names = listing(&dir);
        assert_eq!(names.len(), 1, "{names:?}");
        let number = names[0].strip_prefix("multipart-").unwrap();
        assert!(number.parse::<u32>().is_ok(), "{names:?}");
        let path = dir.join(&names[0]);
        assert_eq!(files[1].temp_path(), Some(path.as_path()));
        assert_eq!(files[0].temp_path(), None);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 5008);
        let read = |f: &SpooledFile| {
            use std::io::Read;
            let mut data = Vec::new();
            f.open().unwrap().read_to_end(&mut data).unwrap();
            data
        };
        assert_eq!(read(&files[0]), b"0123456");
        assert_eq!(read(&files[1]), b"abcdefgh");
        assert_eq!(read(&files[2]), three);
        assert_eq!(read(&files[3]), b"xyz");
        assert_eq!(files[2].size(), 5000);
        // The file lives as long as a part that points into it.
        let mut form = form;
        let mut files = form.files.remove("f").unwrap();
        drop(form);
        let (three_part, two_part) = (files.remove(2), files.remove(1));
        drop(files);
        drop(two_part);
        assert_eq!(read(&three_part), three);
        drop(three_part);
        assert!(listing(&dir).is_empty());

        // A form refused after a part went to the file leaves nothing.
        let mut cut_short = file("one", b"0123456789abcdef");
        cut_short
            .extend_from_slice(b"--XB\r\nContent-Disposition: form-data; name=g\r\n\r\nno end");
        assert!(spooled(&dir, &[&cut_short], 10).await.is_none());
        assert!(listing(&dir).is_empty());

        // A temp file that cannot be made refuses the form (os.CreateTemp's
        // error is ReadForm's), and only a form that needs one.
        let missing = dir.join("gone");
        assert!(spooled(&missing, &[&body], 10).await.is_none());
        assert!(spooled(&missing, &[&body], 1 << 20).await.is_some());

        // A part whose temp file is gone fails to open, as FileHeader.Open.
        let form = spooled(&dir, &[&body], 10).await.unwrap();
        std::fs::remove_file(dir.join(&listing(&dir)[0])).unwrap();
        assert!(form.files["f"][1].open().is_err());
        assert!(form.files["f"][0].open().is_ok());
        drop(form);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_cap_hands_out_the_bytes_under_it() {
        let one = b"--XB\r\nContent-Disposition: form-data; name=a\r\n\r\nv\r\n--XB--\r\n";
        let run = |cap: i64, chunks: Vec<&'static [u8]>| {
            let stream =
                futures_util::stream::iter(chunks).map(|c| Ok::<_, ()>(Bytes::from_static(c)));
            read_body(stream, cap, b"XB", 1 << 20, None)
                .now_or_never()
                .unwrap()
                .is_some()
        };
        let len = one.len() as i64;
        // A body of exactly the cap is not over it.
        assert!(run(len, vec![one]));
        // One byte over: the form still ends inside the cap.
        assert!(run(len, vec![one, b"x"]));
        // The form needs a byte past the cap: its last line end.
        assert!(!run(len - 1, vec![one]));
        assert!(!run(0, vec![one]));
        // A failed read counts like the cap: the bytes before it are used.
        let failing = |chunks: Vec<Result<&'static [u8], ()>>| {
            let stream = futures_util::stream::iter(chunks).map(|c| c.map(Bytes::from_static));
            read_body(stream, i64::MAX, b"XB", 1 << 20, None)
                .now_or_never()
                .unwrap()
                .is_some()
        };
        assert!(failing(vec![Ok(one), Err(())]));
        assert!(!failing(vec![Ok(&one[..one.len() - 3]), Err(())]));
    }
}

//! golang.org/x/net/html's Tokenizer (v0.64.0, token.go and escape.go), the
//! part parseOGMetadata drives: Next, TagName, TagAttr and Text over a
//! streaming reader, so the parse stops reading where Go's does (at `<body>`
//! or `</head>`). Then services/link_preview_service.go's parseOGMetadata.
//! Vectors from Go: tools/preview-vectors.go.

use super::html_entities::ENTITIES;
use std::io::Read;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TokenType {
    Error,
    Text,
    StartTag,
    EndTag,
    SelfClosingTag,
    Comment,
    Doctype,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ReadErr {
    Eof,
    Other,
}

#[derive(Clone, Copy, Default)]
struct Span {
    start: usize,
    end: usize,
}

pub struct Tokenizer<R: Read> {
    r: R,
    tt: TokenType,
    err: Option<ReadErr>,
    read_err: Option<ReadErr>,
    raw: Span,
    buf: Vec<u8>,
    data: Span,
    pending_attr: [Span; 2],
    attr: Vec<[Span; 2]>,
    attr_names: std::collections::HashSet<Vec<u8>>,
    n_attr_returned: usize,
    raw_tag: Vec<u8>,
    text_is_raw: bool,
    convert_nul: bool,
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\r' | b'\t' | 0x0c)
}

fn lower(mut b: Vec<u8>) -> Vec<u8> {
    b.make_ascii_lowercase();
    b
}

fn replace_nul(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    for &c in b {
        if c == 0 {
            out.extend("\u{fffd}".as_bytes());
        } else {
            out.push(c);
        }
    }
    out
}

/// convertNewlines: "\r\n" and "\r" become "\n".
fn convert_newlines(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\r' {
            out.push(b'\n');
            if s.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
        } else {
            out.push(s[i]);
        }
        i += 1;
    }
    out
}

impl<R: Read> Tokenizer<R> {
    pub fn new(r: R) -> Self {
        Tokenizer {
            r,
            tt: TokenType::Error,
            err: None,
            read_err: None,
            raw: Span::default(),
            buf: Vec::with_capacity(4096),
            data: Span::default(),
            pending_attr: [Span::default(); 2],
            attr: Vec::new(),
            attr_names: Default::default(),
            n_attr_returned: 0,
            raw_tag: Vec::new(),
            text_is_raw: false,
            convert_nul: false,
        }
    }

    /// readByte; 0 with self.err set at the end of input.
    fn read_byte(&mut self) -> u8 {
        if self.raw.end >= self.buf.len() {
            if let Some(e) = self.read_err {
                self.err = Some(e);
                return 0;
            }
            let mut chunk = [0u8; 4096];
            let n = loop {
                match self.r.read(&mut chunk) {
                    Ok(0) => {
                        self.read_err = Some(ReadErr::Eof);
                        break 0;
                    }
                    Ok(n) => break n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        self.read_err = Some(ReadErr::Other);
                        break 0;
                    }
                }
            };
            if n == 0 {
                self.err = self.read_err;
                return 0;
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
        let x = self.buf[self.raw.end];
        self.raw.end += 1;
        x
    }

    fn skip_white_space(&mut self) {
        if self.err.is_some() {
            return;
        }
        loop {
            let c = self.read_byte();
            if self.err.is_some() {
                return;
            }
            if !is_space(c) {
                self.raw.end -= 1;
                return;
            }
        }
    }

    fn read_raw_or_rcdata(&mut self) {
        if self.raw_tag == b"script" {
            self.read_script();
            self.data.end = self.raw.end;
            self.text_is_raw = true;
            self.raw_tag.clear();
            return;
        }
        loop {
            let c = self.read_byte();
            if self.err.is_some() {
                break;
            }
            if c != b'<' {
                continue;
            }
            let c = self.read_byte();
            if self.err.is_some() {
                break;
            }
            if c != b'/' {
                self.raw.end -= 1;
                continue;
            }
            if self.read_raw_end_tag() || self.err.is_some() {
                break;
            }
        }
        self.data.end = self.raw.end;
        self.text_is_raw = self.raw_tag != b"textarea" && self.raw_tag != b"title";
        self.raw_tag.clear();
    }

    fn read_raw_end_tag(&mut self) -> bool {
        for i in 0..self.raw_tag.len() {
            let c = self.read_byte();
            if self.err.is_some() {
                return false;
            }
            let t = self.raw_tag[i];
            if c != t && c != t.wrapping_sub(b'a' - b'A') {
                self.raw.end -= 1;
                return false;
            }
        }
        let c = self.read_byte();
        if self.err.is_some() {
            return false;
        }
        if is_space(c) || c == b'/' || c == b'>' {
            self.raw.end -= 3 + self.raw_tag.len();
            return true;
        }
        self.raw.end -= 1;
        false
    }

    /// readScript's state machine.
    fn read_script(&mut self) {
        #[derive(Clone, Copy)]
        enum S {
            Data,
            LessThan,
            EndTagOpen,
            EscapeStart,
            EscapeStartDash,
            Escaped,
            EscapedDash,
            EscapedDashDash,
            EscapedLessThan,
            EscapedEndTagOpen,
            DoubleEscapeStart,
            DoubleEscaped,
            DoubleEscapedDash,
            DoubleEscapedDashDash,
            DoubleEscapedLessThan,
            DoubleEscapeEnd,
        }
        let mut s = S::Data;
        loop {
            s = match s {
                S::Data => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    if c == b'<' { S::LessThan } else { S::Data }
                }
                S::LessThan => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    match c {
                        b'/' => S::EndTagOpen,
                        b'!' => S::EscapeStart,
                        _ => {
                            self.raw.end -= 1;
                            S::Data
                        }
                    }
                }
                S::EndTagOpen => {
                    if self.read_raw_end_tag() || self.err.is_some() {
                        return;
                    }
                    S::Data
                }
                S::EscapeStart => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    if c == b'-' {
                        S::EscapeStartDash
                    } else {
                        self.raw.end -= 1;
                        S::Data
                    }
                }
                S::EscapeStartDash => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    if c == b'-' {
                        S::EscapedDashDash
                    } else {
                        self.raw.end -= 1;
                        S::Data
                    }
                }
                S::Escaped => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    match c {
                        b'-' => S::EscapedDash,
                        b'<' => S::EscapedLessThan,
                        _ => S::Escaped,
                    }
                }
                S::EscapedDash => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    match c {
                        b'-' => S::EscapedDashDash,
                        b'<' => S::EscapedLessThan,
                        _ => S::Escaped,
                    }
                }
                S::EscapedDashDash => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    match c {
                        b'-' => S::EscapedDashDash,
                        b'<' => S::EscapedLessThan,
                        b'>' => S::Data,
                        _ => S::Escaped,
                    }
                }
                S::EscapedLessThan => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    if c == b'/' {
                        S::EscapedEndTagOpen
                    } else if c.is_ascii_alphabetic() {
                        S::DoubleEscapeStart
                    } else {
                        self.raw.end -= 1;
                        S::Data
                    }
                }
                S::EscapedEndTagOpen => {
                    if self.read_raw_end_tag() || self.err.is_some() {
                        return;
                    }
                    S::Escaped
                }
                S::DoubleEscapeStart => {
                    self.raw.end -= 1;
                    let mut next = None;
                    for i in 0..6 {
                        let c = self.read_byte();
                        if self.err.is_some() {
                            return;
                        }
                        if c != b"script"[i] && c != b"SCRIPT"[i] {
                            self.raw.end -= 1;
                            next = Some(S::Escaped);
                            break;
                        }
                    }
                    match next {
                        Some(n) => n,
                        None => {
                            let c = self.read_byte();
                            if self.err.is_some() {
                                return;
                            }
                            if is_space(c) || c == b'/' || c == b'>' {
                                S::DoubleEscaped
                            } else {
                                self.raw.end -= 1;
                                S::Escaped
                            }
                        }
                    }
                }
                S::DoubleEscaped => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    match c {
                        b'-' => S::DoubleEscapedDash,
                        b'<' => S::DoubleEscapedLessThan,
                        _ => S::DoubleEscaped,
                    }
                }
                S::DoubleEscapedDash => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    match c {
                        b'-' => S::DoubleEscapedDashDash,
                        b'<' => S::DoubleEscapedLessThan,
                        _ => S::DoubleEscaped,
                    }
                }
                S::DoubleEscapedDashDash => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    match c {
                        b'-' => S::DoubleEscapedDashDash,
                        b'<' => S::DoubleEscapedLessThan,
                        b'>' => S::Data,
                        _ => S::DoubleEscaped,
                    }
                }
                S::DoubleEscapedLessThan => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        return;
                    }
                    if c == b'/' {
                        S::DoubleEscapeEnd
                    } else {
                        self.raw.end -= 1;
                        S::DoubleEscaped
                    }
                }
                S::DoubleEscapeEnd => {
                    if self.read_raw_end_tag() {
                        self.raw.end += "</script>".len();
                        S::Escaped
                    } else if self.err.is_some() {
                        return;
                    } else {
                        S::DoubleEscaped
                    }
                }
            };
        }
    }

    fn read_comment(&mut self) {
        self.data.start = self.raw.end;
        let mut dash_count = 0;
        let mut beginning = true;
        loop {
            let c = self.read_byte();
            if self.err.is_some() {
                self.data.end = self.abrupt_comment_data_end();
                break;
            }
            match c {
                b'-' => {
                    dash_count += 1;
                    continue;
                }
                b'>' => {
                    if dash_count >= 2 || beginning {
                        self.data.end = self.raw.end - 3;
                        break;
                    }
                }
                b'!' if dash_count >= 2 => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        self.data.end = self.abrupt_comment_data_end();
                        break;
                    } else if c == b'>' {
                        self.data.end = self.raw.end - 4;
                        break;
                    } else if c == b'-' {
                        dash_count = 1;
                        beginning = false;
                        continue;
                    }
                }
                _ => {}
            }
            dash_count = 0;
            beginning = false;
        }
        if self.data.end < self.data.start {
            self.data.end = self.data.start;
        }
    }

    fn abrupt_comment_data_end(&self) -> usize {
        let raw = &self.buf[self.raw.start..self.raw.end];
        if raw.len() >= 4 {
            let raw = &raw[4..];
            if raw.ends_with(b"--!") {
                return self.raw.end - 3;
            } else if raw.ends_with(b"--") {
                return self.raw.end - 2;
            } else if raw.ends_with(b"-") {
                return self.raw.end - 1;
            }
        }
        self.raw.end
    }

    fn read_until_close_angle(&mut self) {
        self.data.start = self.raw.end;
        loop {
            let c = self.read_byte();
            if self.err.is_some() {
                self.data.end = self.raw.end;
                return;
            }
            if c == b'>' {
                self.data.end = self.raw.end - 1;
                return;
            }
        }
    }

    fn read_markup_declaration(&mut self) -> TokenType {
        self.data.start = self.raw.end;
        let mut c = [0u8; 2];
        for i in 0..2 {
            c[i] = self.read_byte();
            if self.err.is_some() {
                self.data.end = self.raw.end;
                if i == 1 && c[0] == b'>' {
                    self.data.end -= 1;
                }
                return TokenType::Comment;
            }
        }
        if c == *b"--" {
            self.read_comment();
            return TokenType::Comment;
        }
        self.raw.end -= 2;
        if self.read_doctype() {
            return TokenType::Doctype;
        }
        // allowCDATA is false: a CDATA section is a bogus comment.
        self.read_until_close_angle();
        TokenType::Comment
    }

    fn read_doctype(&mut self) -> bool {
        const S: &[u8] = b"DOCTYPE";
        for &want in S {
            let c = self.read_byte();
            if let Some(e) = self.err {
                if e == ReadErr::Eof {
                    self.raw.end = self.data.start;
                    self.err = None;
                    return false;
                }
                self.data.end = self.raw.end;
                return false;
            }
            if c != want && c != want + (b'a' - b'A') {
                self.raw.end = self.data.start;
                return false;
            }
        }
        self.skip_white_space();
        if self.err.is_some() {
            self.data.start = self.raw.end;
            self.data.end = self.raw.end;
            return true;
        }
        self.read_until_close_angle();
        true
    }

    fn start_tag_in(&self, ss: &[&[u8]]) -> bool {
        let name = &self.buf[self.data.start..self.data.end];
        ss.iter()
            .any(|s| name.eq_ignore_ascii_case(s) && name.len() == s.len())
    }

    fn read_start_tag(&mut self) -> TokenType {
        self.read_tag(true);
        if self.err.is_some() {
            return TokenType::Error;
        }
        let c = self.buf[self.data.start].to_ascii_lowercase();
        let raw = match c {
            b'i' => self.start_tag_in(&[b"iframe"]),
            b'n' => self.start_tag_in(&[b"noembed", b"noframes", b"noscript"]),
            b'p' => self.start_tag_in(&[b"plaintext"]),
            b's' => self.start_tag_in(&[b"script", b"style"]),
            b't' => self.start_tag_in(&[b"textarea", b"title"]),
            b'x' => self.start_tag_in(&[b"xmp"]),
            _ => false,
        };
        if raw {
            self.raw_tag = self.buf[self.data.start..self.data.end].to_ascii_lowercase();
        }
        let n = self.attr.len();
        if self.err.is_none()
            && self.buf[self.raw.end - 2] == b'/'
            && (n == 0 || self.raw.end - 2 != self.attr[n - 1][1].end.wrapping_sub(1))
        {
            return TokenType::SelfClosingTag;
        }
        TokenType::StartTag
    }

    fn read_tag(&mut self, save_attr: bool) {
        self.attr.clear();
        self.n_attr_returned = 0;
        self.attr_names.clear();
        self.read_tag_name();
        self.skip_white_space();
        if self.err.is_some() {
            return;
        }
        loop {
            let c = self.read_byte();
            if self.err.is_some() || c == b'>' {
                break;
            }
            self.raw.end -= 1;
            self.read_tag_attr_key();
            self.read_tag_attr_val();
            let k = self.pending_attr[0];
            let key = self.buf[k.start..k.end].to_ascii_lowercase();
            if save_attr && k.start != k.end && !self.attr_names.contains(&key) {
                self.attr.push(self.pending_attr);
                self.attr_names.insert(key);
            }
            self.skip_white_space();
            if self.err.is_some() {
                break;
            }
        }
    }

    fn read_tag_name(&mut self) {
        self.data.start = self.raw.end - 1;
        loop {
            let c = self.read_byte();
            if self.err.is_some() {
                self.data.end = self.raw.end;
                return;
            }
            if is_space(c) {
                self.data.end = self.raw.end - 1;
                return;
            }
            if c == b'/' || c == b'>' {
                self.raw.end -= 1;
                self.data.end = self.raw.end;
                return;
            }
        }
    }

    fn read_tag_attr_key(&mut self) {
        self.pending_attr[0].start = self.raw.end;
        loop {
            let c = self.read_byte();
            if self.err.is_some() {
                self.pending_attr[0].end = self.raw.end;
                return;
            }
            if c == b'=' && self.pending_attr[0].start + 1 == self.raw.end {
                continue;
            }
            if c == b'=' || is_space(c) || c == b'/' || c == b'>' {
                self.raw.end -= 1;
                self.pending_attr[0].end = self.raw.end;
                return;
            }
        }
    }

    fn read_tag_attr_val(&mut self) {
        self.pending_attr[1].start = self.raw.end;
        self.pending_attr[1].end = self.raw.end;
        self.skip_white_space();
        if self.err.is_some() {
            return;
        }
        let c = self.read_byte();
        if self.err.is_some() {
            return;
        }
        if c == b'/' {
            return;
        }
        if c != b'=' {
            self.raw.end -= 1;
            return;
        }
        self.skip_white_space();
        if self.err.is_some() {
            return;
        }
        let quote = self.read_byte();
        if self.err.is_some() {
            return;
        }
        match quote {
            b'>' => {
                self.raw.end -= 1;
            }
            b'\'' | b'"' => {
                self.pending_attr[1].start = self.raw.end;
                loop {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        self.pending_attr[1].end = self.raw.end;
                        return;
                    }
                    if c == quote {
                        self.pending_attr[1].end = self.raw.end - 1;
                        return;
                    }
                }
            }
            _ => {
                self.pending_attr[1].start = self.raw.end - 1;
                loop {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        self.pending_attr[1].end = self.raw.end;
                        return;
                    }
                    if is_space(c) {
                        self.pending_attr[1].end = self.raw.end - 1;
                        return;
                    }
                    if c == b'>' {
                        self.raw.end -= 1;
                        self.pending_attr[1].end = self.raw.end;
                        return;
                    }
                }
            }
        }
    }

    /// Next.
    pub fn next_token(&mut self) -> TokenType {
        self.raw.start = self.raw.end;
        self.data.start = self.raw.end;
        self.data.end = self.raw.end;
        if self.err.is_some() {
            self.tt = TokenType::Error;
            return self.tt;
        }
        if !self.raw_tag.is_empty() {
            if self.raw_tag == b"plaintext" {
                while self.err.is_none() {
                    self.read_byte();
                }
                self.data.end = self.raw.end;
                self.text_is_raw = true;
            } else {
                self.read_raw_or_rcdata();
            }
            if self.data.end > self.data.start {
                self.tt = TokenType::Text;
                self.convert_nul = true;
                return self.tt;
            }
        }
        self.text_is_raw = false;
        self.convert_nul = false;
        loop {
            let c = self.read_byte();
            if self.err.is_some() {
                break;
            }
            if c != b'<' {
                continue;
            }
            let c = self.read_byte();
            if self.err.is_some() {
                break;
            }
            let token_type = if c.is_ascii_alphabetic() {
                TokenType::StartTag
            } else if c == b'/' {
                TokenType::EndTag
            } else if c == b'!' || c == b'?' {
                TokenType::Comment
            } else {
                self.raw.end -= 1;
                continue;
            };
            let x = self.raw.end - 2;
            if self.raw.start < x {
                self.raw.end = x;
                self.data.end = x;
                self.tt = TokenType::Text;
                return self.tt;
            }
            match token_type {
                TokenType::StartTag => {
                    self.tt = self.read_start_tag();
                    return self.tt;
                }
                TokenType::EndTag => {
                    let c = self.read_byte();
                    if self.err.is_some() {
                        break;
                    }
                    if c == b'>' {
                        self.tt = TokenType::Comment;
                        return self.tt;
                    }
                    if c.is_ascii_alphabetic() {
                        self.read_tag(false);
                        self.tt = if self.err.is_some() {
                            TokenType::Error
                        } else {
                            TokenType::EndTag
                        };
                        return self.tt;
                    }
                    self.raw.end -= 1;
                    self.read_until_close_angle();
                    self.tt = TokenType::Comment;
                    return self.tt;
                }
                _ => {
                    if c == b'!' {
                        self.tt = self.read_markup_declaration();
                        return self.tt;
                    }
                    self.raw.end -= 1;
                    self.read_until_close_angle();
                    self.tt = TokenType::Comment;
                    return self.tt;
                }
            }
        }
        if self.raw.start < self.raw.end {
            self.data.end = self.raw.end;
            self.tt = TokenType::Text;
            return self.tt;
        }
        self.tt = TokenType::Error;
        self.tt
    }

    /// Text.
    pub fn text(&mut self) -> Option<Vec<u8>> {
        match self.tt {
            TokenType::Text | TokenType::Comment | TokenType::Doctype => {
                let s = self.buf[self.data.start..self.data.end].to_vec();
                self.data.start = self.raw.end;
                self.data.end = self.raw.end;
                let mut s = convert_newlines(&s);
                if (self.convert_nul || self.tt == TokenType::Comment) && s.contains(&0) {
                    s = replace_nul(&s);
                }
                if !self.text_is_raw {
                    s = unescape(&s, false);
                }
                Some(s)
            }
            _ => None,
        }
    }

    /// TagName.
    pub fn tag_name(&mut self) -> (Vec<u8>, bool) {
        if self.data.start < self.data.end
            && matches!(
                self.tt,
                TokenType::StartTag | TokenType::EndTag | TokenType::SelfClosingTag
            )
        {
            let s = replace_nul(&self.buf[self.data.start..self.data.end]);
            self.data.start = self.raw.end;
            self.data.end = self.raw.end;
            return (lower(s), self.n_attr_returned < self.attr.len());
        }
        (Vec::new(), false)
    }

    /// TagAttr.
    pub fn tag_attr(&mut self) -> (Vec<u8>, Vec<u8>, bool) {
        if self.n_attr_returned < self.attr.len()
            && matches!(self.tt, TokenType::StartTag | TokenType::SelfClosingTag)
        {
            let x = self.attr[self.n_attr_returned];
            self.n_attr_returned += 1;
            let key = replace_nul(&self.buf[x[0].start..x[0].end]);
            let val = replace_nul(&self.buf[x[1].start..x[1].end]);
            return (
                lower(key),
                unescape(&convert_newlines(&val), true),
                self.n_attr_returned < self.attr.len(),
            );
        }
        (Vec::new(), Vec::new(), false)
    }
}

/// The Windows-1252 replacements for &#x80; to &#x9F;.
const REPLACEMENT_TABLE: [u32; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0x008D, 0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
];

const LONGEST_ENTITY_WITHOUT_SEMICOLON: usize = 6;

fn entity(name: &[u8]) -> Option<(u32, u32)> {
    ENTITIES
        .binary_search_by(|(n, _, _)| n.as_bytes().cmp(name))
        .ok()
        .map(|i| (ENTITIES[i].1, ENTITIES[i].2))
}

/// unescapeEntity: (rune, second rune or 0, bytes consumed).
fn unescape_entity(s: &[u8], attribute: bool) -> (u32, u32, usize) {
    let mut i = 1;
    if s.len() <= 1 {
        return (u32::from(b'&'), 0, 1);
    }
    if s[i] == b'#' {
        if s.len() <= 2 {
            return (u32::from(b'&'), 0, 1);
        }
        i += 1;
        let mut hex = false;
        if s[i] == b'x' || s[i] == b'X' {
            hex = true;
            i += 1;
        }
        let i0 = i;
        let mut x: u32 = 0;
        while i < s.len() {
            let c = s[i];
            let (d, mult) = if hex {
                match c {
                    b'0'..=b'9' => (c - b'0', 16),
                    b'a'..=b'f' => (c - b'a' + 10, 16),
                    b'A'..=b'F' => (c - b'A' + 10, 16),
                    _ => break,
                }
            } else {
                match c {
                    b'0'..=b'9' => (c - b'0', 10),
                    _ => break,
                }
            };
            if x <= 0x10FFFF {
                x = mult * x + u32::from(d);
            }
            i += 1;
        }
        if i == i0 {
            return (u32::from(b'&'), 0, 1);
        }
        if i < s.len() && s[i] == b';' {
            i += 1;
        }
        if (0x80..=0x9F).contains(&x) {
            x = REPLACEMENT_TABLE[(x - 0x80) as usize];
        } else if x == 0 || (0xD800..=0xDFFF).contains(&x) || x > 0x10FFFF {
            x = 0xFFFD;
        }
        return (x, 0, i);
    }
    while i < s.len() {
        let c = s[i];
        i += 1;
        if c.is_ascii_alphanumeric() {
            continue;
        }
        if c != b';' {
            i -= 1;
        }
        break;
    }
    let name = &s[1..i];
    // No name, or an attribute value's "&name=" without a semicolon: the
    // ampersand stays literal.
    let literal = name.is_empty()
        || (attribute && name[name.len() - 1] != b';' && s.len() > i && s[i] == b'=');
    if literal {
        return (u32::from(b'&'), 0, 1);
    }
    if let Some((r1, r2)) = entity(name) {
        return (r1, r2, i);
    }
    if !attribute {
        let max_len = (name.len() - 1).min(LONGEST_ENTITY_WITHOUT_SEMICOLON);
        let mut j = max_len;
        while j > 1 {
            if let Some((r1, 0)) = entity(&name[..j]) {
                return (r1, 0, j + 1);
            }
            j -= 1;
        }
    }
    (u32::from(b'&'), 0, 1)
}

/// utf8.AppendRune: an invalid rune is U+FFFD.
fn append_rune(out: &mut Vec<u8>, r: u32) {
    let c = char::from_u32(r).unwrap_or('\u{fffd}');
    let mut tmp = [0u8; 4];
    out.extend(c.encode_utf8(&mut tmp).as_bytes());
}

/// unescape.
pub fn unescape(b: &[u8], attribute: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut src = 0;
    while src < b.len() {
        if b[src] != b'&' {
            out.push(b[src]);
            src += 1;
            continue;
        }
        let (r1, r2, n) = unescape_entity(&b[src..], attribute);
        if n == 1 && r1 == u32::from(b'&') {
            out.push(b'&');
            src += 1;
            continue;
        }
        append_rune(&mut out, r1);
        if r2 != 0 {
            append_rune(&mut out, r2);
        }
        src += n;
    }
    out
}

/// ogData.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OgData {
    pub title: Vec<u8>,
    pub description: Vec<u8>,
    pub image_url: Vec<u8>,
    pub site_name: Vec<u8>,
    pub favicon_url: Vec<u8>,
}

/// strings.TrimSpace over bytes: Unicode white space at both ends; an
/// invalid byte decodes as U+FFFD, which is not space, and stops the trim.
pub fn trim_space(s: &[u8]) -> Vec<u8> {
    let first = |b: &[u8]| -> Option<(char, usize)> {
        (1..=b.len().min(4)).find_map(|w| {
            std::str::from_utf8(&b[..w])
                .ok()
                .and_then(|t| t.chars().next().map(|c| (c, w)))
        })
    };
    let last = |b: &[u8]| -> Option<(char, usize)> {
        (1..=b.len().min(4)).find_map(|w| {
            std::str::from_utf8(&b[b.len() - w..])
                .ok()
                .filter(|t| t.chars().count() == 1)
                .and_then(|t| t.chars().next().map(|c| (c, w)))
        })
    };
    let mut start = 0;
    while let Some((c, w)) = first(&s[start..]) {
        if !c.is_whitespace() {
            break;
        }
        start += w;
    }
    let mut end = s.len();
    while end > start {
        match last(&s[start..end]) {
            Some((c, w)) if c.is_whitespace() => end -= w,
            _ => break,
        }
    }
    s[start..end].to_vec()
}

fn read_attrs<R: Read>(t: &mut Tokenizer<R>) -> std::collections::HashMap<Vec<u8>, Vec<u8>> {
    let mut attrs = std::collections::HashMap::new();
    loop {
        let (key, val, more) = t.tag_attr();
        if !key.is_empty() {
            attrs.insert(key, val);
        }
        if !more {
            break;
        }
    }
    attrs
}

/// parseOGMetadata.
pub fn parse_og<R: Read>(r: R) -> OgData {
    let mut og = OgData::default();
    let (mut tw_title, mut tw_desc, mut tw_image) = (Vec::new(), Vec::new(), Vec::new());
    let mut html_title = Vec::new();
    let mut meta_desc = Vec::new();
    let mut in_title = false;
    let mut in_head = false;
    let mut t = Tokenizer::new(r);
    let set = |dst: &mut Vec<u8>, v: &[u8]| {
        if dst.is_empty() {
            *dst = v.to_vec();
        }
    };
    loop {
        match t.next_token() {
            TokenType::Error => break,
            TokenType::StartTag | TokenType::SelfClosingTag => {
                let (name, has_attr) = t.tag_name();
                match name.as_slice() {
                    b"head" => in_head = true,
                    b"body" => break,
                    b"title" => {
                        if in_head {
                            in_title = true;
                        }
                    }
                    b"meta" => {
                        if !has_attr {
                            continue;
                        }
                        let attrs = read_attrs(&mut t);
                        let get = |k: &[u8]| attrs.get(k).cloned().unwrap_or_default();
                        let (prop, name, content) =
                            (get(b"property"), get(b"name"), get(b"content"));
                        if content.is_empty() {
                            continue;
                        }
                        match prop.as_slice() {
                            b"og:title" => set(&mut og.title, &content),
                            b"og:description" => set(&mut og.description, &content),
                            b"og:image" => set(&mut og.image_url, &content),
                            b"og:site_name" => set(&mut og.site_name, &content),
                            _ => {}
                        }
                        match name.as_slice() {
                            b"twitter:title" => set(&mut tw_title, &content),
                            b"twitter:description" => set(&mut tw_desc, &content),
                            b"twitter:image" => set(&mut tw_image, &content),
                            b"description" => set(&mut meta_desc, &content),
                            _ => {}
                        }
                    }
                    b"link" => {
                        if !has_attr {
                            continue;
                        }
                        let attrs = read_attrs(&mut t);
                        let rel = attrs
                            .get(&b"rel"[..])
                            .cloned()
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let href = attrs.get(&b"href"[..]).cloned().unwrap_or_default();
                        if !href.is_empty() && (rel == b"icon" || rel == b"shortcut icon") {
                            set(&mut og.favicon_url, &href);
                        }
                    }
                    _ => {}
                }
            }
            TokenType::Text => {
                if in_title {
                    html_title = trim_space(&t.text().unwrap_or_default());
                }
            }
            TokenType::EndTag => {
                let (name, _) = t.tag_name();
                if name == b"title" {
                    in_title = false;
                }
                if name == b"head" {
                    break;
                }
            }
            _ => {}
        }
    }
    if og.title.is_empty() {
        og.title = tw_title;
    }
    if og.title.is_empty() {
        og.title = html_title;
    }
    if og.description.is_empty() {
        og.description = tw_desc;
    }
    if og.description.is_empty() {
        og.description = meta_desc;
    }
    if og.image_url.is_empty() {
        og.image_url = tw_image;
    }
    og.title.truncate(300);
    og.description.truncate(500);
    og
}

//! The LiveKit signal messages the music bot sends and reads (plan-v2 §6),
//! on the server's hand-rolled protobuf codec ([`Fields`]):
//!
//! - every `SignalRequest` the Go SDK sends for the bot, byte-equal to Go's
//!   `proto.Marshal` (fields in number order; an empty oneof member is still
//!   written, so `Leave{UNKNOWN_REASON}` is `42 00`);
//! - `SignalResponse` decoding with `proto.Unmarshal`'s rules where the
//!   engine can see them: unknown fields and fields of the wrong wire type
//!   are skipped, a singular message seen twice is merged, the last oneof
//!   member wins (every member of the oneof is known, with its wire type:
//!   a member of another wire type is an unknown field), and a malformed
//!   message or a string that is not UTF-8 is an error. The wire rules are
//!   protowire's: field numbers 1 to 2^29-1, a varint's 10th byte 0 or 1,
//!   groups consumed to their matching end (a lone end group, wire types 6
//!   and 7 and a mismatched end are errors);
//! - the TrackInfo echoed in `SyncState` re-encoded as Go re-marshals a
//!   parsed message: known fields in number order, unknown ones after them;
//! - the trickle `candidateInit` JSON of pion's `ICECandidateInit` (§6.2);
//! - protojson text frames (§6.3) over the whole SignalResponse schema,
//!   with protojson's errors for unknown names, duplicate fields and a
//!   second oneof member, positions included.
//!
//! Vectors from Go: tests/lk_signal_go_vectors.txt, made by
//! tools/lk-signal-vectors.go.

use super::proto_schema::{ENUMS, MESSAGES};
use crate::gojson::{self, Value};
use crate::voice::livekit::{Field, Fields};

// ---------------------------------------------------------------- Fields

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// protowire.ConsumeVarint: at most 10 bytes, and the 10th must be 0 or 1.
fn get_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for k in 0..10 {
        let byte = *b.get(*i)?;
        *i += 1;
        if k == 9 && byte > 1 {
            return None;
        }
        v |= u64::from(byte & 0x7f) << (7 * k);
        if byte < 0x80 {
            return Some(v);
        }
    }
    None
}

/// protowire.MaxValidNumber.
const MAX_FIELD_NUMBER: u64 = (1 << 29) - 1;
/// The wire type of a group's start and end.
const START_GROUP: u8 = 3;
const END_GROUP: u8 = 4;

/// One field off the wire as proto.Unmarshal reads it: the tag (number 1 to
/// 2^29-1; an end group or wire type 6 or 7 is an error), then the value.
/// A group (only ever an unknown field: proto3 has none) is consumed up to
/// its matching end and kept whole, end tag included, as wire type 3.
fn next_field(b: &[u8], i: &mut usize) -> Result<Field, String> {
    let bad = || ERR_WIRE.to_string();
    let key = get_varint(b, i).ok_or_else(bad)?;
    let (number, wire) = (key >> 3, (key & 7) as u8);
    if number == 0 || number > MAX_FIELD_NUMBER || wire == END_GROUP {
        return Err(bad());
    }
    let mut f = Field {
        number,
        wire,
        varint: 0,
        bytes: Vec::new(),
    };
    let start = *i;
    match wire {
        0 => f.varint = get_varint(b, i).ok_or_else(bad)?,
        1 | 5 => {
            let n = if wire == 1 { 8 } else { 4 };
            f.bytes = b.get(*i..*i + n).ok_or_else(bad)?.to_vec();
            *i += n;
        }
        2 => {
            let n = usize::try_from(get_varint(b, i).ok_or_else(bad)?).map_err(|_| bad())?;
            let end = i.checked_add(n).ok_or_else(bad)?;
            f.bytes = b.get(*i..end).ok_or_else(bad)?.to_vec();
            *i = end;
        }
        START_GROUP => {
            skip_group(b, i, number)?;
            f.bytes = b[start..*i].to_vec();
        }
        _ => return Err(bad()),
    }
    Ok(f)
}

/// protowire's consumeFieldValueD for a group: fields up to the end tag of
/// the same number (ConsumeTag: number 0 refused; numbers up to 2^31-1
/// accepted inside a group), nested groups included, without recursion.
fn skip_group(b: &[u8], i: &mut usize, number: u64) -> Result<(), String> {
    let bad = || ERR_WIRE.to_string();
    let mut open = vec![number];
    while let Some(&top) = open.last() {
        let key = get_varint(b, i).ok_or_else(bad)?;
        let (n, wire) = (key >> 3, (key & 7) as u8);
        if n == 0 || n > i32::MAX as u64 {
            return Err(bad());
        }
        match wire {
            0 => {
                get_varint(b, i).ok_or_else(bad)?;
            }
            1 | 5 => {
                let len = if wire == 1 { 8 } else { 4 };
                b.get(*i..*i + len).ok_or_else(bad)?;
                *i += len;
            }
            2 => {
                let len = usize::try_from(get_varint(b, i).ok_or_else(bad)?).map_err(|_| bad())?;
                let end = i.checked_add(len).ok_or_else(bad)?;
                b.get(*i..end).ok_or_else(bad)?;
                *i = end;
            }
            START_GROUP => {
                // DefaultRecursionLimit.
                if open.len() > 10_000 {
                    return Err(bad());
                }
                open.push(n);
            }
            END_GROUP => {
                if n != top {
                    return Err(bad());
                }
                open.pop();
            }
            _ => return Err(bad()),
        }
    }
    Ok(())
}

/// Every field of one message, in wire order, with proto.Unmarshal's wire
/// rules (see `next_field`).
fn parse_wire(b: &[u8]) -> Result<Fields, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        out.push(next_field(b, &mut i)?);
    }
    Ok(Fields(out))
}

/// `parse_wire` for bytes already validated: their fields, or none.
fn fields_of(b: &[u8]) -> Fields {
    parse_wire(b).unwrap_or_default()
}

/// Functions added to the server's protobuf helper for the signal messages.
impl Fields {
    /// A varint field (uint32, int32 >= 0, bool, enum); proto3 leaves a zero
    /// out.
    pub fn set_varint(&mut self, number: u64, v: u64) {
        self.remove(number);
        if v != 0 {
            self.0.push(Field {
                number,
                wire: 0,
                varint: v,
                bytes: Vec::new(),
            });
        }
    }

    /// One element of a repeated string: written even when empty.
    #[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
    pub fn push_str(&mut self, number: u64, s: &str) {
        self.0.push(Field {
            number,
            wire: 2,
            varint: 0,
            bytes: s.as_bytes().to_vec(),
        });
    }

    /// One element of a repeated message, or a singular message given as
    /// its encoded bytes.
    #[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
    pub fn push_message_bytes(&mut self, number: u64, bytes: Vec<u8>) {
        self.0.push(Field {
            number,
            wire: 2,
            varint: 0,
            bytes,
        });
    }

    /// Every length-delimited value of field `number`, in wire order.
    pub fn all_bytes(&self, number: u64) -> Vec<&[u8]> {
        self.0
            .iter()
            .filter(|f| f.number == number && f.wire == 2)
            .map(|f| f.bytes.as_slice())
            .collect()
    }

    /// A singular message field as proto.Unmarshal leaves it: every
    /// occurrence merged into one (the concatenation of their bytes). None
    /// when the field is absent.
    pub fn merged(&self, number: u64) -> Option<Fields> {
        let parts = self.all_bytes(number);
        if parts.is_empty() {
            return None;
        }
        parse_wire(&parts.concat()).ok()
    }

    /// Every element of a repeated message field, decoded with
    /// proto.Unmarshal's wire rules (a group in an unknown field is
    /// skipped, not a failure as in `messages`).
    pub fn messages_go(&self, number: u64) -> Vec<Fields> {
        self.all_bytes(number).into_iter().map(fields_of).collect()
    }

    /// The bytes of a length-delimited field, last occurrence.
    pub fn bytes_of(&self, number: u64) -> Vec<u8> {
        self.0
            .iter()
            .rev()
            .find(|f| f.number == number && f.wire == 2)
            .map(|f| f.bytes.clone())
            .unwrap_or_default()
    }

    /// Whether a varint field is present and non-zero (a bool).
    pub fn flag(&self, number: u64) -> bool {
        self.varint(number) != 0
    }
}

// ---------------------------------------------------------------- schema

/// A field's protobuf kind, as protoreflect names it.
#[allow(dead_code)] // the generated table names the kinds it has
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int32,
    Sint32,
    Uint32,
    Int64,
    Sint64,
    Uint64,
    Fixed32,
    Sfixed32,
    Fixed64,
    Sfixed64,
    Float,
    Double,
    String,
    Bytes,
    /// Index into ENUMS.
    Enum(usize),
    /// Index into MESSAGES.
    Message(usize),
}

pub struct FieldDesc {
    pub number: u64,
    pub json: &'static str,
    pub proto: &'static str,
    pub kind: Kind,
    pub repeated: bool,
    pub packed: bool,
    pub map: bool,
    /// A member of a oneof (proto3 optional included): its zero value is
    /// still written.
    pub oneof: bool,
    /// The oneof's full name ("" for none), for protojson's "oneof ... is
    /// already set".
    pub oneof_name: &'static str,
}

#[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
pub struct MsgDesc {
    pub name: &'static str,
    pub map_entry: bool,
    pub fields: &'static [FieldDesc],
}

#[allow(dead_code)] // recovery (plan-v2 step 12): a Leave's reason in the log
pub struct EnumDesc {
    pub name: &'static str,
    pub values: &'static [(&'static str, i32)],
}

#[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
fn msg_index(name: &str) -> usize {
    MESSAGES
        .iter()
        .position(|m| m.name == name)
        .unwrap_or_else(|| panic!("{name} is not in the schema"))
}

fn wire_of(kind: Kind) -> u8 {
    match kind {
        Kind::Fixed32 | Kind::Sfixed32 | Kind::Float => 5,
        Kind::Fixed64 | Kind::Sfixed64 | Kind::Double => 1,
        Kind::String | Kind::Bytes | Kind::Message(_) => 2,
        _ => 0,
    }
}

/// The name of an enum value as Go's `String()` prints it: the name, or the
/// number when it has none.
#[allow(dead_code)] // recovery (plan-v2 step 12): a Leave's reason in the log
pub fn enum_name(enum_name: &str, v: i32) -> String {
    ENUMS
        .iter()
        .find(|e| e.name == enum_name)
        .and_then(|e| e.values.iter().find(|(_, n)| *n == v))
        .map(|(n, _)| (*n).to_string())
        .unwrap_or_else(|| v.to_string())
}

/// proto.Unmarshal's error texts.
pub const ERR_WIRE: &str = "proto: cannot parse invalid wire-format data";
pub const ERR_UTF8: &str = "string field contains invalid UTF-8";

/// What proto.Unmarshal checks of message `msg`, in one pass in wire
/// order so that the first fault is the one Go reports: the wire format of
/// every field, and of known fields at every depth their values (a known
/// message is checked where it stands, strings must be UTF-8, packed
/// scalars must parse). A known field of another wire type is unknown.
fn validate(b: &[u8], msg: usize) -> Result<(), String> {
    let desc = &MESSAGES[msg];
    let mut i = 0;
    while i < b.len() {
        let f = next_field(b, &mut i)?;
        let Some(fd) = desc.fields.iter().find(|d| d.number == f.number) else {
            continue;
        };
        let want = wire_of(fd.kind);
        if f.wire == want {
            match fd.kind {
                Kind::String if std::str::from_utf8(&f.bytes).is_err() => {
                    return Err(ERR_UTF8.to_string());
                }
                Kind::Message(m) => validate(&f.bytes, m)?,
                _ => {}
            }
        } else if fd.repeated && want != 2 && f.wire == 2 {
            // Packed: varints that parse, or whole fixed-size values.
            let mut j = 0;
            while j < f.bytes.len() {
                match want {
                    0 => {
                        get_varint(&f.bytes, &mut j).ok_or_else(|| ERR_WIRE.to_string())?;
                    }
                    w => {
                        j += if w == 5 { 4 } else { 8 };
                        if j > f.bytes.len() {
                            return Err(ERR_WIRE.to_string());
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

/// A scalar value decoded off the wire, kept as its wire value.
#[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
#[derive(Clone)]
enum Scalar {
    Varint(u64),
    Fixed(Vec<u8>),
}

/// A known field of a message being re-encoded: its descriptor, its
/// scalar values and its length-delimited values, in wire order.
#[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
type Known<'a> = (&'a FieldDesc, Vec<Scalar>, Vec<Vec<u8>>);

/// The canonical encoding of message `msg` as Go's proto.Marshal writes a
/// message it parsed from `b`: known fields in number order (singular
/// scalars last-wins and left out when zero, singular messages merged,
/// repeated scalars packed when the field is packed), then the unknown
/// fields in the order they came. Map entries go out sorted by key, as
/// Deterministic marshalling has them.
#[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
pub fn canonical(b: &[u8], msg: usize) -> Result<Vec<u8>, String> {
    let fields = parse_wire(b)?;
    let desc = &MESSAGES[msg];
    let mut known: Vec<Known> = Vec::new();
    let mut unknown: Vec<&Field> = Vec::new();
    for f in &fields.0 {
        let Some(fd) = desc.fields.iter().find(|d| d.number == f.number) else {
            unknown.push(f);
            continue;
        };
        let want = wire_of(fd.kind);
        let packed_ok = fd.repeated && want != 2 && f.wire == 2;
        if f.wire != want && !packed_ok {
            unknown.push(f);
            continue;
        }
        let slot = match known.iter().position(|(d, _, _)| d.number == fd.number) {
            Some(i) => i,
            None => {
                known.push((fd, Vec::new(), Vec::new()));
                known.len() - 1
            }
        };
        let (_, scalars, blobs) = &mut known[slot];
        match fd.kind {
            Kind::String => {
                if std::str::from_utf8(&f.bytes).is_err() {
                    return Err(ERR_UTF8.to_string());
                }
                blobs.push(f.bytes.clone());
            }
            Kind::Bytes | Kind::Message(_) => blobs.push(f.bytes.clone()),
            _ if packed_ok => {
                let mut i = 0;
                while i < f.bytes.len() {
                    match want {
                        0 => scalars.push(Scalar::Varint(
                            get_varint(&f.bytes, &mut i).ok_or_else(|| ERR_WIRE.to_string())?,
                        )),
                        w => {
                            let n = if w == 5 { 4 } else { 8 };
                            let v = f.bytes.get(i..i + n).ok_or_else(|| ERR_WIRE.to_string())?;
                            scalars.push(Scalar::Fixed(v.to_vec()));
                            i += n;
                        }
                    }
                }
            }
            _ => scalars.push(if f.wire == 0 {
                Scalar::Varint(f.varint)
            } else {
                Scalar::Fixed(f.bytes.clone())
            }),
        }
    }
    known.sort_by_key(|(d, _, _)| d.number);
    let mut out = Vec::new();
    for (fd, scalars, blobs) in known {
        let key = |out: &mut Vec<u8>, wire: u8| put_varint(out, (fd.number << 3) | u64::from(wire));
        match fd.kind {
            Kind::Message(m) if fd.map => {
                // Last value per key wins; sorted by the key's bytes.
                let mut entries: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
                for e in &blobs {
                    let enc = canonical(e, m)?;
                    let ef = parse_wire(&enc)?;
                    let k =
                        ef.0.iter()
                            .find(|x| x.number == 1)
                            .map(|x| {
                                if x.wire == 0 {
                                    x.varint.to_be_bytes().to_vec()
                                } else {
                                    x.bytes.clone()
                                }
                            })
                            .unwrap_or_default();
                    entries.retain(|(kk, _)| *kk != k);
                    entries.push((k, enc));
                }
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                for (_, enc) in entries {
                    key(&mut out, 2);
                    put_varint(&mut out, enc.len() as u64);
                    out.extend(enc);
                }
            }
            Kind::Message(m) if fd.repeated => {
                for e in &blobs {
                    let enc = canonical(e, m)?;
                    key(&mut out, 2);
                    put_varint(&mut out, enc.len() as u64);
                    out.extend(enc);
                }
            }
            Kind::Message(m) => {
                let enc = canonical(&blobs.concat(), m)?;
                key(&mut out, 2);
                put_varint(&mut out, enc.len() as u64);
                out.extend(enc);
            }
            Kind::String | Kind::Bytes if fd.repeated => {
                for e in &blobs {
                    key(&mut out, 2);
                    put_varint(&mut out, e.len() as u64);
                    out.extend(e);
                }
            }
            Kind::String | Kind::Bytes => {
                let last = blobs.last().cloned().unwrap_or_default();
                if !last.is_empty() || fd.oneof {
                    key(&mut out, 2);
                    put_varint(&mut out, last.len() as u64);
                    out.extend(last);
                }
            }
            kind => {
                let norm = |s: &Scalar| -> Scalar {
                    match (s, kind) {
                        // Go keeps an int32/enum as int32 and writes it
                        // sign-extended; a bool is 0 or 1.
                        (Scalar::Varint(v), Kind::Int32 | Kind::Enum(_)) => {
                            Scalar::Varint(*v as i32 as i64 as u64)
                        }
                        (Scalar::Varint(v), Kind::Uint32) => Scalar::Varint(*v as u32 as u64),
                        (Scalar::Varint(v), Kind::Sint32) => Scalar::Varint(*v as u32 as u64),
                        (Scalar::Varint(v), Kind::Bool) => Scalar::Varint(u64::from(*v != 0)),
                        (s, _) => s.clone(),
                    }
                };
                let is_zero = |s: &Scalar| match s {
                    Scalar::Varint(v) => *v == 0,
                    // -0.0 is not zero for Go's float fields.
                    Scalar::Fixed(b) => b.iter().all(|x| *x == 0),
                };
                let put = |out: &mut Vec<u8>, s: &Scalar| match s {
                    Scalar::Varint(v) => put_varint(out, *v),
                    Scalar::Fixed(b) => out.extend(b),
                };
                if fd.repeated {
                    let values: Vec<Scalar> = scalars.iter().map(norm).collect();
                    if fd.packed {
                        if values.is_empty() {
                            continue;
                        }
                        let mut body = Vec::new();
                        for v in &values {
                            put(&mut body, v);
                        }
                        key(&mut out, 2);
                        put_varint(&mut out, body.len() as u64);
                        out.extend(body);
                    } else {
                        for v in &values {
                            key(&mut out, wire_of(kind));
                            put(&mut out, v);
                        }
                    }
                } else if let Some(v) = scalars.last().map(norm)
                    && (!is_zero(&v) || fd.oneof)
                {
                    key(&mut out, wire_of(kind));
                    put(&mut out, &v);
                }
            }
        }
    }
    for f in unknown {
        put_varint(&mut out, (f.number << 3) | u64::from(f.wire));
        match f.wire {
            0 => put_varint(&mut out, f.varint),
            2 => {
                put_varint(&mut out, f.bytes.len() as u64);
                out.extend(&f.bytes);
            }
            _ => out.extend(&f.bytes),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- requests

/// livekit.SignalTarget.
pub const PUBLISHER: u64 = 0;
pub const SUBSCRIBER: u64 = 1;
/// livekit.DisconnectReason.
pub const UNKNOWN_REASON: u64 = 0;
pub const CLIENT_INITIATED: u64 = 1;
/// livekit.TrackSource MICROPHONE, TrackType AUDIO, Encryption.Type GCM.
pub const MICROPHONE: u64 = 2;
pub const AUDIO: u64 = 0;
pub const GCM: u64 = 1;
/// livekit.ClientConfigSetting ENABLED (force_relay).
pub const ENABLED: u64 = 2;
/// LeaveRequest.Action.
pub const DISCONNECT: u64 = 0;
pub const RESUME: u64 = 1;
pub const RECONNECT: u64 = 2;

/// livekit.SessionDescription; `mid_to_track_id` (4) is never sent and is
/// not read in the two-PC mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionDescription {
    /// "offer" or "answer".
    pub kind: String,
    pub sdp: String,
    pub id: u32,
}

impl SessionDescription {
    fn fields(&self) -> Fields {
        let mut f = Fields::default();
        f.set_str(1, &self.kind);
        f.set_str(2, &self.sdp);
        f.set_varint(3, u64::from(self.id));
        f
    }

    fn parse(f: &Fields) -> SessionDescription {
        SessionDescription {
            kind: f.string(1),
            sdp: f.string(2),
            id: f.varint(3) as u32,
        }
    }
}

/// livekit.TrickleRequest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrickleRequest {
    /// The JSON of an ICECandidateInit.
    pub candidate_init: String,
    pub target: u64,
    pub final_: bool,
}

/// livekit.AddTrackRequest, the fields the SDK fills
/// (localparticipant.go prepareTrackPublication).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddTrackRequest {
    pub cid: String,
    pub name: String,
    pub kind: u64,
    pub width: u32,
    pub height: u32,
    pub muted: bool,
    pub disable_dtx: bool,
    pub source: u64,
    pub sid: String,
    pub stereo: bool,
    pub disable_red: bool,
    pub encryption: u64,
    pub stream: String,
    pub backup_codec_policy: u64,
    pub packet_trailer_features: Vec<u64>,
}

impl AddTrackRequest {
    /// The request for the music track: Name "music", Source MICROPHONE,
    /// Stereo, DisableDTX, Encryption GCM (services/music_bot_pipeline.go).
    pub fn music(cid: &str) -> AddTrackRequest {
        AddTrackRequest {
            cid: cid.to_string(),
            name: "music".to_string(),
            kind: AUDIO,
            source: MICROPHONE,
            disable_dtx: true,
            stereo: true,
            encryption: GCM,
            ..AddTrackRequest::default()
        }
    }
}

/// livekit.UpdateSubscription without participant_tracks (the sync state
/// never sets them).
#[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateSubscription {
    pub track_sids: Vec<String>,
    pub subscribe: bool,
}

/// livekit.DataChannelInfo.
#[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DataChannelInfo {
    pub label: String,
    pub id: u32,
    pub target: u64,
}

/// livekit.SyncState as room.go sendSyncState fills it.
#[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
#[derive(Debug, Clone, Default)]
pub struct SyncState {
    pub answer: Option<SessionDescription>,
    pub subscription: Option<UpdateSubscription>,
    /// (cid, the publication's TrackInfo).
    pub publish_tracks: Vec<(String, Option<TrackInfo>)>,
    pub data_channels: Vec<DataChannelInfo>,
    pub offer: Option<SessionDescription>,
    pub track_sids_disabled: Vec<String>,
}

fn request(number: u64, inner: &Fields) -> Vec<u8> {
    let mut f = Fields::default();
    f.set_message(number, inner);
    f.encode()
}

/// SignalRequest{offer}.
pub fn offer(sd: &SessionDescription) -> Vec<u8> {
    request(1, &sd.fields())
}

/// SignalRequest{answer}.
pub fn answer(sd: &SessionDescription) -> Vec<u8> {
    request(2, &sd.fields())
}

/// SignalRequest{trickle}.
pub fn trickle(t: &TrickleRequest) -> Vec<u8> {
    let mut f = Fields::default();
    f.set_str(1, &t.candidate_init);
    f.set_varint(2, t.target);
    f.set_bool(3, t.final_);
    request(3, &f)
}

/// SignalRequest{add_track}.
pub fn add_track(r: &AddTrackRequest) -> Vec<u8> {
    let mut f = Fields::default();
    f.set_str(1, &r.cid);
    f.set_str(2, &r.name);
    f.set_varint(3, r.kind);
    f.set_varint(4, u64::from(r.width));
    f.set_varint(5, u64::from(r.height));
    f.set_bool(6, r.muted);
    f.set_bool(7, r.disable_dtx);
    f.set_varint(8, r.source);
    f.set_str(11, &r.sid);
    f.set_bool(12, r.stereo);
    f.set_bool(13, r.disable_red);
    f.set_varint(14, r.encryption);
    f.set_str(15, &r.stream);
    f.set_varint(16, r.backup_codec_policy);
    f.set_packed(18, &r.packet_trailer_features);
    request(4, &f)
}

/// SignalRequest{mute}.
pub fn mute(sid: &str, muted: bool) -> Vec<u8> {
    let mut f = Fields::default();
    f.set_str(1, sid);
    f.set_bool(2, muted);
    request(5, &f)
}

/// SignalRequest{leave} as SendLeaveWithReason builds it: only the reason.
pub fn leave(reason: u64) -> Vec<u8> {
    let mut f = Fields::default();
    f.set_varint(2, reason);
    request(8, &f)
}

/// SignalRequest{sync_state}.
#[allow(dead_code)] // SyncState after a resume (plan-v2 step 12)
pub fn sync_state(s: &SyncState) -> Result<Vec<u8>, String> {
    let mut f = Fields::default();
    if let Some(a) = &s.answer {
        f.set_message(1, &a.fields());
    }
    if let Some(sub) = &s.subscription {
        let mut m = Fields::default();
        for sid in &sub.track_sids {
            m.push_str(1, sid);
        }
        m.set_bool(2, sub.subscribe);
        f.set_message(2, &m);
    }
    let track_info = msg_index("livekit.TrackInfo");
    for (cid, track) in &s.publish_tracks {
        let mut m = Fields::default();
        m.set_str(1, cid);
        if let Some(t) = track {
            m.push_message_bytes(2, canonical(&t.raw, track_info)?);
        }
        f.push_message_bytes(3, m.encode());
    }
    for dc in &s.data_channels {
        let mut m = Fields::default();
        m.set_str(1, &dc.label);
        m.set_varint(2, u64::from(dc.id));
        m.set_varint(3, dc.target);
        f.push_message_bytes(4, m.encode());
    }
    if let Some(o) = &s.offer {
        f.set_message(5, &o.fields());
    }
    for sid in &s.track_sids_disabled {
        f.push_str(6, sid);
    }
    Ok(request(12, &f))
}

// ---------------------------------------------------------------- responses

/// livekit.Room, the fields the SDK keeps.
#[allow(dead_code)] // a decoded message is complete; the tests compare it with Go's
#[derive(Debug, Clone, Default)]
pub struct Room {
    pub sid: String,
    pub name: String,
    pub metadata: String,
    pub active_recording: bool,
    pub num_participants: u32,
}

impl Room {
    fn parse(f: &Fields) -> Room {
        Room {
            sid: f.string(1),
            name: f.string(2),
            metadata: f.string(8),
            active_recording: f.flag(10),
            num_participants: f.varint(9) as u32,
        }
    }
}

/// livekit.TrackInfo: what the engine reads, and the received bytes (all
/// occurrences merged) for echoing it back in a SyncState.
#[allow(dead_code)] // a decoded message is complete; the tests compare it with Go's
#[derive(Debug, Clone, Default)]
pub struct TrackInfo {
    pub sid: String,
    pub kind: i32,
    pub name: String,
    pub muted: bool,
    pub source: i32,
    pub mime_type: String,
    pub mid: String,
    pub stereo: bool,
    pub disable_dtx: bool,
    pub encryption: i32,
    pub stream: String,
    pub raw: Vec<u8>,
}

impl TrackInfo {
    fn parse(raw: Vec<u8>) -> TrackInfo {
        let f = fields_of(&raw);
        TrackInfo {
            sid: f.string(1),
            kind: f.varint(2) as i32,
            name: f.string(3),
            muted: f.flag(4),
            source: f.varint(9) as i32,
            mime_type: f.string(11),
            mid: f.string(12),
            stereo: f.flag(14),
            disable_dtx: f.flag(8),
            encryption: f.varint(16) as i32,
            stream: f.string(17),
            raw,
        }
    }
}

/// livekit.ParticipantInfo, the fields the SDK uses.
#[allow(dead_code)] // a decoded message is complete; the tests compare it with Go's
#[derive(Debug, Clone, Default)]
pub struct ParticipantInfo {
    pub sid: String,
    pub identity: String,
    pub name: String,
    pub state: i32,
    pub metadata: String,
    pub kind: i32,
    pub is_publisher: bool,
    /// ParticipantPermission, undecoded (the test listener reports it).
    pub permission: Option<Fields>,
    /// DisconnectReason, of a participant that left.
    pub disconnect_reason: i32,
    /// The attributes map: the last value of each key, sorted by key.
    pub attributes: Vec<(String, String)>,
    pub tracks: Vec<TrackInfo>,
}

impl ParticipantInfo {
    fn parse(f: &Fields) -> ParticipantInfo {
        let mut attributes: Vec<(String, String)> = Vec::new();
        for e in f.messages_go(15) {
            let (k, v) = (e.string(1), e.string(2));
            attributes.retain(|(kk, _)| *kk != k);
            attributes.push((k, v));
        }
        attributes.sort();
        ParticipantInfo {
            sid: f.string(1),
            identity: f.string(2),
            name: f.string(9),
            state: f.varint(3) as i32,
            metadata: f.string(5),
            kind: f.varint(14) as i32,
            is_publisher: f.flag(13),
            permission: f.merged(11),
            disconnect_reason: f.varint(16) as i32,
            attributes,
            tracks: f
                .all_bytes(4)
                .into_iter()
                .map(|b| TrackInfo::parse(b.to_vec()))
                .collect(),
        }
    }
}

/// livekit.ICEServer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}

fn ice_servers(f: &Fields, number: u64) -> Vec<IceServer> {
    f.all_bytes(number)
        .into_iter()
        .map(|b| {
            let s = fields_of(b);
            IceServer {
                urls: s
                    .all_bytes(1)
                    .into_iter()
                    .map(|u| String::from_utf8_lossy(u).into_owned())
                    .collect(),
                username: s.string(2),
                credential: s.string(3),
            }
        })
        .collect()
}

/// livekit.ClientConfiguration: the settings the engine reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientConfiguration {
    pub resume_connection: i32,
    /// ENABLED (2) makes the ICE policy relay-only.
    pub force_relay: i32,
}

impl ClientConfiguration {
    fn parse(f: &Fields) -> ClientConfiguration {
        ClientConfiguration {
            resume_connection: f.varint(3) as i32,
            force_relay: f.varint(5) as i32,
        }
    }
}

/// livekit.ServerInfo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerInfo {
    pub edition: i32,
    pub version: String,
    pub protocol: i32,
    pub region: String,
    pub node_id: String,
}

impl ServerInfo {
    fn parse(f: &Fields) -> ServerInfo {
        ServerInfo {
            edition: f.varint(1) as i32,
            version: f.string(2),
            protocol: f.varint(3) as i32,
            region: f.string(4),
            node_id: f.string(5),
        }
    }
}

/// livekit.JoinResponse.
#[allow(dead_code)] // a decoded message is complete; the tests compare it with Go's
#[derive(Debug, Clone, Default)]
pub struct JoinResponse {
    pub room: Option<Room>,
    pub participant: Option<ParticipantInfo>,
    pub other_participants: Vec<ParticipantInfo>,
    pub ice_servers: Vec<IceServer>,
    pub subscriber_primary: bool,
    pub alternative_url: String,
    pub client_configuration: Option<ClientConfiguration>,
    /// Ignored by the SDK, kept for the tests.
    pub ping_timeout: i32,
    pub ping_interval: i32,
    pub server_info: Option<ServerInfo>,
    pub sif_trailer: Vec<u8>,
    pub fast_publish: bool,
}

fn participants(f: &Fields, number: u64) -> Vec<ParticipantInfo> {
    f.all_bytes(number)
        .into_iter()
        .map(|b| ParticipantInfo::parse(&fields_of(b)))
        .collect()
}

impl JoinResponse {
    fn parse(f: &Fields) -> JoinResponse {
        JoinResponse {
            room: f.merged(1).map(|r| Room::parse(&r)),
            participant: f.merged(2).map(|p| ParticipantInfo::parse(&p)),
            other_participants: participants(f, 3),
            ice_servers: ice_servers(f, 5),
            subscriber_primary: f.flag(6),
            alternative_url: f.string(7),
            client_configuration: f.merged(8).map(|c| ClientConfiguration::parse(&c)),
            ping_timeout: f.varint(10) as i32,
            ping_interval: f.varint(11) as i32,
            server_info: f.merged(12).map(|s| ServerInfo::parse(&s)),
            sif_trailer: f.bytes_of(13),
            fast_publish: f.flag(15),
        }
    }
}

/// livekit.RegionInfo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegionInfo {
    pub region: String,
    pub url: String,
    pub distance: i64,
}

/// livekit.LeaveRequest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeaveRequest {
    pub can_reconnect: bool,
    pub reason: i32,
    pub action: i32,
    /// None when the message has no `regions`.
    pub regions: Option<Vec<RegionInfo>>,
}

impl LeaveRequest {
    fn parse(f: &Fields) -> LeaveRequest {
        LeaveRequest {
            can_reconnect: f.flag(1),
            reason: f.varint(2) as i32,
            action: f.varint(3) as i32,
            regions: f.merged(4).map(|r| {
                r.messages_go(1)
                    .iter()
                    .map(|g| RegionInfo {
                        region: g.string(1),
                        url: g.string(2),
                        distance: g.varint(3) as i64,
                    })
                    .collect()
            }),
        }
    }

    /// DisconnectReason.String(), as `reconnect received leave, reason: %s`
    /// prints it.
    #[allow(dead_code)] // recovery (plan-v2 step 12)
    pub fn reason_name(&self) -> String {
        enum_name("livekit.DisconnectReason", self.reason)
    }
}

/// livekit.ReconnectResponse.
#[allow(dead_code)] // recovery (plan-v2 step 12)
#[derive(Debug, Clone, Default)]
pub struct ReconnectResponse {
    pub ice_servers: Vec<IceServer>,
    pub client_configuration: Option<ClientConfiguration>,
    pub server_info: Option<ServerInfo>,
    pub last_message_seq: u32,
}

/// livekit.RoomMovedResponse.
#[allow(dead_code)] // a decoded message is complete; the tests compare it with Go's
#[derive(Debug, Clone, Default)]
pub struct RoomMoved {
    pub room: Option<Room>,
    pub token: String,
    pub participant: Option<ParticipantInfo>,
    pub other_participants: Vec<ParticipantInfo>,
}

/// A SignalResponse: the member of its oneof.
#[allow(dead_code)] // a decoded message is complete; the tests compare it with Go's
#[derive(Debug, Clone)]
pub enum Response {
    Join(JoinResponse),
    Answer(SessionDescription),
    Offer(SessionDescription),
    Trickle(TrickleRequest),
    /// ParticipantUpdate.participants.
    Update(Vec<ParticipantInfo>),
    /// (cid, track).
    TrackPublished(String, Option<TrackInfo>),
    Leave(LeaveRequest),
    /// MuteTrackRequest (sid, muted).
    Mute(String, bool),
    /// SpeakersChanged.speakers, undecoded.
    SpeakersChanged(Vec<Fields>),
    RoomUpdate(Option<Room>),
    /// ConnectionQualityUpdate.updates, undecoded.
    ConnectionQuality(Vec<Fields>),
    RefreshToken(String),
    /// TrackUnpublishedResponse.track_sid.
    TrackUnpublished(String),
    Reconnect(ReconnectResponse),
    /// TrackSubscribed.track_sid.
    TrackSubscribed(String),
    RoomMoved(RoomMoved),
    /// Another member, by field number (pong, quality updates and the
    /// rest the engine does not act on), undecoded.
    Other(u64, Vec<u8>),
    /// No member set.
    None,
}

/// proto.Unmarshal into a SignalResponse.
pub fn decode_response(b: &[u8]) -> Result<Response, String> {
    validate(b, 0)?;
    let fields = parse_wire(b)?;
    // The oneof: every field of SignalResponse is a member (the schema has
    // them all; 7 is not one). A member with another wire type is an
    // unknown field. A message member seen again is merged into the one
    // held; a scalar or string member replaces it, and so does a different
    // member.
    let mut member: Option<(u64, Vec<u8>)> = None;
    for f in &fields.0 {
        let Some(fd) = MESSAGES[0].fields.iter().find(|d| d.number == f.number) else {
            continue;
        };
        if f.wire != wire_of(fd.kind) {
            continue;
        }
        match &mut member {
            Some((n, bytes)) if *n == f.number && matches!(fd.kind, Kind::Message(_)) => {
                bytes.extend(&f.bytes)
            }
            _ => member = Some((f.number, f.bytes.clone())),
        }
    }
    let Some((number, bytes)) = member else {
        return Ok(Response::None);
    };
    let m = || fields_of(&bytes);
    Ok(match number {
        1 => Response::Join(JoinResponse::parse(&m())),
        2 => Response::Answer(SessionDescription::parse(&m())),
        3 => Response::Offer(SessionDescription::parse(&m())),
        4 => {
            let t = m();
            Response::Trickle(TrickleRequest {
                candidate_init: t.string(1),
                target: t.varint(2),
                final_: t.flag(3),
            })
        }
        5 => Response::Update(participants(&m(), 1)),
        6 => {
            let t = m();
            let track = {
                let parts = t.all_bytes(2);
                (!parts.is_empty()).then(|| TrackInfo::parse(parts.concat()))
            };
            Response::TrackPublished(t.string(1), track)
        }
        8 => Response::Leave(LeaveRequest::parse(&m())),
        9 => {
            let t = m();
            Response::Mute(t.string(1), t.flag(2))
        }
        10 => Response::SpeakersChanged(m().messages_go(1)),
        11 => Response::RoomUpdate(m().merged(1).map(|r| Room::parse(&r))),
        12 => Response::ConnectionQuality(m().messages_go(1)),
        16 => Response::RefreshToken(String::from_utf8_lossy(&bytes).into_owned()),
        17 => Response::TrackUnpublished(m().string(1)),
        19 => {
            let r = m();
            Response::Reconnect(ReconnectResponse {
                ice_servers: ice_servers(&r, 1),
                client_configuration: r.merged(2).map(|c| ClientConfiguration::parse(&c)),
                server_info: r.merged(3).map(|s| ServerInfo::parse(&s)),
                last_message_seq: r.varint(4) as u32,
            })
        }
        23 => Response::TrackSubscribed(m().string(1)),
        24 => {
            let r = m();
            Response::RoomMoved(RoomMoved {
                room: r.merged(1).map(|x| Room::parse(&x)),
                token: r.string(2),
                participant: r.merged(3).map(|p| ParticipantInfo::parse(&p)),
                other_participants: participants(&r, 4),
            })
        }
        n => Response::Other(n, bytes),
    })
}

// ---------------------------------------------------------------- protojson

/// protojson.Unmarshal of a text frame into a SignalResponse (plan-v2
/// §6.3): the JSON is turned into the protobuf bytes Go would marshal,
/// then decoded as a binary frame. Field names may be the JSON (lowerCamel)
/// or the proto name; enums are names or numbers; 64-bit integers may be
/// strings; bytes are base64. As in protojson, a name the schema does not
/// know is an error, and so is a field given twice or a second member of a
/// oneof; those errors carry protojson's `(line L:C)` position and the raw
/// token.
pub fn from_json(text: &[u8]) -> Result<Response, String> {
    decode_response(&json_to_proto(text)?)
}

/// The protobuf encoding of a protojson SignalResponse.
pub fn json_to_proto(text: &[u8]) -> Result<Vec<u8>, String> {
    if std::str::from_utf8(text).is_err() {
        return Err("proto: syntax error: invalid UTF-8".to_string());
    }
    let v = gojson::parse_document(text).ok_or_else(|| "proto: syntax error".to_string())?;
    let mut i = 0;
    let pos = scan_json(text, &mut i);
    json_message(&v, &pos, 0).map_err(|e| e.text(text))
}

/// Where a JSON value stands in the text: its first byte and the end of
/// its token (for an object or array, of the whole value), with the key
/// tokens of an object's members and the positions of its member values or
/// array elements, in document order.
#[derive(Default)]
struct JPos {
    start: usize,
    end: usize,
    keys: Vec<(usize, usize)>,
    items: Vec<JPos>,
}

/// Not one stack frame a level: a text frame may nest 10000 of them.
impl Drop for JPos {
    fn drop(&mut self) {
        let mut rest = std::mem::take(&mut self.items);
        while let Some(mut p) = rest.pop() {
            rest.append(&mut p.items);
        }
    }
}

fn skip_ws(t: &[u8], i: &mut usize) {
    while *i < t.len() && matches!(t[*i], b' ' | b'\t' | b'\n' | b'\r') {
        *i += 1;
    }
}

/// The end of the string token that starts at `i`.
fn scan_string(t: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < t.len() {
        match t[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    t.len()
}

/// The positions of the JSON value at `i` (the text already parsed, so its
/// nesting is within gojson's limit; the open containers are kept on a list,
/// not on the stack).
fn scan_json(t: &[u8], i: &mut usize) -> JPos {
    // Each open container, and whether it is an object.
    let mut open: Vec<(JPos, bool)> = Vec::new();
    loop {
        skip_ws(t, i);
        let mut p = JPos {
            start: *i,
            end: 0,
            keys: Vec::new(),
            items: Vec::new(),
        };
        match t.get(*i) {
            Some(b'{') | Some(b'[') => {
                open.push((p, t[*i] == b'{'));
                *i += 1;
            }
            c => {
                if c == Some(&b'"') {
                    *i = scan_string(t, *i);
                } else {
                    while *i < t.len()
                        && !matches!(t[*i], b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r')
                    {
                        *i += 1;
                    }
                }
                p.end = *i;
                let Some((parent, _)) = open.last_mut() else {
                    return p;
                };
                parent.items.push(p);
            }
        }
        // Up to the next value of the innermost container, closing those
        // that end here.
        loop {
            skip_ws(t, i);
            match t.get(*i) {
                Some(b',') => *i += 1,
                Some(b'}') | Some(b']') | None => {
                    *i += 1;
                    let Some((mut p, _)) = open.pop() else {
                        return JPos::default();
                    };
                    p.end = *i;
                    let Some((parent, _)) = open.last_mut() else {
                        return p;
                    };
                    parent.items.push(p);
                }
                Some(_) => break,
            }
        }
        if let Some((p, true)) = open.last_mut() {
            let end = scan_string(t, *i);
            p.keys.push((*i, end));
            *i = end;
            skip_ws(t, i);
            *i += 1; // ':'
        }
    }
}

/// A protojson error: where its token is, and what is wrong.
struct JErr {
    start: usize,
    end: usize,
    kind: JErrKind,
}

enum JErrKind {
    UnexpectedToken,
    UnknownField,
    DuplicateField,
    OneofSet(&'static str),
    /// (kind, JSON name)
    InvalidValue(&'static str, &'static str),
    DuplicateMapKey,
    InvalidMapKey(&'static str),
}

impl JErr {
    fn at_key(keys: &[(usize, usize)], k: usize, kind: JErrKind) -> JErr {
        let (start, end) = keys.get(k).copied().unwrap_or_default();
        JErr { start, end, kind }
    }

    fn at_value(p: &JPos, kind: JErrKind) -> JErr {
        JErr {
            start: p.start,
            end: p.end,
            kind,
        }
    }

    /// decoder.newError / syntaxError: the line and the column (runes,
    /// from 1) of the token, and its raw text (`{` or `[` for an object or
    /// array).
    fn text(&self, t: &[u8]) -> String {
        let before = &t[..self.start.min(t.len())];
        let line = before.iter().filter(|b| **b == b'\n').count() + 1;
        let from = before
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |n| n + 1);
        let col = String::from_utf8_lossy(&before[from..]).chars().count() + 1;
        let raw = match t.get(self.start) {
            Some(b'{') | Some(b'[') => String::from_utf8_lossy(&t[self.start..self.start + 1]),
            _ => String::from_utf8_lossy(&t[self.start..self.end.min(t.len())]),
        };
        let what = match &self.kind {
            JErrKind::UnexpectedToken => {
                return format!("proto: syntax error (line {line}:{col}): unexpected token {raw}");
            }
            JErrKind::UnknownField => format!("unknown field {raw}"),
            JErrKind::DuplicateField => format!("duplicate field {raw}"),
            JErrKind::OneofSet(name) => {
                format!("error parsing {raw}, oneof {name} is already set")
            }
            JErrKind::InvalidValue(kind, json) => {
                format!("invalid value for {kind} field {json}: {raw}")
            }
            JErrKind::DuplicateMapKey => format!("duplicate map key {raw}"),
            JErrKind::InvalidMapKey(kind) => format!("invalid value for {kind} key: {raw}"),
        };
        format!("proto: (line {line}:{col}): {what}")
    }
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Bool => "bool",
        Kind::Int32 => "int32",
        Kind::Sint32 => "sint32",
        Kind::Uint32 => "uint32",
        Kind::Int64 => "int64",
        Kind::Sint64 => "sint64",
        Kind::Uint64 => "uint64",
        Kind::Fixed32 => "fixed32",
        Kind::Sfixed32 => "sfixed32",
        Kind::Fixed64 => "fixed64",
        Kind::Sfixed64 => "sfixed64",
        Kind::Float => "float",
        Kind::Double => "double",
        Kind::String => "string",
        Kind::Bytes => "bytes",
        Kind::Enum(_) => "enum",
        Kind::Message(_) => "message",
    }
}

/// decoder.unmarshalMessage: members in document order; an unknown name,
/// a field given twice and a second member of a oneof are errors; null
/// leaves a field unset.
fn json_message(v: &Value, p: &JPos, msg: usize) -> Result<Vec<u8>, JErr> {
    let Value::Object(members) = v else {
        return Err(JErr::at_value(p, JErrKind::UnexpectedToken));
    };
    let desc = &MESSAGES[msg];
    let mut out: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut seen: Vec<u64> = Vec::new();
    let mut seen_oneofs: Vec<&str> = Vec::new();
    let none = JPos::default();
    for (k, (key, val)) in members.iter().enumerate() {
        let vp = p.items.get(k).unwrap_or(&none);
        let Some(fd) = desc.fields.iter().find(|f| f.json == key || f.proto == key) else {
            return Err(JErr::at_key(&p.keys, k, JErrKind::UnknownField));
        };
        if seen.contains(&fd.number) {
            return Err(JErr::at_key(&p.keys, k, JErrKind::DuplicateField));
        }
        seen.push(fd.number);
        if matches!(val, Value::Null) {
            continue;
        }
        let mut buf = Vec::new();
        if fd.map {
            let (Value::Object(entries), Kind::Message(entry)) = (val, fd.kind) else {
                return Err(JErr::at_value(vp, JErrKind::UnexpectedToken));
            };
            let edesc = &MESSAGES[entry];
            let (kd, vd) = (&edesc.fields[0], &edesc.fields[1]);
            let mut keys_seen: Vec<&str> = Vec::new();
            for (j, (mk, ev)) in entries.iter().enumerate() {
                let key_err =
                    || JErr::at_key(&vp.keys, j, JErrKind::InvalidMapKey(kind_name(kd.kind)));
                let key_value = match kd.kind {
                    Kind::String => Value::Str(mk.clone()),
                    Kind::Bool => match mk.as_str() {
                        "true" => Value::Bool(true),
                        "false" => Value::Bool(false),
                        _ => return Err(key_err()),
                    },
                    _ => Value::Num(mk.clone()),
                };
                let mut e = Vec::new();
                json_field(&mut e, kd, &key_value, &none, true).map_err(|_| key_err())?;
                if keys_seen.contains(&mk.as_str()) {
                    return Err(JErr::at_key(&vp.keys, j, JErrKind::DuplicateMapKey));
                }
                keys_seen.push(mk);
                json_field(&mut e, vd, ev, vp.items.get(j).unwrap_or(&none), true)?;
                put_varint(&mut buf, (fd.number << 3) | 2);
                put_varint(&mut buf, e.len() as u64);
                buf.extend(e);
            }
        } else if fd.repeated {
            let Value::Array(items) = val else {
                return Err(JErr::at_value(vp, JErrKind::UnexpectedToken));
            };
            if fd.packed {
                let mut body = Vec::new();
                for (j, it) in items.iter().enumerate() {
                    json_scalar(&mut body, fd, it, vp.items.get(j).unwrap_or(&none))?;
                }
                if !items.is_empty() {
                    put_varint(&mut buf, (fd.number << 3) | 2);
                    put_varint(&mut buf, body.len() as u64);
                    buf.extend(body);
                }
            } else {
                for (j, it) in items.iter().enumerate() {
                    json_field(&mut buf, fd, it, vp.items.get(j).unwrap_or(&none), true)?;
                }
            }
        } else {
            if !fd.oneof_name.is_empty() {
                if seen_oneofs.contains(&fd.oneof_name) {
                    return Err(JErr::at_key(&p.keys, k, JErrKind::OneofSet(fd.oneof_name)));
                }
                seen_oneofs.push(fd.oneof_name);
            }
            json_field(&mut buf, fd, val, vp, fd.oneof)?;
        }
        out.push((fd.number, buf));
    }
    out.sort_by_key(|(n, _)| *n);
    Ok(out.into_iter().flat_map(|(_, b)| b).collect())
}

/// One field with its key; a zero scalar is left out unless `keep_zero`.
fn json_field(
    out: &mut Vec<u8>,
    fd: &FieldDesc,
    v: &Value,
    p: &JPos,
    keep_zero: bool,
) -> Result<(), JErr> {
    if let Kind::Message(m) = fd.kind {
        let body = json_message(v, p, m)?;
        put_varint(out, (fd.number << 3) | 2);
        put_varint(out, body.len() as u64);
        out.extend(body);
        return Ok(());
    }
    let mut body = Vec::new();
    json_scalar(&mut body, fd, v, p)?;
    let zero = match fd.kind {
        Kind::String | Kind::Bytes => body.len() == 1 && body[0] == 0,
        Kind::Float
        | Kind::Double
        | Kind::Fixed32
        | Kind::Fixed64
        | Kind::Sfixed32
        | Kind::Sfixed64 => body.iter().all(|b| *b == 0),
        _ => body == [0],
    };
    if zero && !keep_zero {
        return Ok(());
    }
    put_varint(out, (fd.number << 3) | u64::from(wire_of(fd.kind)));
    out.extend(body);
    Ok(())
}

/// An integer as protojson reads it: a JSON number or a string holding
/// one, integral (an exponent is allowed if the value stays integral).
fn json_int(v: &Value) -> Option<i128> {
    let text = match v {
        Value::Num(n) => n.as_str(),
        Value::Str(s) => s.as_str(),
        _ => return None,
    };
    if let Ok(i) = text.parse::<i128>() {
        return Some(i);
    }
    let f: f64 = text.parse().ok()?;
    (f.is_finite() && f.fract() == 0.0 && f.abs() < 1.9e19).then_some(f as i128)
}

fn json_float(v: &Value) -> Option<f64> {
    match v {
        Value::Num(n) => n.parse().ok(),
        Value::Str(s) => match s.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            s => s.parse().ok(),
        },
        _ => None,
    }
}

fn base64_any(s: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    let url = s.contains('-') || s.contains('_');
    let padded = s.len().is_multiple_of(4);
    let engine = match (url, padded) {
        (false, true) => &STANDARD,
        (false, false) => &STANDARD_NO_PAD,
        (true, true) => &URL_SAFE,
        (true, false) => &URL_SAFE_NO_PAD,
    };
    engine.decode(s).ok()
}

/// A scalar's wire value, without its key.
fn json_scalar(out: &mut Vec<u8>, fd: &FieldDesc, v: &Value, p: &JPos) -> Result<(), JErr> {
    let bad = || JErr::at_value(p, JErrKind::InvalidValue(kind_name(fd.kind), fd.json));
    match fd.kind {
        Kind::Bool => match v {
            Value::Bool(b) => put_varint(out, u64::from(*b)),
            _ => return Err(bad()),
        },
        Kind::String => match v {
            Value::Str(s) => {
                put_varint(out, s.len() as u64);
                out.extend(s.as_bytes());
            }
            _ => return Err(bad()),
        },
        Kind::Bytes => match v {
            Value::Str(s) => {
                let b = base64_any(s).ok_or_else(bad)?;
                put_varint(out, b.len() as u64);
                out.extend(b);
            }
            _ => return Err(bad()),
        },
        Kind::Enum(e) => {
            let n: i64 = match v {
                Value::Str(name) => ENUMS[e]
                    .values
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, x)| i64::from(*x))
                    .ok_or_else(bad)?,
                Value::Num(_) => {
                    let i = json_int(v).ok_or_else(bad)?;
                    i32::try_from(i).map_err(|_| bad())?.into()
                }
                _ => return Err(bad()),
            };
            put_varint(out, n as u64);
        }
        Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => {
            let i = i32::try_from(json_int(v).ok_or_else(bad)?).map_err(|_| bad())?;
            match fd.kind {
                Kind::Int32 => put_varint(out, i64::from(i) as u64),
                Kind::Sint32 => put_varint(out, zigzag(i64::from(i)) as u32 as u64),
                _ => out.extend(i.to_le_bytes()),
            }
        }
        Kind::Uint32 | Kind::Fixed32 => {
            let i = u32::try_from(json_int(v).ok_or_else(bad)?).map_err(|_| bad())?;
            match fd.kind {
                Kind::Uint32 => put_varint(out, u64::from(i)),
                _ => out.extend(i.to_le_bytes()),
            }
        }
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => {
            let i = i64::try_from(json_int(v).ok_or_else(bad)?).map_err(|_| bad())?;
            match fd.kind {
                Kind::Int64 => put_varint(out, i as u64),
                Kind::Sint64 => put_varint(out, zigzag(i)),
                _ => out.extend(i.to_le_bytes()),
            }
        }
        Kind::Uint64 | Kind::Fixed64 => {
            let i = u64::try_from(json_int(v).ok_or_else(bad)?).map_err(|_| bad())?;
            match fd.kind {
                Kind::Uint64 => put_varint(out, i),
                _ => out.extend(i.to_le_bytes()),
            }
        }
        Kind::Float => out.extend((json_float(v).ok_or_else(bad)? as f32).to_le_bytes()),
        Kind::Double => out.extend(json_float(v).ok_or_else(bad)?.to_le_bytes()),
        Kind::Message(_) => return Err(bad()),
    }
    Ok(())
}

// ---------------------------------------------------------------- trickle

/// pion's ICECandidateInit: the JSON in `TrickleRequest.candidateInit`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CandidateInit {
    pub candidate: String,
    pub sdp_mid: Option<String>,
    pub sdp_mline_index: Option<u16>,
    pub username_fragment: Option<String>,
}

impl CandidateInit {
    /// ICECandidate.ToJSON(): `candidate:` plus the candidate's attribute
    /// line, its mid and m-line index, and no username fragment.
    pub fn local(candidate_line: &str, sdp_mid: &str, sdp_mline_index: u16) -> CandidateInit {
        CandidateInit {
            candidate: format!("candidate:{candidate_line}"),
            sdp_mid: Some(sdp_mid.to_string()),
            sdp_mline_index: Some(sdp_mline_index),
            username_fragment: None,
        }
    }

    /// json.Marshal: the fields in struct order, nil pointers as null.
    pub fn to_json(&self) -> String {
        let opt = |s: &Option<String>| match s {
            Some(s) => crate::goresp::json_string(s),
            None => "null".to_string(),
        };
        format!(
            "{{\"candidate\":{},\"sdpMid\":{},\"sdpMLineIndex\":{},\"usernameFragment\":{}}}",
            crate::goresp::json_string(&self.candidate),
            opt(&self.sdp_mid),
            self.sdp_mline_index
                .map_or_else(|| "null".to_string(), |i| i.to_string()),
            opt(&self.username_fragment)
        )
    }

    /// json.Unmarshal into an ICECandidateInit (FromProtoTrickle). Any
    /// error, a type error included, drops the candidate in Go ("could not
    /// unmarshal ICE candidate"), so only Ok matters.
    pub fn parse(json: &str) -> Result<CandidateInit, String> {
        let v = gojson::parse_document(json.as_bytes())
            .ok_or_else(|| "invalid character in ICE candidate JSON".to_string())?;
        let mut out = CandidateInit::default();
        let members = match v {
            Value::Null => return Ok(out),
            Value::Object(m) => m,
            _ => return Err("json: cannot unmarshal into ICECandidateInit".to_string()),
        };
        let names = ["candidate", "sdpMid", "sdpMLineIndex", "usernameFragment"];
        let mut type_error = false;
        for (key, val) in members {
            let Some(i) = gojson::field_index(&names, &key) else {
                continue;
            };
            match (i, val) {
                (0, Value::Str(s)) => out.candidate = s,
                (0, Value::Null) => {}
                (1, Value::Str(s)) => out.sdp_mid = Some(s),
                (1, Value::Null) => out.sdp_mid = None,
                (3, Value::Str(s)) => out.username_fragment = Some(s),
                (3, Value::Null) => out.username_fragment = None,
                (2, Value::Null) => out.sdp_mline_index = None,
                (2, Value::Num(n)) => match n.parse::<u16>() {
                    Ok(x) if n.bytes().all(|c| c.is_ascii_digit()) => out.sdp_mline_index = Some(x),
                    _ => type_error = true,
                },
                _ => type_error = true,
            }
        }
        if type_error {
            return Err("json: cannot unmarshal into ICECandidateInit".to_string());
        }
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    //! Reading tests/lk_signal_go_vectors.txt (tools/lk-signal-vectors.go).

    pub const VECTORS: &str = include_str!("../../../tests/lk_signal_go_vectors.txt");

    /// A hex field ("" is written as "."), with its trailing '.' dropped.
    pub fn unhex(s: &str) -> Vec<u8> {
        let s = s.trim_end_matches('.');
        (0..s.len() / 2)
            .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).expect("hex"))
            .collect()
    }

    pub fn text(s: &str) -> String {
        String::from_utf8(unhex(s)).expect("utf8")
    }

    /// The tab-separated fields of every line with this tag.
    pub fn lines(tag: &str) -> Vec<Vec<&'static str>> {
        VECTORS
            .lines()
            .map(|l| l.split('\t').collect::<Vec<_>>())
            .filter(|f| f[0] == tag)
            .collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::tests_support::{lines, text, unhex};
    use super::*;

    /// A text frame nested as deep as encoding/json allows is refused by its
    /// unknown field, and one deeper by its syntax, on a small stack.
    #[test]
    fn deep_text_frames_are_refused() {
        let run = |n: usize| {
            crate::gojson::tests::on_small_stack(move || {
                let t = format!("{{\"zz\":{}{}}}", "[".repeat(n), "]".repeat(n));
                from_json(t.as_bytes()).err()
            })
            .unwrap()
        };
        assert_eq!(run(9_999), "proto: (line 1:2): unknown field \"zz\"");
        assert_eq!(run(10_000), "proto: syntax error");
    }

    /// `validate`, `canonical` and `json_message` call themselves for a known
    /// message field, so the schema bounds them and not the frame: no message
    /// is inside itself, and the longest chain is short.
    #[test]
    fn the_schema_bounds_the_recursion() {
        fn levels(msg: usize, above: &mut Vec<usize>) -> usize {
            assert!(
                !above.contains(&msg),
                "{} is inside itself",
                MESSAGES[msg].name
            );
            above.push(msg);
            let below = MESSAGES[msg]
                .fields
                .iter()
                .map(|f| match f.kind {
                    Kind::Message(m) => levels(m, above),
                    _ => 0,
                })
                .max()
                .unwrap_or(0);
            above.pop();
            below + 1
        }
        let longest = (0..MESSAGES.len())
            .map(|m| levels(m, &mut Vec::new()))
            .max();
        assert!(longest.is_some_and(|n| n <= 8), "{longest:?}");
    }

    fn req(name: &str) -> Vec<u8> {
        let l = lines("req");
        unhex(l.iter().find(|f| f[1] == name).expect(name)[2])
    }

    const OFFER: &str = "v=0\r\no=- 123 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=sctp-port:5000\r\n";
    const ANSWER: &str = "v=0\r\no=- 456 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=rtpmap:111 opus/48000/2\r\n";

    fn sd(kind: &str, sdp: &str) -> SessionDescription {
        SessionDescription {
            kind: kind.to_string(),
            sdp: sdp.to_string(),
            id: 0,
        }
    }

    fn cand(name: &str) -> String {
        text(lines("cand").iter().find(|f| f[1] == name).expect(name)[2])
    }

    /// The TrackInfo of the vectors' trackInfo(), as Go marshals it.
    fn track_info() -> TrackInfo {
        let resp = lines("resp");
        let b = unhex(resp.iter().find(|f| f[1] == "track-published").unwrap()[2]);
        match decode_response(&b).unwrap() {
            Response::TrackPublished(_, Some(t)) => t,
            _ => panic!("track-published"),
        }
    }

    /// U3: every SignalRequest the engine sends, byte-equal to Go's
    /// proto.Marshal (tools/lk-signal-vectors.go requests()).
    #[test]
    fn requests_equal_go_marshal() {
        assert_eq!(offer(&sd("offer", OFFER)), req("offer"));
        assert_eq!(answer(&sd("answer", ANSWER)), req("answer"));
        assert_eq!(
            trickle(&TrickleRequest {
                candidate_init: cand("host"),
                target: PUBLISHER,
                final_: false
            }),
            req("trickle-publisher")
        );
        assert_eq!(
            trickle(&TrickleRequest {
                candidate_init: cand("srflx"),
                target: SUBSCRIBER,
                final_: false
            }),
            req("trickle-subscriber")
        );
        assert_eq!(
            add_track(&AddTrackRequest::music("TR_AMkqhUTrVQ8a")),
            req("add-track")
        );
        assert_eq!(mute("TR_AMkqhUTrVQ8a", false), req("mute-false"));
        assert_eq!(mute("TR_AMkqhUTrVQ8a", true), req("mute-true"));
        assert_eq!(leave(CLIENT_INITIATED), req("leave-client-initiated"));
        assert_eq!(leave(UNKNOWN_REASON), req("leave-unknown-reason"));
        assert_eq!(leave(UNKNOWN_REASON), [0x42, 0x00]);
        let full = SyncState {
            answer: Some(sd("answer", ANSWER)),
            subscription: Some(UpdateSubscription {
                track_sids: vec!["TR_human1".into(), "TR_human2".into()],
                subscribe: false,
            }),
            publish_tracks: vec![("TR_AMkqhUTrVQ8a".into(), Some(track_info()))],
            data_channels: vec![
                DataChannelInfo {
                    label: "_reliable".into(),
                    id: 1,
                    target: PUBLISHER,
                },
                DataChannelInfo {
                    label: "_lossy".into(),
                    id: 0,
                    target: PUBLISHER,
                },
                DataChannelInfo {
                    label: "_reliable".into(),
                    id: 2,
                    target: SUBSCRIBER,
                },
            ],
            offer: Some(sd("offer", OFFER)),
            track_sids_disabled: vec!["TR_off".into()],
        };
        assert_eq!(sync_state(&full).unwrap(), req("sync-state"));
        let empty = SyncState {
            answer: Some(sd("answer", ANSWER)),
            subscription: Some(UpdateSubscription::default()),
            offer: Some(sd("offer", OFFER)),
            ..SyncState::default()
        };
        assert_eq!(sync_state(&empty).unwrap(), req("sync-state-empty"));
    }

    /// A TrackInfo carrying fields this protocol version does not know is
    /// echoed in a SyncState as Go re-marshals it: unknown fields last.
    #[test]
    fn sync_state_echoes_unknown_track_fields_like_go() {
        let all = lines("tinfo");
        assert_eq!(all.len(), 2);
        // The second has an unknown group, written back as it was read.
        for l in &all[1..] {
            let s = SyncState {
                answer: Some(sd("answer", ANSWER)),
                subscription: Some(UpdateSubscription::default()),
                publish_tracks: vec![(
                    "TR_AMkqhUTrVQ8a".into(),
                    Some(TrackInfo::parse(unhex(l[1]))),
                )],
                ..SyncState::default()
            };
            assert_eq!(hexs(&sync_state(&s).unwrap()), hexs(&unhex(l[2])));
        }
        let l = &all[0];
        let raw = unhex(l[1]);
        let s = SyncState {
            answer: Some(sd("answer", ANSWER)),
            subscription: Some(UpdateSubscription::default()),
            publish_tracks: vec![(
                "TR_AMkqhUTrVQ8a".into(),
                Some(TrackInfo::parse(raw.clone())),
            )],
            ..SyncState::default()
        };
        assert_eq!(sync_state(&s).unwrap(), unhex(l[2]));
        // A sorted re-encode (Fields::encode) would put them in between.
        assert_ne!(Fields::decode(&raw).unwrap().encode(), raw);
    }

    fn bool_s(b: bool) -> &'static str {
        if b { "true" } else { "false" }
    }

    fn room_sum(r: &Option<Room>) -> String {
        match r {
            None => "room none".into(),
            Some(r) => format!(
                "room sid={} name={} metadata={} active_recording={} num_participants={}",
                r.sid,
                r.name,
                r.metadata,
                bool_s(r.active_recording),
                r.num_participants
            ),
        }
    }

    fn track_sum(t: &TrackInfo) -> String {
        format!(
            "track sid={} type={} name={} muted={} source={} mime={} mid={} stereo={} disable_dtx={} encryption={} stream={}",
            t.sid,
            t.kind,
            t.name,
            bool_s(t.muted),
            t.source,
            t.mime_type,
            t.mid,
            bool_s(t.stereo),
            bool_s(t.disable_dtx),
            t.encryption,
            t.stream
        )
    }

    fn part_sum(tag: &str, p: &Option<ParticipantInfo>) -> Vec<String> {
        let Some(p) = p else {
            return vec![format!("{tag} none")];
        };
        let attrs: Vec<String> = p
            .attributes
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let mut out = vec![format!(
            "{tag} sid={} identity={} name={} state={} metadata={} kind={} is_publisher={} attributes={} tracks={}",
            p.sid,
            p.identity,
            p.name,
            p.state,
            p.metadata,
            p.kind,
            bool_s(p.is_publisher),
            attrs.join(","),
            p.tracks.len()
        )];
        for t in &p.tracks {
            out.push(format!("  {}", track_sum(t)));
        }
        out
    }

    fn ice_sum(s: &[IceServer]) -> Vec<String> {
        let mut out = vec![format!("ice_servers={}", s.len())];
        for i in s {
            out.push(format!(
                "  ice urls={} username={} credential={}",
                i.urls.join(","),
                i.username,
                i.credential
            ));
        }
        out
    }

    fn cc_sum(c: &Option<ClientConfiguration>) -> String {
        match c {
            None => "client_configuration none".into(),
            Some(c) => format!(
                "client_configuration force_relay={} resume_connection={}",
                c.force_relay, c.resume_connection
            ),
        }
    }

    fn si_sum(s: &Option<ServerInfo>) -> String {
        match s {
            None => "server_info none".into(),
            Some(s) => format!(
                "server_info edition={} version={} protocol={} region={} node_id={}",
                s.edition, s.version, s.protocol, s.region, s.node_id
            ),
        }
    }

    fn hexs(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// The summary tools/lk-signal-vectors.go prints with Go's getters.
    pub(crate) fn summary(r: &Response) -> String {
        let mut out: Vec<String> = Vec::new();
        match r {
            Response::Join(j) => {
                out.push("join".into());
                out.push(room_sum(&j.room));
                out.extend(part_sum("participant", &j.participant));
                out.push(format!("other_participants={}", j.other_participants.len()));
                for o in &j.other_participants {
                    out.extend(part_sum("other", &Some(o.clone())));
                }
                out.extend(ice_sum(&j.ice_servers));
                out.push(format!(
                    "subscriber_primary={}",
                    bool_s(j.subscriber_primary)
                ));
                out.push(cc_sum(&j.client_configuration));
                out.push(si_sum(&j.server_info));
                out.push(format!("sif_trailer={}", hexs(&j.sif_trailer)));
                out.push(format!("fast_publish={}", bool_s(j.fast_publish)));
                out.push(format!(
                    "ping_timeout={} ping_interval={}",
                    j.ping_timeout, j.ping_interval
                ));
                out.push(format!("alternative_url={}", j.alternative_url));
            }
            Response::Answer(s) | Response::Offer(s) => {
                let tag = if matches!(r, Response::Answer(_)) {
                    "answer"
                } else {
                    "offer"
                };
                out.push(format!(
                    "{tag} type={} id={} sdp={}",
                    s.kind,
                    s.id,
                    hexs(s.sdp.as_bytes())
                ));
            }
            Response::Trickle(t) => out.push(format!(
                "trickle target={} final={} candidate_init={}",
                t.target,
                bool_s(t.final_),
                t.candidate_init
            )),
            Response::Update(ps) => {
                out.push(format!("update participants={}", ps.len()));
                for p in ps {
                    out.extend(part_sum("participant", &Some(p.clone())));
                }
            }
            Response::TrackPublished(cid, t) => {
                out.push(format!("track_published cid={cid}"));
                out.push(t.as_ref().map_or_else(|| "track none".into(), track_sum));
            }
            Response::TrackUnpublished(sid) => {
                out.push(format!("track_unpublished track_sid={sid}"))
            }
            Response::Leave(l) => {
                out.push(format!(
                    "leave can_reconnect={} reason={} reason_name={} action={}",
                    bool_s(l.can_reconnect),
                    l.reason,
                    l.reason_name(),
                    l.action
                ));
                match &l.regions {
                    None => out.push("regions none".into()),
                    Some(rs) => {
                        out.push(format!("regions={}", rs.len()));
                        for g in rs {
                            out.push(format!("  region {} {} {}", g.region, g.url, g.distance));
                        }
                    }
                }
            }
            Response::Mute(sid, m) => out.push(format!("mute sid={sid} muted={}", bool_s(*m))),
            Response::SpeakersChanged(s) => {
                out.push(format!("speakers_changed speakers={}", s.len()))
            }
            Response::RoomUpdate(room) => {
                out.push("room_update".into());
                out.push(room_sum(room));
            }
            Response::ConnectionQuality(u) => {
                out.push(format!("connection_quality updates={}", u.len()))
            }
            Response::RefreshToken(t) => out.push(format!("refresh_token {t}")),
            Response::Reconnect(rc) => {
                out.push("reconnect".into());
                out.extend(ice_sum(&rc.ice_servers));
                out.push(cc_sum(&rc.client_configuration));
            }
            Response::TrackSubscribed(sid) => out.push(format!("track_subscribed track_sid={sid}")),
            Response::RoomMoved(m) => {
                out.push(format!("room_moved token={}", m.token));
                out.push(room_sum(&m.room));
                out.extend(part_sum("participant", &m.participant));
                out.push(format!("other_participants={}", m.other_participants.len()));
            }
            Response::Other(n, _) => out.push(format!("other {n}")),
            Response::None => out.push("none".into()),
        }
        out.join("\n")
    }

    fn sum_of(name: &str) -> String {
        text(lines("sum").iter().find(|f| f[1] == name).expect(name)[2])
    }

    /// U3: Go-marshalled SignalResponses decode to the values Go's getters
    /// give (summary()), including the decoder corner cases.
    #[test]
    fn responses_decode_like_go() {
        let resp = lines("resp");
        assert!(resp.len() >= 20);
        for f in &resp {
            let r = decode_response(&unhex(f[2])).unwrap_or_else(|e| panic!("{}: {e}", f[1]));
            assert_eq!(summary(&r), sum_of(f[1]), "{}", f[1]);
        }
        for f in lines("resp-raw") {
            let r = decode_response(&unhex(f[2])).unwrap_or_else(|e| panic!("{}: {e}", f[1]));
            assert_eq!(summary(&r), sum_of(f[1]), "{}", f[1]);
        }
        for f in lines("resp-bad") {
            let err = decode_response(&unhex(f[2])).expect_err(f[1]);
            // protobuf-go writes "proto:" then U+0020 or U+00A0, picked per
            // binary (internal/detrand); Rust writes the plain space.
            assert_eq!(err, text(f[3]).replace('\u{a0}', " "), "{}", f[1]);
        }
    }

    /// U3: the same responses as protojson text (JSON names and enum names,
    /// then proto names and enum numbers) give the bytes Go marshals, so
    /// they decode to the same values.
    #[test]
    fn protojson_text_gives_go_bytes() {
        for f in lines("resp") {
            let want = unhex(f[2]);
            for j in [f[3], f[4]] {
                let json = unhex(j);
                let got = json_to_proto(&json).unwrap_or_else(|e| {
                    panic!("{}: {e}: {}", f[1], String::from_utf8_lossy(&json))
                });
                assert_eq!(
                    hexs(&got),
                    hexs(&want),
                    "{}: {}",
                    f[1],
                    String::from_utf8_lossy(&json)
                );
                let r = from_json(&json).unwrap();
                assert_eq!(summary(&r), sum_of(f[1]), "{}", f[1]);
            }
        }
    }

    /// protojson.Unmarshal of texts Go refuses or reads (tools/
    /// lk-signal-vectors.go jsonOut): unknown names at any depth, a second
    /// oneof member, positions on later lines, and members the bot does
    /// not use (pong, pongResp, subscribedQualityUpdate, a uint32-keyed
    /// map).
    #[test]
    fn protojson_errors_like_go() {
        let all = lines("json");
        assert_eq!(all.len(), 10);
        for f in all {
            let (json, err, sum) = (unhex(f[2]), text(f[3]), text(f[4]));
            match from_json(&json) {
                Ok(r) => {
                    assert!(err.is_empty(), "{}: Go says {err}", f[1]);
                    assert_eq!(summary(&r), sum, "{}", f[1]);
                }
                Err(e) => assert_eq!(e, err.replace('\u{a0}', " "), "{}", f[1]),
            }
        }
    }

    /// The wire scanner follows protowire: the 10th byte of a varint is 0
    /// or 1, field number 0 and an end group alone are errors, groups nest
    /// and must close with their own number.
    #[test]
    fn wire_rules_like_protowire() {
        let mut i = 0;
        let ten = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01];
        assert_eq!(get_varint(&ten, &mut i), Some(u64::MAX));
        let mut i = 0;
        let bad = [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02];
        assert_eq!(get_varint(&bad, &mut i), None);
        assert!(parse_wire(&[0x00, 0x00]).is_err());
        assert!(parse_wire(&[0x0c]).is_err());
        // group 9 { group 10 { } } then field 1
        let f = parse_wire(&[0x4b, 0x53, 0x54, 0x4c, 0x08, 0x01]).unwrap();
        assert_eq!(f.0.len(), 2);
        assert_eq!(f.0[0].bytes, [0x53, 0x54, 0x4c]);
        assert!(parse_wire(&[0x4b, 0x54]).is_err());
    }

    /// The schema generated from Go's descriptors matches the field numbers
    /// plan-v2 §6.1 lists, which the hand-written encoders use.
    #[test]
    fn schema_agrees_with_plan_numbers() {
        let num = |m: &str, f: &str| {
            MESSAGES[msg_index(m)]
                .fields
                .iter()
                .find(|x| x.proto == f)
                .map(|x| x.number)
                .unwrap_or_else(|| panic!("{m}.{f}"))
        };
        assert_eq!(num("livekit.JoinResponse", "fast_publish"), 15);
        assert_eq!(num("livekit.JoinResponse", "sif_trailer"), 13);
        assert_eq!(num("livekit.SignalResponse", "refresh_token"), 16);
        assert_eq!(num("livekit.SignalResponse", "room_moved"), 24);
        assert_eq!(num("livekit.ClientConfiguration", "force_relay"), 5);
        assert_eq!(num("livekit.LeaveRequest", "regions"), 4);
        assert_eq!(enum_name("livekit.DisconnectReason", 1), "CLIENT_INITIATED");
        assert_eq!(enum_name("livekit.DisconnectReason", 999), "999");
        assert_eq!(enum_name("livekit.ClientConfigSetting", 2), "ENABLED");
    }

    /// §6.2: the candidate JSON equals json.Marshal(ICECandidate.ToJSON())
    /// for the candidate lines pion writes.
    #[test]
    fn candidate_json_equals_pion() {
        let cases = [
            (
                "host",
                "1694563226 1 udp 2130706431 192.168.1.5 50000 typ host",
                "0",
                0,
            ),
            (
                "srflx",
                "3352137624 1 udp 1694498815 203.0.113.7 61000 typ srflx raddr 192.168.1.5 rport 50000",
                "1",
                1,
            ),
            (
                "relay",
                "2112380345 1 udp 16777215 198.51.100.9 3478 typ relay raddr 203.0.113.7 rport 61000",
                "0",
                0,
            ),
            (
                "tcp-active",
                "4108230345 1 tcp 1015022079 192.168.1.5 9 typ host tcptype active",
                "0",
                0,
            ),
        ];
        for (name, line, mid, idx) in cases {
            assert_eq!(
                CandidateInit::local(line, mid, idx).to_json(),
                cand(name),
                "{name}"
            );
        }
    }

    /// §6.2: json.Unmarshal into ICECandidateInit, Go's results for each
    /// input (case-insensitive keys, null, type errors, syntax errors).
    #[test]
    fn candidate_parse_like_go() {
        let opt = |s: &str| (s != "-").then(|| text(s));
        for f in lines("cparse") {
            let input = text(f[1]);
            let got = CandidateInit::parse(&input);
            if f[2] == "err" {
                assert!(got.is_err(), "{input}");
                continue;
            }
            let got = got.unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(got.candidate, text(f[3]), "{input}");
            assert_eq!(got.sdp_mid, opt(f[4]), "{input}");
            assert_eq!(
                got.sdp_mline_index.map(|i| i.to_string()),
                opt(f[5]),
                "{input}"
            );
            assert_eq!(got.username_fragment, opt(f[6]), "{input}");
        }
    }
}

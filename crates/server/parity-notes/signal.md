# Music bot LiveKit signalling (plan-v2 step 6: §5, §6)

Branch `server/w13-lk-signal`, with the review fixes from
`server/w13-lk-signal-fix`. Module `crates/server/src/music/lk/`. It is
declared in `music/mod.rs` as `#[allow(dead_code)] mod lk;`. Nothing calls
it until the engine step wires it in, and the `allow` stays until then.

Go references: server-sdk-go v2.19.0 (`signalling/`, `engine.go`),
gorilla/websocket v1.5.4-0.20250319132907-e064f32e3674, livekit/protocol
v1.53.2, pion/webrtc v4.2.26, protobuf-go v1.36.12, golang.org/x/net
v0.64.0 (`proxy`, `internal/socks`), Go 1.27.5 (`net/url`, `net/netip`,
`net/http`, `crypto/tls`).

## What is implemented

**`url.rs`** (§5.1). It covers:
- `ConnectQueryParams` with its doubled `&`, as in
  `version=2.19.0&protocol=17&&auto_subscribe=1[&reconnect=1[&sid=..]]&sdk=go&os=<GOOS>`.
  macOS maps to `darwin`.
- `ToWebsocketURL` and `ToHttpURL`, which swap the first prefix and are
  case-sensitive.
- `buildURL`: url.Parse, then the redacted "has no host" error, then
  `URL.JoinPath` (a port of `path.Clean`/`path.Join`, with `setPath`'s
  RawPath rule taken from gourl), then RawQuery is replaced.
- `parse_url`: url.Parse with Go's own error text. gourl only says no, so
  the reason is worked out along net/url's error path: control characters,
  `missing protocol scheme`, `first path segment in URL cannot contain
  colon`, `net/url: invalid userinfo`, `invalid IP-literal`, `missing ']'
  in host`, `invalid port ":x" after host` (strict colons for http/https,
  the last colon otherwise), `invalid URL escape "%zz"` (host mode refuses
  escapes of ASCII other than `%25`; zone mode refuses escaped characters
  a host may not hold), `invalid character " " in host name`, and `invalid
  host: ParseAddr("..."): <netip message> (at "...")` with every netip
  message. A fragment fault quotes the whole URL. `build`, gorilla's URL
  check in ws.rs and validate.rs all use it.
- `join_url`, `resume_url(sid)` and `validate_url(prefix)`. Each returns
  "URL was not provided" for an empty prefix. The validate URL never has
  `reconnect=1` or `sid`: after a failed resume the engine validates with
  `getConnectParams()`, whose Reconnect is false (engine.go:969-975; the only
  `Reconnect = true` is Reconnect's own copy, signaltransport_websocket.go:118).
  It is the request's URL, so an empty port is dropped
  (`http.NewRequestWithContext`'s `removeEmptyPort`).

**`ws.rs`** (§5.2, §5.3) does what gorilla's `DefaultDialer` and `Conn` do.

The dial:
- Checks the URL (url.Parse's text, then ws/wss only and no user info,
  else "malformed ws or wss URL").
- Uses a handshake deadline of min(the caller's deadline, now + 45 s).
- Finds the proxy with `http.ProxyFromEnvironment` through gohttp's
  `proxy::Config` (HTTPS_PROXY/HTTP_PROXY/NO_PROXY, the CGI rule). The
  `Proxies` enum is `Environment`, `Fixed(Config)` (tests), `Url(Url)`
  (`http.ProxyURL`, tests) or `None`.
- `proxy_addr`: http and https proxies are dialed at hostPortNoPort (80 or
  443 by scheme); socks5 and socks5h at `JoinHostPort(Hostname(), Port())`
  with 1080 when there is no port (x/net proxy/proxy.go:93-98). Another
  scheme gives `proxy: unknown scheme: x`.
- HTTP CONNECT is written byte for byte as gorilla writes it. A non-200
  answer gives the reason phrase as the error. Bytes after the 200 head are
  dropped, as gorilla does. An https proxy is reached over TLS first.
- SOCKS5 is x/net v0.64.0's `internal/socks` client with proxy.SOCKS5's
  `UsernamePassword`:
  - methods `05 01 00` without user info in the proxy URL, `05 02 00 02`
    with it (even an empty user name);
  - the server's method is checked for version (`unexpected protocol
    version N`) and 0xff (`no acceptable authentication methods`), and is
    authenticated only when the URL has user info: 0 needs nothing; 2 sends
    `01 len user len password` (an empty user or a field over 255 bytes is
    `invalid username/password`) and checks the reply (`invalid
    username/password version`, `username/password authentication failed`);
    anything else is `unsupported authentication method N`;
  - the target goes as IPv4 (IPv4-mapped IPv6 included), IPv6 or a name
    (`FQDN too long` past 255);
  - the reply is checked for version, status (`unknown error <Reply.String>`,
    `unknown code: N` for codes without a name), reserved byte (`non-zero
    reserved field`) and address type (`unknown address type N`), and its
    address is read and dropped;
  - reads are io.ReadFull (`EOF`, `unexpected EOF`), writes and reads that
    fail carry `write/read tcp L->R:`;
  - every failure, including the dial to the proxy, is wrapped in x/net's
    OpError: `socks connect tcp <proxy>-><target>: <err>`, both addresses
    in `Addr.String` form (`socks connect tcp: <err>` when an address does
    not split).
- TLS to the server uses rustls with ring and the system roots, with no ALPN
  and the host as the server name.
- The upgrade request has Go's line order: Host, User-Agent, then
  Authorization, Connection, Sec-WebSocket-Key, Sec-WebSocket-Version and
  Upgrade, sorted. Header values are written as Request.Write writes them:
  CR and LF become spaces, then the value is trimmed (an empty token gives
  `Authorization: Bearer`).
- The 101 checks use token lists and are case-insensitive. Any failure gives
  "websocket: bad handshake", with the status and up to 1024 body bytes kept
  for the log.
- Bytes that arrive with the 101 are kept for the first frame.

Reading:
- A data frame's payload is read as it arrives, at most 64 KiB at a time.
  Nothing is allocated from the length a frame claims, so a frame that
  claims 2^40 bytes and brings three ends in the 1006 EOF below.
- A 64-bit length with the top bit set, and a message whose frame lengths
  add up past int64, give "websocket: read limit exceeded" (gorilla's
  setReadRemaining and readLength checks). There is no other read limit.
- A ping is answered with a pong that echoes the payload. A close is
  answered with its code only, and with an empty payload for a close that
  carries no status.
- Protocol errors are answered with a 1002 close carrying gorilla's text and
  return `websocket: <text>`. They cover RSVn, bad opcode, bad MASK, control
  frames longer than 125 bytes or without FIN, data before FIN, continuation
  after FIN, bad close code, and invalid UTF-8 in a close.
- The end of the connection gives `websocket: close 1006 (abnormal closure):
  unexpected EOF`. Over TLS that includes a TCP close without close_notify
  (rustls's UnexpectedEof; Go's crypto/tls returns io.EOF there).
- Text frames are not checked for UTF-8. Read errors are sticky.
  `ReadError::ignored()` is `isIgnoredWebsocketError`.

Writing:
- Client frames are masked with a random key. A message goes out in frames
  of at most 4096 payload bytes: the first frame has the opcode and the rest
  are continuations.
- A message's frames go out together: `Writer` holds a message lock for the
  whole message, which is what the SDK's `SendMessage` does with `s.lock`
  around `WriteMessage` (signaltransport_websocket.go:164-166). Each frame
  is written under the per-frame lock, so a pong or close (WriteControl)
  can go out between two frames of a message, as in gorilla.
- Write errors follow gorilla's `writeErr`: the first error is sticky
  (`write tcp L->R: ...`); after a close frame went out every write is
  "websocket: close sent"; after `Conn.Close` every write is `set tcp
  <local>: use of closed network connection` (gorilla fails at
  SetWriteDeadline).

`Writer::close` is `Conn.Close`. It sends no close frame. Over TLS it sends
close_notify and then shuts the connection down, and the reader stops with
"use of closed network connection".

`decode(op, payload)` is `readResponse`: binary is protobuf and text is
protojson.

**`validate.rs`** (§5.4) is `RTCEngine.validate` through `crate::gohttp`. It
covers:
- `validate_blocking(client, url, token, ctx)` and `validate(url, token)`.
  They take no reconnect or sid (see url.rs).
- A DefaultTransport-shaped client: environment proxy, 30 s dial timeout and
  keep-alive, 10 s TLS handshake timeout, system roots, no client timeout.
- The attempt's 3 s context (`cValidateTimeout`), run under `spawn_blocking`.
- An Authorization value with a control byte other than tab is refused before
  dialing, as Transport.roundTrip does: `Get "<url>": net/http: invalid
  header field value for "Authorization"`.
- The results by status:
  - 200: Ok.
  - 401: `unauthorized: <body>`.
  - 503: `unavailable: <body>`.
  - 404: `not found`.
  - Anything else: the body alone.
  - A failed body read drops the body.
- Transport failures give the url.Error text, plus the errors.Is
  DeadlineExceeded/Canceled flags.
- The engine's texts around validate: `connection_plan(url)` is
  getConnectionPlan's "original url not set" for an empty URL
  (connection_manager.go:401, before any attempt), and `attempt_error`
  turns a passing validate into ErrCannotConnectSignal, "could not establish
  signal connection" (engine.go:983).

**`proto.rs`** (§6.1–6.3) covers the following.

Request encoders, each byte-equal to `proto.Marshal`:
- offer/answer (`SessionDescription`), trickle, add_track
  (`AddTrackRequest::music`), mute, leave (reason only;
  `Leave{UNKNOWN_REASON}` is `42 00`), and sync_state.
- The TrackInfo inside sync_state is echoed as Go re-marshals a parsed
  message: known fields in number order, then unknown fields in arrival
  order, a group written back whole. This is `canonical()`, driven by the
  generated schema.

The wire scanner (`next_field`, `parse_wire`) follows protowire and
proto.Unmarshal:
- field numbers 1 to 2^29-1 (0 and larger numbers are errors);
- a varint is at most 10 bytes and the 10th must be 0 or 1;
- a group is consumed to the end tag of its own number, nested groups
  included, and kept whole as an unknown field; a lone end group, wire types
  6 and 7, and a mismatched end tag are errors;
- every decode path uses it: the member, merged messages, repeated messages
  (participants, ICE servers, attributes, regions, speakers, qualities),
  TrackInfo.

`decode_response`, which is `proto.Unmarshal` into SignalResponse:
- Validation runs in one pass in wire order, so the first fault is the one
  Go reports: the wire format of every field, and at every depth of the
  known fields their contents (UTF-8 of strings, packed scalars, nested
  messages where they stand).
- Every member of the oneof is in the schema with its kind. A member with
  another wire type is an unknown field (so field 14,
  SubscribedQualityUpdate, is a message and a varint 14 is skipped). Field 7
  is not a member.
- A message member seen again is merged; a string or scalar member replaces
  it, and so does a different member (the last member wins).
- Typed variants exist for the members the engine handles: join, answer,
  offer, trickle, update, track_published, leave (with `reason_name()` =
  `DisconnectReason.String()`), mute, speakers, room_update, quality,
  refresh_token, track_unpublished, reconnect, track_subscribed and
  room_moved. `Other(n, bytes)` holds any other member, and `None` means no
  member.

protojson text frames (`from_json`/`json_to_proto`) cover the whole
SignalResponse schema:
- JSON names or proto names, enum names or numbers, 64-bit integers as
  strings, base64 bytes (std/url, padded or not, as protojson picks), maps
  (uint32 keys included), NaN/Infinity, and null leaves a field unset.
- As protojson: an unknown name is an error (`unknown field "x"`), a field
  given twice is an error (`duplicate field`), and a second member of a
  oneof is an error (`error parsing "join", oneof
  livekit.SignalResponse.message is already set`). These texts carry
  protojson's position, `proto: (line L:C): ...`: the line, and the column
  in runes, of the key token, quoted as written.
- The JSON is encoded to the bytes Go would marshal, then decoded as binary.

The trickle JSON (§6.2):
- `CandidateInit::local(..).to_json()` equals
  `json.Marshal(ICECandidate.ToJSON())`.
- `CandidateInit::parse` follows `json.Unmarshal` into `ICECandidateInit`:
  case-insensitive keys, the last duplicate wins, null leaves the field nil,
  type errors and trailing data fail.

**`proto_schema.rs`** is generated from Go's descriptors by
`tools/lk-signal-vectors.go schema`. It holds the protojson names, numbers,
kinds, oneof flags and oneof names of every SignalResponse member and of
every message reachable from them, and their enums.

### Functions added to `crate::voice::livekit::Fields`

These are in an extra `impl Fields` block in `music/lk/proto.rs`, so
`voice/livekit.rs` is not edited:
- `set_varint(number, v)`
- `push_str(number, s)`
- `push_message_bytes(number, bytes)`
- `all_bytes(number)`
- `merged(number)`: the occurrences of a message field concatenated and
  read with protowire's rules (`parse_wire`), so a group inside is skipped,
  not a failure.
- `messages_go(number)`: every element of a repeated message field, read
  with protowire's rules (`Fields::messages` refuses groups).
- `bytes_of(number)`
- `flag(number)`

## Tests and the Go code their vectors come from

The vectors are in `crates/server/tests/lk_signal_go_vectors.txt`. They are
made by `crates/server/tools/lk-signal-vectors.go` (`//go:build ignore`),
which runs from the module cache only. Run it from `server/` with
`GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-signal-vectors.go > ../crates/server/tests/lk_signal_go_vectors.txt`.
The program masks ports, GOOS, the Sec-WebSocket-Key and connection
addresses.

A rerun does not reproduce the file byte for byte. These fields vary
between runs and machines, and the tests handle each one:
- The `silent-deadline` ws-result contains the client's ephemeral local
  port. The test masks it on both sides.
- The `refused` val line and the `proxy-closed` socks line have the OS's
  localized `connectex:` text. The tests compare the text before it.
- The space after `proto:` is U+00A0 or U+0020, and protojson's output
  spacing changes, depending on detrand (per binary). The tests map U+00A0
  to a space and parse the JSON.

| Test | What it proves | Go source of the vectors |
|---|---|---|
| `proto::requests_equal_go_marshal` | Every request the engine sends is byte-equal to Go. | `proto.Marshal` of `SignalRequest`s built with `protosignalling.ToProtoSessionDescription`/`ToProtoTrickle`, and the AddTrack/SyncState of `localparticipant.go`/`room.go` |
| `proto::sync_state_echoes_unknown_track_fields_like_go` | A TrackInfo with unknown fields, and one with an unknown group, is echoed as Go re-marshals it. | `proto.Unmarshal` then `proto.Marshal` of a SyncState (`tinfo`, 2 lines) |
| `proto::responses_decode_like_go` | 38 responses (every member the bot meets, plus stream-state, subscribed-quality, subscription-permission, subscription-response, request-response, media-sections, audio-codec, data-track and data-blob members), 17 raw corner cases (field 14 as a varint, field 7, a 10-byte negative pong, groups inside messages and at the top, last oneof wins, merge or replace) and 20 failures (number 0, lone end group, wire 6/7, mismatched groups, 10-byte varints, truncation, UTF-8 at depth, first fault in wire order) give Go's getter values and error texts. | `proto.MarshalOptions{Deterministic}` / `proto.Unmarshal`, and the tool's `summary()` |
| `proto::protojson_text_gives_go_bytes` | The 38 responses as protojson (both name styles, enum names and numbers) give Go's bytes, pong and pongResp included. | `protojson.Marshal` and `protojson.MarshalOptions{UseProtoNames, UseEnumNumbers}` |
| `proto::protojson_errors_like_go` | 10 texts: unknown names at three depths and on a later line, a second oneof member, and pong, pongResp, subscribedQualityUpdate and a uint32-keyed map read as Go reads them. | `protojson.Unmarshal` into SignalResponse (`json` lines) |
| `proto::wire_rules_like_protowire` | Unit checks of the scanner. No Go vectors; asserts from protowire `ConsumeVarint`/`ConsumeFieldValue` (wire.go). The same rules are Go-checked by the `resp-bad`/`resp-raw` vectors above. | none (hand-written) |
| `proto::schema_agrees_with_plan_numbers` | The generated schema has the numbers the encoders use. | the protoreflect descriptors |
| `proto::candidate_json_equals_pion` | The trickle JSON equals pion's. | `json.Marshal(ICECandidate.ToJSON())` |
| `proto::candidate_parse_like_go` | 16 inputs parse as Go's do. | `json.Unmarshal` into `webrtc.ICECandidateInit` |
| `url::urls_equal_go` | 49 prefixes × join/resume/resume-nosid/validate/validate-after-resume give Go's URLs or error texts, 32 of them url.Parse failures with their exact reason. | URLs captured from `signalTransportWebSocket.Join`/`Reconnect` through a hooked `websocket.DefaultDialer.Proxy`, and `HTTPRequestForValidate` with and without the participant's SID |
| `url::clean_like_go` | `path.Clean` corner cases. | Go's `path.Clean`, hand-checked |
| `validate::validate_like_go` | 17 scenarios give the request head byte for byte, the error text (the 200 and empty-URL scenarios' engine texts included) and the deadline/canceled flags; a token with a newline is refused before dialing. | `lksdk.NewRoom(..).JoinWithContextAndToken` against a fake server whose join fails, so that `engine.validate` runs |
| `ws::ws_scenarios_like_go` | 25 scenarios against a replayed fake server: what the server read (upgrade head, every frame unmasked, EOF), the messages handed on, and the error. Besides the earlier 19: a frame claiming 2^40 bytes, one claiming 2^63-1 after the join, a length with the top bit, a message length overflow, an empty token, and a token with CR/LF. | `signalling.NewSignalTransportWebSocket(..).Join`/`Start`/`SendMessage`/`Close` over gorilla |
| `ws::http_proxy_connect_like_go` | The CONNECT bytes equal gorilla's (with auth, user only, none), the upgrade goes through the tunnel, and a 407 gives "Proxy Authentication Required". | A child Go process with `HTTP_PROXY` set, joining through the fake proxy |
| `ws::proxy_addr_like_go` | 13 proxy URLs give the address Go dials (socks5 port 1080, http 80, https 443, IPv6, empty port, user info) and the wrapped error. | `http.ProxyURL` with a recording `DefaultDialer.NetDialContext` (`proxy-addr`) |
| `ws::socks5_like_go` | 29 SOCKS5 scenarios give every byte Go's client sends and the join's result or error text: no auth, socks5h, server picking 0/1/2, auth, escaped user info, user only, empty user, auth failure and bad version, method 1, 0xff, bad versions, refused and unnamed reply codes, reserved byte, address types (IPv4, IPv6, name, bad), IPv4/mapped/IPv6/default-port targets, short replies, EOF, a closed proxy. | `signalTransportWebSocket.Join` with `http.ProxyURL(socks5://...)` against a scripted fake (`socks` lines) |
| `ws::tls_eof_without_close_notify_like_go` | Over wss, a TCP close without close_notify after a frame is the 1006 EOF. | gorilla `Dial` + `ReadMessage` against a crypto/tls server that closes its TCP connection (`tls-eof`) |
| `ws::write_errors_are_sticky_like_gorilla` | After a close frame, and after Conn.Close, the write errors and their stickiness are gorilla's. | gorilla `WriteControl`/`WriteMessage` on a real connection (`write-err`) |
| `ws::concurrent_messages_do_not_interleave` | Eight 12 KiB messages sent at once, with a pong among them, arrive with each message's frames together. No Go vectors; asserts from signaltransport_websocket.go:164-166. Checked by mutation: without the message lock it fails. | none (hand-written) |
| `ws::header_values_like_go` | The header value rule. Unit check; the `token-crlf` and `token-empty` ws scenarios check the same against Go on the wire. | Request.Write (`headerNewlineToSpace`, `textproto.TrimString`) |
| `ws::accept_key_rfc6455`, `ws::frames_split_like_gorilla` | The accept key, frame headers and CloseError texts. | RFC 6455 and gorilla `CloseError.Error` |
| `ws::live_livekit_like_go` (ignored) | Against a real LiveKit, the bot's join, messages, leave and validate (good and bad token) match Go's run against the same server. | `tools/lk-signal-vectors.go live` (SDK transport, engine validate logic) |

### Live test

`ws::live_livekit_like_go` is `#[ignore]`: it needs a server. It was run
against `livekit/livekit-server:v1.9.12` and `v1.13.11` (local images,
nothing pulled), each in container `hichat-w13-signal`, dev mode with this
step's own key and secret, bound to 127.0.0.1:17900 (HTTP), 17901 (RTC TCP)
and 17902/udp, with `rtc.use_external_ip: false` and the STUN servers
pointed at 127.0.0.1 so that the server does not reach the internet. For
each image the Go `live` command ran first (room `w13-go`), then the Rust
test (room `w13-rs`, separate so that the second join does not see the
first room's updates). Both passed: join (masked sids, node id, SIF
trailer, room name) equal, the message kinds equal (join, refresh_token,
offer, trickle, leave), the leave equal, validate Ok with the good token,
and the 401 text equal (v1.9.12 puts the token in it; it is masked). The
container was removed after each run. The script is
`.deps/scratch-backup/w13-lk-signal-fix/live.sh`.

### Last run

On the tree committed as the head of `server/w13-lk-signal-fix` (the notes
are the only change after the run), each command's exit code checked:
- `cargo build --release --offline`: exit 0.
- `cargo test --release --offline`: exit 0, with 478 passed, 0 failed and 2
  ignored (one pre-existing, and `ws::live_livekit_like_go`). That count
  includes the 22 `music::lk` tests that run without a server.
- `cargo clippy --release --offline --all-targets -- -D warnings`: exit 0.
- `cargo fmt --check`: exit 0.
- `ws::live_livekit_like_go` with `--ignored`, against v1.9.12 and v1.13.11:
  1 passed each.

## Review findings and what was done

1. Field 14 decoded as a varint: fixed (schema has every member; member
   wire types from it). Vector `resp-raw 72060a0454525f78`, `resp
   subscribed-quality-update`.
2. SOCKS5 proxy without a port dialed at :80: fixed (`proxy_addr`, 1080).
   Vectors `proxy-addr`, `socks target-default-port`.
3. Preallocation of a frame's claimed length: fixed (streamed payloads).
   Vectors `ws huge-length-*`, `length-*`.
4. Concurrent sends could interleave frames: fixed (message lock). Test
   `concurrent_messages_do_not_interleave`, checked by mutation.
5. validate with reconnect/sid after a failed resume: fixed (parameters
   removed). Vector `url validate-after-resume`.
6. URL parse errors all "invalid URL": fixed (`parse_url`). 32 `url`
   failure vectors.
7. Decoder edges: field 7 alone (now none), 10-byte varint with a last byte
   over 1 (error), field number 0 (error), a group inside JoinResponse
   (skipped): fixed. `resp-raw`/`resp-bad` vectors.
8. protojson skipping unknown names: fixed, with duplicate-oneof and
   positions. `json` vectors.
9. SOCKS5 client differences (empty auth sent without user info,
   approximate texts, no vectors): fixed. `socks` vectors.
10. (1) TLS EOF without close_notify: fixed, `tls-eof` vector. (2) write
    error prefix and stickiness: fixed, `write-err` vectors (which showed
    that after Conn.Close the text is `set tcp <local>: ...`). (3) header
    values: fixed, `token-crlf`/`token-empty`. (4) a proxy non-200 without
    a reason phrase: gorilla panics (`strings.SplitN(resp.Status, " ",
    2)[1]` in proxy.go); not reproduced, see Not done.
11. The 200 and empty-URL texts of the validate test: now compared, through
    `attempt_error` and `connection_plan`.
12. The live test: done, see above.

## Plan corrections (Go wins)

1. **§5.2 item 4, header capitalisation.** gorilla writes `Sec-WebSocket-Key`
   and `Sec-WebSocket-Version`, not `Sec-Websocket-`. The upgrade sends no
   Accept-Encoding.
2. **Framing.** tokio-tungstenite is not used: tungstenite echoes the close
   reason and checks text UTF-8, which gorilla does not do. gorilla answers
   a close with the code alone (`03e8`) and with an empty payload for a
   close without status, and echoes a ping's payload in the pong. ws.rs has
   its own framing. tokio-tungstenite stays in Cargo.toml, unused by this
   module.
3. **Write split.** A message longer than 4096 bytes goes out in 4096-byte
   frames (gorilla's write buffer), not in one frame.
4. **Protocol errors.** gorilla answers with a 1002 close carrying its text,
   for example `bad MASK` or `RSV1 set, RSV2 set, RSV3 set, bad opcode 3`.
5. **Close.** The transport's `Close()` sends no close frame. After it
   receives a close, Go leaves the socket open until GC finalises it. Rust
   closes it when the transport closes. This is a timing difference only [S].
6. **Proxy auth.** For the WebSocket, Proxy-Authorization is sent only when
   the proxy URL has a password (gorilla). gohttp sends it for a user-only
   URL too. That is still correct for validate, which goes through net/http.
7. **Proxy 200 body.** Bytes after a CONNECT 200 head are dropped (gorilla
   resets its reader).
8. **§5.4, validate.** When reading the body fails, Go drops the body: 401
   gives `unauthorized: `, 503 gives `unavailable: ` and any other status
   gives `""`. A 200 is Ok. "could not establish signal connection" comes
   from the engine, not from validate.
9. **Empty URL.** validate and join return "URL was not provided". The
   engine reports "original url not set" before it gets that far.
10. **URLs.** The swap is case-sensitive, so `HTTP://h` is not converted and
    the dialer refuses it ("malformed ws or wss URL"), while the validate
    URL is built because url.Parse lowercases the scheme. User info is
    refused by the dialer and kept in the validate URL. The fragment is kept
    (`#frag`) and a query on the prefix is replaced. `/./x/./` gives `/x/rtc`
    and `//a/../b` gives `/b/rtc`.
11. **Handshake timeout text.** A server that never answers the upgrade
    gives `read tcp L->R: i/o timeout`, not "context deadline exceeded".
12. **First frame.** The first frame often comes in the same read as the
    101, so the bytes after the head are kept. A text first frame is
    protojson.
13. **protobuf error text.** protobuf-go writes `proto:` followed by either
    U+0020 or U+00A0, chosen per binary (internal/detrand). Rust writes a
    plain space, and the tests compare with the NBSP mapped to a space.
14. **Unmarshal rules.** A duplicate singular message is merged. A field
    with the wrong wire type is kept as unknown, not rejected. Strings are
    checked for UTF-8 ("string field contains invalid UTF-8").
15. **Leave reason.** The text `reconnect received leave, reason: %s` uses
    the enum name (`reason_name()`).
16. **Unknown fields on re-marshal.** Go writes them after the known fields.
    `Fields::encode` sorts every field, so the SyncState echo uses
    `canonical()`.
17. **validate after a failed resume** uses the join's query: no
    `reconnect=1`, no `sid` (engine.go:969-975). The plan's "resume's query"
    for validate was wrong, and so was this module's first version.
18. **SignalResponse field 14** is `subscribed_quality_update`, a message;
    18 (`pong`, int64) and 16 (`refresh_token`, string) are the only
    non-message members; there is no field 7.
19. **SOCKS5 without user info** offers method 0 only and does not
    authenticate whatever the server picks; with user info (even empty) it
    offers 0 and 2. Port 1080 is the default.
20. **The validate URL** is the request's: an empty port is dropped
    (`removeEmptyPort`), which the WebSocket URL keeps.
21. **After Conn.Close** a write fails at SetWriteDeadline (`set tcp
    <local>: use of closed network connection`), not at the write.
22. **A frame's length** is never trusted for allocation; gorilla streams
    the payload, and only int64 overflow is an error.

## Not done

- A CONNECT reply without a reason phrase (for example `HTTP/1.1 407`):
  gorilla panics on `strings.SplitN(resp.Status, " ", 2)[1]` (proxy.go). The
  Rust dial returns an empty error text instead of reproducing the crash.
- protojson syntax errors (malformed JSON) are `proto: syntax error`
  without protojson's `(line L:C): unexpected token ...`, because the JSON is
  parsed by gojson, which gives no position. Value errors (`invalid value
  for <kind> field <name>: <raw>`) and map key errors carry positions but
  have no Go vector.
- `parse_url` falls back to `invalid URL` if gourl refuses a URL for which
  the error path above finds no reason. No vector reaches it.
- A SOCKS5 handshake that runs into the context's deadline gives `socks
  connect tcp P->T: read tcp L->R: i/o timeout`; Go's text may name the
  write instead. No vector.
- TLS failures and TLS timeouts carry rustls's text, or "context deadline
  exceeded" for a timeout, rather than Go's crypto/tls wording.
- A server that answers with `permessage-deflate` (which was never offered)
  is refused with "websocket: invalid compression negotiation". gorilla
  would enable compression when both no-context-takeover parameters are
  present.
- The body of a refused upgrade sent chunked is not read for the log (Go
  would read up to 1024 decoded bytes). It only appears in the log.
- Unknown fields are re-encoded from their parsed form; Go writes back the
  raw bytes, so a non-minimal varint inside an unknown field would differ.
- The engine (reconnect loop, ping timer, handlers) is a later step. This
  step provides the transport only.

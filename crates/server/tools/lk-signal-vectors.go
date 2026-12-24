//go:build ignore

// Vectors for the music bot's LiveKit signalling transport in Rust
// (crates/server/src/music/lk/{proto,url,ws,validate}.rs), made by the
// libraries the Go server links: livekit/protocol v1.53.2 (proto.Marshal,
// protojson), server-sdk-go v2.19.0 (URLs, the WebSocket join, validate),
// gorilla/websocket (the handshake, frames, the CONNECT through a proxy) and
// pion/webrtc v4 (ICECandidate.ToJSON, ICECandidateInit decoding).
//
// Run from server/ with the module cache only:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-signal-vectors.go > ../crates/server/tests/lk_signal_go_vectors.txt
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-signal-vectors.go schema > ../crates/server/src/music/lk/proto_schema.rs
//
// The proxy scenarios run in a child process each (this program started
// again with `child-proxy`), because http.ProxyFromEnvironment reads the
// environment once per process.
//
// Lines are tab separated; `hex` fields are hex with a trailing dot, so that
// an empty value is still a field. In URLs and texts, `PORT` stands for a
// listener's port and `GOOS` for runtime.GOOS.
//
//	req <name> <hex proto.Marshal(SignalRequest)>
//	resp <name> <hex deterministic proto.Marshal(SignalResponse)> <hex protojson> <hex protojson with proto names and enum numbers>
//	sum <name> <hex summary of what the decoder must extract>
//	tinfo <hex TrackInfo bytes with an unknown field> <hex SyncState around it>
//	cand <name> <hex json.Marshal(ICECandidate.ToJSON())>
//	cparse <hex input> <ok|err> <candidate> <sdpMid|-> <sdpMLineIndex|-> <usernameFragment|->   (values hex)
//	url <form join|resume|resume-nosid|validate> <hex input> <hex URL or !error text>
//	ws <scenario> <hex url> <deadline_ms>      a WebSocket join against the fake below
//	ws-step <kind> <hex arg>                    what the fake does, in order
//	ws-got <hex>                                what the fake read from the client, in order
//	ws-msg <hex>                                what the client's signal handler got, in order
//	ws-result <hex error text or empty>
//	ws-end
//	val <scenario> <hex url> <hex error text> <deadline 0|1> <canceled 0|1> <hex token>
//	val-reply <hex bytes the fake answers /rtc/validate with> <close-after 0|1> <silent 0|1>
//	val-got <hex validate request head>
//	val-end
//	json <name> <hex protojson text> <hex error or empty> <hex summary when ok>
//	proxy-addr, socks*: see proxyAddrs and socksScenarios
//	tls-eof: see tlsEOF
//	write-err: see writeErrors
package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"math/big"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"runtime"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/gorilla/websocket"
	"github.com/livekit/protocol/auth"
	"github.com/livekit/protocol/livekit"
	"github.com/livekit/protocol/logger"
	protosignalling "github.com/livekit/protocol/signalling"
	lksdk "github.com/livekit/server-sdk-go/v2"
	"github.com/livekit/server-sdk-go/v2/signalling"
	"github.com/pion/webrtc/v4"
	"google.golang.org/protobuf/encoding/protojson"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protoreflect"
)

func hx(b []byte) string { return hex.EncodeToString(b) + "." }
func hs(s string) string { return hx([]byte(s)) }

func line(f ...string) { fmt.Println(strings.Join(f, "\t")) }

func mustMarshal(m proto.Message) []byte {
	b, err := proto.Marshal(m)
	if err != nil {
		panic(err)
	}
	return b
}

const offerSDP = "v=0\r\no=- 123 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=sctp-port:5000\r\n"
const answerSDP = "v=0\r\no=- 456 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=rtpmap:111 opus/48000/2\r\n"

func candidates() []struct {
	name string
	c    webrtc.ICECandidate
} {
	return []struct {
		name string
		c    webrtc.ICECandidate
	}{
		{"host", webrtc.ICECandidate{Foundation: "1694563226", Priority: 2130706431, Address: "192.168.1.5", Protocol: webrtc.ICEProtocolUDP, Port: 50000, Typ: webrtc.ICECandidateTypeHost, Component: 1, SDPMid: "0", SDPMLineIndex: 0}},
		{"srflx", webrtc.ICECandidate{Foundation: "3352137624", Priority: 1694498815, Address: "203.0.113.7", Protocol: webrtc.ICEProtocolUDP, Port: 61000, Typ: webrtc.ICECandidateTypeSrflx, Component: 1, RelatedAddress: "192.168.1.5", RelatedPort: 50000, SDPMid: "1", SDPMLineIndex: 1}},
		{"relay", webrtc.ICECandidate{Foundation: "2112380345", Priority: 16777215, Address: "198.51.100.9", Protocol: webrtc.ICEProtocolUDP, Port: 3478, Typ: webrtc.ICECandidateTypeRelay, Component: 1, RelatedAddress: "203.0.113.7", RelatedPort: 61000, SDPMid: "0", SDPMLineIndex: 0}},
		{"tcp-active", webrtc.ICECandidate{Foundation: "4108230345", Priority: 1015022079, Address: "192.168.1.5", Protocol: webrtc.ICEProtocolTCP, Port: 9, Typ: webrtc.ICECandidateTypeHost, Component: 1, TCPType: "active", SDPMid: "0", SDPMLineIndex: 0}},
	}
}

func trickleJSON(c webrtc.ICECandidate) string {
	b, err := json.Marshal(c.ToJSON())
	if err != nil {
		panic(err)
	}
	return string(b)
}

func trackInfo() *livekit.TrackInfo {
	return &livekit.TrackInfo{
		Sid:        "TR_AMkqhUTrVQ8a",
		Type:       livekit.TrackType_AUDIO,
		Name:       "music",
		Source:     livekit.TrackSource_MICROPHONE,
		MimeType:   "audio/red",
		Mid:        "1",
		Stereo:     true,
		DisableDtx: true,
		Encryption: livekit.Encryption_GCM,
		Stream:     "camera",
		Codecs:     []*livekit.SimulcastCodecInfo{{MimeType: "audio/red", Mid: "1", Cid: "TR_cid12345678"}},
		Version:    &livekit.TimedVersion{UnixMicro: 1766400000123456, Ticks: 2},
		AudioFeatures: []livekit.AudioTrackFeature{
			livekit.AudioTrackFeature_TF_STEREO, livekit.AudioTrackFeature_TF_NO_DTX,
		},
	}
}

func requests() {
	cands := candidates()
	reqs := []struct {
		name string
		m    *livekit.SignalRequest
	}{
		{"offer", &livekit.SignalRequest{Message: &livekit.SignalRequest_Offer{Offer: protosignalling.ToProtoSessionDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: offerSDP}, 0, nil)}}},
		{"answer", &livekit.SignalRequest{Message: &livekit.SignalRequest_Answer{Answer: protosignalling.ToProtoSessionDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: answerSDP}, 0, nil)}}},
		{"trickle-publisher", &livekit.SignalRequest{Message: &livekit.SignalRequest_Trickle{Trickle: protosignalling.ToProtoTrickle(cands[0].c.ToJSON(), livekit.SignalTarget_PUBLISHER, false)}}},
		{"trickle-subscriber", &livekit.SignalRequest{Message: &livekit.SignalRequest_Trickle{Trickle: protosignalling.ToProtoTrickle(cands[1].c.ToJSON(), livekit.SignalTarget_SUBSCRIBER, false)}}},
		// localparticipant.go prepareTrackPublication with HiChat's options
		// (services/music_bot_pipeline.go): Name "music", Source MICROPHONE,
		// Stereo, DisableDTX, Encryption GCM; kind audio; no layers.
		{"add-track", &livekit.SignalRequest{Message: &livekit.SignalRequest_AddTrack{AddTrack: &livekit.AddTrackRequest{
			Cid:                   "TR_AMkqhUTrVQ8a",
			Name:                  "music",
			Source:                livekit.TrackSource_MICROPHONE,
			Type:                  livekit.TrackType_AUDIO,
			Width:                 0,
			Height:                0,
			DisableDtx:            true,
			Stereo:                true,
			Stream:                "",
			Encryption:            livekit.Encryption_GCM,
			BackupCodecPolicy:     livekit.BackupCodecPolicy_PREFER_REGRESSION,
			PacketTrailerFeatures: nil,
		}}}},
		{"mute-false", &livekit.SignalRequest{Message: &livekit.SignalRequest_Mute{Mute: &livekit.MuteTrackRequest{Sid: "TR_AMkqhUTrVQ8a", Muted: false}}}},
		{"mute-true", &livekit.SignalRequest{Message: &livekit.SignalRequest_Mute{Mute: &livekit.MuteTrackRequest{Sid: "TR_AMkqhUTrVQ8a", Muted: true}}}},
		{"leave-client-initiated", &livekit.SignalRequest{Message: &livekit.SignalRequest_Leave{Leave: &livekit.LeaveRequest{Reason: livekit.DisconnectReason_CLIENT_INITIATED}}}},
		{"leave-unknown-reason", &livekit.SignalRequest{Message: &livekit.SignalRequest_Leave{Leave: &livekit.LeaveRequest{Reason: livekit.DisconnectReason_UNKNOWN_REASON}}}},
		// room.go sendSyncState, subscriber offer/answer, auto-subscribe on.
		{"sync-state", &livekit.SignalRequest{Message: &livekit.SignalRequest_SyncState{SyncState: &livekit.SyncState{
			Offer:  protosignalling.ToProtoSessionDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: offerSDP}, 0, nil),
			Answer: protosignalling.ToProtoSessionDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: answerSDP}, 0, nil),
			Subscription: &livekit.UpdateSubscription{
				TrackSids: []string{"TR_human1", "TR_human2"},
				Subscribe: false,
			},
			PublishTracks: []*livekit.TrackPublishedResponse{{Cid: "TR_AMkqhUTrVQ8a", Track: trackInfo()}},
			DataChannels: []*livekit.DataChannelInfo{
				{Label: "_reliable", Id: 1, Target: livekit.SignalTarget_PUBLISHER},
				{Label: "_lossy", Id: 0, Target: livekit.SignalTarget_PUBLISHER},
				{Label: "_reliable", Id: 2, Target: livekit.SignalTarget_SUBSCRIBER},
			},
			TrackSidsDisabled: []string{"TR_off"},
		}}}},
		// The same with nothing to list: Subscription is still a message.
		{"sync-state-empty", &livekit.SignalRequest{Message: &livekit.SignalRequest_SyncState{SyncState: &livekit.SyncState{
			Offer:        protosignalling.ToProtoSessionDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: offerSDP}, 0, nil),
			Answer:       protosignalling.ToProtoSessionDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: answerSDP}, 0, nil),
			Subscription: &livekit.UpdateSubscription{Subscribe: false},
		}}}},
	}
	for _, r := range reqs {
		line("req", r.name, hx(mustMarshal(r.m)))
	}

	// A TrackInfo from a newer server, with a field this protocol version
	// does not know, echoed back in a SyncState.
	ti := mustMarshal(trackInfo())
	ti = append(ti, 0xa2, 0x06, 0x03, 'n', 'e', 'w') // field 100, bytes "new"
	ti = append(ti, 0x98, 0x06, 0x07)                // field 99, varint 7
	var parsed livekit.TrackInfo
	if err := proto.Unmarshal(ti, &parsed); err != nil {
		panic(err)
	}
	ss := &livekit.SignalRequest{Message: &livekit.SignalRequest_SyncState{SyncState: &livekit.SyncState{
		Answer:        protosignalling.ToProtoSessionDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: answerSDP}, 0, nil),
		Subscription:  &livekit.UpdateSubscription{},
		PublishTracks: []*livekit.TrackPublishedResponse{{Cid: "TR_AMkqhUTrVQ8a", Track: &parsed}},
	}}}
	line("tinfo", hx(ti), hx(mustMarshal(ss)))
	// The same with an unknown group too (field 101 holding field 1 = 1):
	// proto.Unmarshal keeps it whole and Marshal writes it back as read.
	tg := append(append([]byte{}, ti...), 0xab, 0x06, 0x08, 0x01, 0xac, 0x06)
	var parsedG livekit.TrackInfo
	if err := proto.Unmarshal(tg, &parsedG); err != nil {
		panic(err)
	}
	ss.GetSyncState().PublishTracks[0].Track = &parsedG
	line("tinfo", hx(tg), hx(mustMarshal(ss)))
}

func participant(sid, identity string, tracks ...*livekit.TrackInfo) *livekit.ParticipantInfo {
	return &livekit.ParticipantInfo{
		Sid:         sid,
		Identity:    identity,
		Name:        "Name " + identity,
		State:       livekit.ParticipantInfo_ACTIVE,
		Tracks:      tracks,
		Metadata:    `{"m":1}`,
		JoinedAt:    1766400000,
		JoinedAtMs:  1766400000123,
		Version:     3,
		Permission:  &livekit.ParticipantPermission{CanSubscribe: true, CanPublish: true, CanPublishSources: []livekit.TrackSource{livekit.TrackSource_MICROPHONE}},
		Region:      "local",
		IsPublisher: len(tracks) > 0,
		Kind:        livekit.ParticipantInfo_STANDARD,
		Attributes:  map[string]string{"b": "2", "a": "1"},
	}
}

func room() *livekit.Room {
	return &livekit.Room{
		Sid:             "RM_xyz",
		Name:            "voice:ch1",
		EmptyTimeout:    300,
		MaxParticipants: 0,
		CreationTime:    1766400000,
		CreationTimeMs:  1766400000999,
		TurnPassword:    "tp",
		EnabledCodecs:   []*livekit.Codec{{Mime: "audio/opus"}, {Mime: "video/VP8", FmtpLine: "x=1"}},
		Metadata:        "meta",
		NumParticipants: 2,
		NumPublishers:   1,
		ActiveRecording: true,
		Version:         &livekit.TimedVersion{UnixMicro: 1766400000000001, Ticks: 1},
	}
}

func iceServers() []*livekit.ICEServer {
	return []*livekit.ICEServer{
		{Urls: []string{"turn:turn.example.com:3478?transport=udp", "turns:turn.example.com:443?transport=tcp"}, Username: "u", Credential: "c"},
		{Urls: []string{"stun:stun.example.com:3478"}},
	}
}

func serverInfo() *livekit.ServerInfo {
	return &livekit.ServerInfo{Edition: livekit.ServerInfo_Standard, Version: "1.9.12", Protocol: 16, Region: "eu", NodeId: "ND_1", AgentProtocol: 1}
}

func responses() []struct {
	name string
	m    *livekit.SignalResponse
} {
	other := participant("PA_human", "user-1", &livekit.TrackInfo{Sid: "TR_human1", Type: livekit.TrackType_AUDIO, Source: livekit.TrackSource_MICROPHONE, Muted: true, Name: "mic"})
	self := participant("PA_bot", "music-bot-ch1")
	cc := &livekit.ClientConfiguration{
		ResumeConnection: livekit.ClientConfigSetting_ENABLED,
		ForceRelay:       livekit.ClientConfigSetting_ENABLED,
		DisabledCodecs:   &livekit.DisabledCodecs{Codecs: []*livekit.Codec{{Mime: "video/H264"}}},
	}
	regions := &livekit.RegionSettings{Regions: []*livekit.RegionInfo{{Region: "eu", Url: "wss://eu.example.com", Distance: 1200}, {Region: "us", Url: "wss://us.example.com", Distance: 9000000000}}}
	out := []struct {
		name string
		m    *livekit.SignalResponse
	}{
		{"join", &livekit.SignalResponse{Message: &livekit.SignalResponse_Join{Join: &livekit.JoinResponse{
			Room:                 room(),
			Participant:          self,
			OtherParticipants:    []*livekit.ParticipantInfo{other},
			ServerVersion:        "1.9.12",
			IceServers:           iceServers(),
			SubscriberPrimary:    true,
			ClientConfiguration:  cc,
			ServerRegion:         "eu",
			PingTimeout:          15,
			PingInterval:         5,
			ServerInfo:           serverInfo(),
			SifTrailer:           []byte{0x4c, 0x4b, 0xff, 0x00, 0x2b},
			EnabledPublishCodecs: []*livekit.Codec{{Mime: "audio/opus"}},
			FastPublish:          true,
		}}}},
		{"join-minimal", &livekit.SignalResponse{Message: &livekit.SignalResponse_Join{Join: &livekit.JoinResponse{
			Room:        &livekit.Room{Name: "r"},
			Participant: &livekit.ParticipantInfo{Sid: "PA_1", Identity: "i"},
		}}}},
		{"answer", &livekit.SignalResponse{Message: &livekit.SignalResponse_Answer{Answer: &livekit.SessionDescription{Type: "answer", Sdp: answerSDP, Id: 3, MidToTrackId: map[string]string{"1": "TR_a", "0": "TR_b"}}}}},
		{"offer", &livekit.SignalResponse{Message: &livekit.SignalResponse_Offer{Offer: &livekit.SessionDescription{Type: "offer", Sdp: offerSDP, Id: 7}}}},
		{"trickle", &livekit.SignalResponse{Message: &livekit.SignalResponse_Trickle{Trickle: &livekit.TrickleRequest{CandidateInit: trickleJSON(candidates()[2].c), Target: livekit.SignalTarget_SUBSCRIBER, Final: true}}}},
		{"update", &livekit.SignalResponse{Message: &livekit.SignalResponse_Update{Update: &livekit.ParticipantUpdate{Participants: []*livekit.ParticipantInfo{other, participant("PA_bot", "music-bot-ch1", trackInfo())}}}}},
		{"track-published", &livekit.SignalResponse{Message: &livekit.SignalResponse_TrackPublished{TrackPublished: &livekit.TrackPublishedResponse{Cid: "TR_AMkqhUTrVQ8a", Track: trackInfo()}}}},
		{"track-unpublished", &livekit.SignalResponse{Message: &livekit.SignalResponse_TrackUnpublished{TrackUnpublished: &livekit.TrackUnpublishedResponse{TrackSid: "TR_AMkqhUTrVQ8a"}}}},
		{"leave-disconnect", &livekit.SignalResponse{Message: &livekit.SignalResponse_Leave{Leave: &livekit.LeaveRequest{Reason: livekit.DisconnectReason_ROOM_DELETED, Action: livekit.LeaveRequest_DISCONNECT}}}},
		{"leave-resume", &livekit.SignalResponse{Message: &livekit.SignalResponse_Leave{Leave: &livekit.LeaveRequest{CanReconnect: true, Reason: livekit.DisconnectReason_SIGNAL_CLOSE, Action: livekit.LeaveRequest_RESUME}}}},
		{"leave-reconnect", &livekit.SignalResponse{Message: &livekit.SignalResponse_Leave{Leave: &livekit.LeaveRequest{CanReconnect: true, Reason: livekit.DisconnectReason_MIGRATION, Action: livekit.LeaveRequest_RECONNECT, Regions: regions}}}},
		{"leave-empty", &livekit.SignalResponse{Message: &livekit.SignalResponse_Leave{Leave: &livekit.LeaveRequest{}}}},
		{"mute", &livekit.SignalResponse{Message: &livekit.SignalResponse_Mute{Mute: &livekit.MuteTrackRequest{Sid: "TR_AMkqhUTrVQ8a", Muted: true}}}},
		{"speakers", &livekit.SignalResponse{Message: &livekit.SignalResponse_SpeakersChanged{SpeakersChanged: &livekit.SpeakersChanged{Speakers: []*livekit.SpeakerInfo{{Sid: "PA_human", Level: 0.5, Active: true}, {Sid: "PA_x", Level: 0}}}}}},
		{"room-update", &livekit.SignalResponse{Message: &livekit.SignalResponse_RoomUpdate{RoomUpdate: &livekit.RoomUpdate{Room: room()}}}},
		{"quality", &livekit.SignalResponse{Message: &livekit.SignalResponse_ConnectionQuality{ConnectionQuality: &livekit.ConnectionQualityUpdate{Updates: []*livekit.ConnectionQualityInfo{{ParticipantSid: "PA_bot", Quality: livekit.ConnectionQuality_EXCELLENT, Score: 4.5}}}}}},
		{"refresh-token", &livekit.SignalResponse{Message: &livekit.SignalResponse_RefreshToken{RefreshToken: "eyJhbGciOiJIUzI1NiJ9.new.sig"}}},
		{"reconnect", &livekit.SignalResponse{Message: &livekit.SignalResponse_Reconnect{Reconnect: &livekit.ReconnectResponse{IceServers: iceServers(), ClientConfiguration: &livekit.ClientConfiguration{ForceRelay: livekit.ClientConfigSetting_DISABLED}, ServerInfo: serverInfo(), LastMessageSeq: 12}}}},
		{"reconnect-empty", &livekit.SignalResponse{Message: &livekit.SignalResponse_Reconnect{Reconnect: &livekit.ReconnectResponse{}}}},
		{"track-subscribed", &livekit.SignalResponse{Message: &livekit.SignalResponse_TrackSubscribed{TrackSubscribed: &livekit.TrackSubscribed{TrackSid: "TR_AMkqhUTrVQ8a"}}}},
		{"room-moved", &livekit.SignalResponse{Message: &livekit.SignalResponse_RoomMoved{RoomMoved: &livekit.RoomMovedResponse{Room: &livekit.Room{Sid: "RM_new", Name: "voice:ch2"}, Token: "eyJ.moved.tok", Participant: self, OtherParticipants: []*livekit.ParticipantInfo{other}}}}},
		{"pong", &livekit.SignalResponse{Message: &livekit.SignalResponse_Pong{Pong: 1766400000123}}},
		{"pong-negative", &livekit.SignalResponse{Message: &livekit.SignalResponse_Pong{Pong: -1}}},
		{"pong-resp", &livekit.SignalResponse{Message: &livekit.SignalResponse_PongResp{PongResp: &livekit.Pong{LastPingTimestamp: 5, Timestamp: 6}}}},
		// Every other member: the decoder must know its wire type (each is
		// a message) and hand it on as "other".
		{"stream-state-update", &livekit.SignalResponse{Message: &livekit.SignalResponse_StreamStateUpdate{StreamStateUpdate: &livekit.StreamStateUpdate{StreamStates: []*livekit.StreamStateInfo{{ParticipantSid: "PA_h", TrackSid: "TR_h", State: livekit.StreamState_PAUSED}}}}}},
		{"subscribed-quality-update", &livekit.SignalResponse{Message: &livekit.SignalResponse_SubscribedQualityUpdate{SubscribedQualityUpdate: &livekit.SubscribedQualityUpdate{TrackSid: "TR_x", SubscribedQualities: []*livekit.SubscribedQuality{{Quality: livekit.VideoQuality_HIGH, Enabled: true}}}}}},
		{"subscribed-quality-update-min", &livekit.SignalResponse{Message: &livekit.SignalResponse_SubscribedQualityUpdate{SubscribedQualityUpdate: &livekit.SubscribedQualityUpdate{TrackSid: "TR_x"}}}},
		{"subscription-permission-update", &livekit.SignalResponse{Message: &livekit.SignalResponse_SubscriptionPermissionUpdate{SubscriptionPermissionUpdate: &livekit.SubscriptionPermissionUpdate{ParticipantSid: "PA_h", TrackSid: "TR_h", Allowed: true}}}},
		{"subscription-response", &livekit.SignalResponse{Message: &livekit.SignalResponse_SubscriptionResponse{SubscriptionResponse: &livekit.SubscriptionResponse{TrackSid: "TR_h", Err: livekit.SubscriptionError_SE_CODEC_UNSUPPORTED}}}},
		{"request-response", &livekit.SignalResponse{Message: &livekit.SignalResponse_RequestResponse{RequestResponse: &livekit.RequestResponse{RequestId: 7, Reason: livekit.RequestResponse_NOT_FOUND, Message: "no", Request: &livekit.RequestResponse_Mute{Mute: &livekit.MuteTrackRequest{Sid: "TR_x", Muted: true}}}}}},
		{"media-sections-requirement", &livekit.SignalResponse{Message: &livekit.SignalResponse_MediaSectionsRequirement{MediaSectionsRequirement: &livekit.MediaSectionsRequirement{NumAudios: 2, NumVideos: 1}}}},
		{"subscribed-audio-codec-update", &livekit.SignalResponse{Message: &livekit.SignalResponse_SubscribedAudioCodecUpdate{SubscribedAudioCodecUpdate: &livekit.SubscribedAudioCodecUpdate{TrackSid: "TR_a", SubscribedAudioCodecs: []*livekit.SubscribedAudioCodec{{Codec: "opus", Enabled: true}}}}}},
		{"publish-data-track-response", &livekit.SignalResponse{Message: &livekit.SignalResponse_PublishDataTrackResponse{PublishDataTrackResponse: &livekit.PublishDataTrackResponse{Info: &livekit.DataTrackInfo{PubHandle: 3, Sid: "DT_1", Name: "d"}}}}},
		{"unpublish-data-track-response", &livekit.SignalResponse{Message: &livekit.SignalResponse_UnpublishDataTrackResponse{UnpublishDataTrackResponse: &livekit.UnpublishDataTrackResponse{Info: &livekit.DataTrackInfo{Sid: "DT_1"}}}}},
		{"data-track-subscriber-handles", &livekit.SignalResponse{Message: &livekit.SignalResponse_DataTrackSubscriberHandles{DataTrackSubscriberHandles: &livekit.DataTrackSubscriberHandles{SubHandles: map[uint32]*livekit.DataTrackSubscriberHandles_PublishedDataTrack{9: {PublisherIdentity: "u", PublisherSid: "PA_u", TrackSid: "DT_9"}, 2: {TrackSid: "DT_2"}}}}}},
		{"store-data-blob-response", &livekit.SignalResponse{Message: &livekit.SignalResponse_StoreDataBlobResponse{StoreDataBlobResponse: &livekit.StoreDataBlobResponse{RequestId: 4, Key: &livekit.DataBlobKey{Key: &livekit.DataBlobKey_Generic{Generic: "k"}}}}}},
		{"get-data-blob-response", &livekit.SignalResponse{Message: &livekit.SignalResponse_GetDataBlobResponse{GetDataBlobResponse: &livekit.GetDataBlobResponse{RequestId: 5, Blob: &livekit.DataBlob{Key: &livekit.DataBlobKey{Key: &livekit.DataBlobKey_Generic{Generic: "k"}}, Contents: []byte{0, 1, 0xfe}}}}}},
		{"empty", &livekit.SignalResponse{}},
	}
	return out
}

func trackSum(t *livekit.TrackInfo) string {
	return fmt.Sprintf("track sid=%s type=%d name=%s muted=%t source=%d mime=%s mid=%s stereo=%t disable_dtx=%t encryption=%d stream=%s",
		t.GetSid(), t.GetType(), t.GetName(), t.GetMuted(), t.GetSource(), t.GetMimeType(), t.GetMid(), t.GetStereo(), t.GetDisableDtx(), t.GetEncryption(), t.GetStream())
}

func partSum(tag string, p *livekit.ParticipantInfo) []string {
	if p == nil {
		return []string{tag + " none"}
	}
	keys := make([]string, 0, len(p.GetAttributes()))
	for k := range p.GetAttributes() {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	attrs := []string{}
	for _, k := range keys {
		attrs = append(attrs, k+"="+p.GetAttributes()[k])
	}
	out := []string{fmt.Sprintf("%s sid=%s identity=%s name=%s state=%d metadata=%s kind=%d is_publisher=%t attributes=%s tracks=%d",
		tag, p.GetSid(), p.GetIdentity(), p.GetName(), p.GetState(), p.GetMetadata(), p.GetKind(), p.GetIsPublisher(), strings.Join(attrs, ","), len(p.GetTracks()))}
	for _, t := range p.GetTracks() {
		out = append(out, "  "+trackSum(t))
	}
	return out
}

func roomSum(r *livekit.Room) string {
	if r == nil {
		return "room none"
	}
	return fmt.Sprintf("room sid=%s name=%s metadata=%s active_recording=%t num_participants=%d", r.GetSid(), r.GetName(), r.GetMetadata(), r.GetActiveRecording(), r.GetNumParticipants())
}

func iceSum(s []*livekit.ICEServer) []string {
	out := []string{fmt.Sprintf("ice_servers=%d", len(s))}
	for _, i := range s {
		out = append(out, fmt.Sprintf("  ice urls=%s username=%s credential=%s", strings.Join(i.GetUrls(), ","), i.GetUsername(), i.GetCredential()))
	}
	return out
}

func ccSum(c *livekit.ClientConfiguration) string {
	if c == nil {
		return "client_configuration none"
	}
	return fmt.Sprintf("client_configuration force_relay=%d resume_connection=%d", c.GetForceRelay(), c.GetResumeConnection())
}

func siSum(s *livekit.ServerInfo) string {
	if s == nil {
		return "server_info none"
	}
	return fmt.Sprintf("server_info edition=%d version=%s protocol=%d region=%s node_id=%s", s.GetEdition(), s.GetVersion(), s.GetProtocol(), s.GetRegion(), s.GetNodeId())
}

// The values the Rust decoder must give, one per line.
func summary(r *livekit.SignalResponse) string {
	var out []string
	switch p := r.GetMessage().(type) {
	case *livekit.SignalResponse_Join:
		j := p.Join
		out = append(out, "join", roomSum(j.GetRoom()))
		out = append(out, partSum("participant", j.GetParticipant())...)
		out = append(out, fmt.Sprintf("other_participants=%d", len(j.GetOtherParticipants())))
		for _, o := range j.GetOtherParticipants() {
			out = append(out, partSum("other", o)...)
		}
		out = append(out, iceSum(j.GetIceServers())...)
		out = append(out, fmt.Sprintf("subscriber_primary=%t", j.GetSubscriberPrimary()), ccSum(j.GetClientConfiguration()), siSum(j.GetServerInfo()),
			"sif_trailer="+hex.EncodeToString(j.GetSifTrailer()), fmt.Sprintf("fast_publish=%t", j.GetFastPublish()),
			fmt.Sprintf("ping_timeout=%d ping_interval=%d", j.GetPingTimeout(), j.GetPingInterval()), "alternative_url="+j.GetAlternativeUrl())
	case *livekit.SignalResponse_Answer:
		out = append(out, fmt.Sprintf("answer type=%s id=%d sdp=%s", p.Answer.GetType(), p.Answer.GetId(), hex.EncodeToString([]byte(p.Answer.GetSdp()))))
	case *livekit.SignalResponse_Offer:
		out = append(out, fmt.Sprintf("offer type=%s id=%d sdp=%s", p.Offer.GetType(), p.Offer.GetId(), hex.EncodeToString([]byte(p.Offer.GetSdp()))))
	case *livekit.SignalResponse_Trickle:
		out = append(out, fmt.Sprintf("trickle target=%d final=%t candidate_init=%s", p.Trickle.GetTarget(), p.Trickle.GetFinal(), p.Trickle.GetCandidateInit()))
	case *livekit.SignalResponse_Update:
		out = append(out, fmt.Sprintf("update participants=%d", len(p.Update.GetParticipants())))
		for _, o := range p.Update.GetParticipants() {
			out = append(out, partSum("participant", o)...)
		}
	case *livekit.SignalResponse_TrackPublished:
		out = append(out, "track_published cid="+p.TrackPublished.GetCid())
		if t := p.TrackPublished.GetTrack(); t != nil {
			out = append(out, trackSum(t))
		} else {
			out = append(out, "track none")
		}
	case *livekit.SignalResponse_TrackUnpublished:
		out = append(out, "track_unpublished track_sid="+p.TrackUnpublished.GetTrackSid())
	case *livekit.SignalResponse_Leave:
		l := p.Leave
		out = append(out, fmt.Sprintf("leave can_reconnect=%t reason=%d reason_name=%s action=%d", l.GetCanReconnect(), l.GetReason(), l.GetReason(), l.GetAction()))
		if l.GetRegions() != nil {
			out = append(out, fmt.Sprintf("regions=%d", len(l.GetRegions().GetRegions())))
			for _, g := range l.GetRegions().GetRegions() {
				out = append(out, fmt.Sprintf("  region %s %s %d", g.GetRegion(), g.GetUrl(), g.GetDistance()))
			}
		} else {
			out = append(out, "regions none")
		}
	case *livekit.SignalResponse_Mute:
		out = append(out, fmt.Sprintf("mute sid=%s muted=%t", p.Mute.GetSid(), p.Mute.GetMuted()))
	case *livekit.SignalResponse_SpeakersChanged:
		out = append(out, fmt.Sprintf("speakers_changed speakers=%d", len(p.SpeakersChanged.GetSpeakers())))
	case *livekit.SignalResponse_RoomUpdate:
		out = append(out, "room_update", roomSum(p.RoomUpdate.GetRoom()))
	case *livekit.SignalResponse_ConnectionQuality:
		out = append(out, fmt.Sprintf("connection_quality updates=%d", len(p.ConnectionQuality.GetUpdates())))
	case *livekit.SignalResponse_RefreshToken:
		out = append(out, "refresh_token "+p.RefreshToken)
	case *livekit.SignalResponse_Reconnect:
		out = append(out, "reconnect")
		out = append(out, iceSum(p.Reconnect.GetIceServers())...)
		out = append(out, ccSum(p.Reconnect.GetClientConfiguration()))
	case *livekit.SignalResponse_TrackSubscribed:
		out = append(out, "track_subscribed track_sid="+p.TrackSubscribed.GetTrackSid())
	case *livekit.SignalResponse_RoomMoved:
		m := p.RoomMoved
		out = append(out, "room_moved token="+m.GetToken(), roomSum(m.GetRoom()))
		out = append(out, partSum("participant", m.GetParticipant())...)
		out = append(out, fmt.Sprintf("other_participants=%d", len(m.GetOtherParticipants())))
	case nil:
		out = append(out, "none")
	default:
		out = append(out, fmt.Sprintf("other %d", r.ProtoReflect().WhichOneof(r.ProtoReflect().Descriptor().Oneofs().ByName("message")).Number()))
	}
	return strings.Join(out, "\n")
}

func responsesOut() {
	det := proto.MarshalOptions{Deterministic: true}
	names := protojson.MarshalOptions{UseProtoNames: true, UseEnumNumbers: true}
	for _, r := range responses() {
		b, err := det.Marshal(r.m)
		if err != nil {
			panic(err)
		}
		j, err := protojson.Marshal(r.m)
		if err != nil {
			panic(err)
		}
		j2, err := names.Marshal(r.m)
		if err != nil {
			panic(err)
		}
		line("resp", r.name, hx(b), hx(j), hx(j2))
		line("sum", r.name, hs(summary(r.m)))
	}
	// Decoder corner cases: an unknown field next to a known one, a field
	// with the wrong wire type (proto.Unmarshal keeps it as unknown), the
	// same singular message twice (merged), two oneof members (the last
	// wins).
	join := mustMarshal(&livekit.SignalResponse{Message: &livekit.SignalResponse_Join{Join: &livekit.JoinResponse{Room: &livekit.Room{Name: "a", Sid: "RM_1"}, SubscriberPrimary: true}}})
	extra := [][]byte{
		append(append([]byte{}, join...), 0xb8, 0x06, 0x01),                   // field 103 varint
		append(append([]byte{}, join...), 0x0a, 0x04, 0x0a, 0x02, 0x10, 0x01), // join again: room{name? no: sid... merged}
		append([]byte{0x30, 0x05}, join...),                                   // field 6 (track_published) as a varint: unknown
		append(append([]byte{}, join...), mustMarshal(&livekit.SignalResponse{Message: &livekit.SignalResponse_RefreshToken{RefreshToken: "t2"}})...),
		{0x82, 0x01, 0x02, 'x', 'y'},                 // refresh_token, field 16
		{0x9a, 0x01, 0x00},                           // reconnect, empty
		{0x72, 0x06, 0x0a, 0x04, 'T', 'R', '_', 'x'}, // subscribed_quality_update (14): a message
		{0x3a, 0x00},                                 // field 7: not a member
		append([]byte{0x3a, 0x00}, join...),          // field 7, then join
		{0x90, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01},            // pong -1: a 10-byte varint ending in 1
		{0x0a, 0x04, 0xa3, 0x06, 0xa4, 0x06},                                                // a group in an unknown field of JoinResponse
		{0x0a, 0x0c, 0x12, 0x0a, 0xa3, 0x06, 0xa4, 0x06, 0x0a, 0x04, 'P', 'A', '_', '1'},    // a group inside ParticipantInfo, then its sid
		append([]byte{0xa3, 0x06, 0x08, 0x01, 0xab, 0x06, 0xac, 0x06, 0xa4, 0x06}, join...), // nested groups at the top, then join
		{0x82, 0x01, 0x01, 'a', 0x82, 0x01, 0x01, 'b'},                                      // refresh_token twice: the last wins
		append(append([]byte{}, join...), 0x82, 0x01, 0x01, 'a', 0x0a, 0x02, 0x10, 0x01),    // join, token, join: a new join, not merged
		{0x0a, 0x02, 0x40, 0x02, 0x0a, 0x02, 0x40, 0x00},                                    // join twice: subscriber_primary 2, then 0
		{0x18, 0x05, 0x0a, 0x02, 0x40, 0x01},                                                // offer (3) as a varint: unknown; then join
	}
	for i, b := range extra {
		var m livekit.SignalResponse
		if err := proto.Unmarshal(b, &m); err != nil {
			line("resp-bad", fmt.Sprintf("extra-%d", i), hx(b), hs(err.Error()))
			continue
		}
		line("resp-raw", fmt.Sprintf("extra-%d", i), hx(b))
		line("sum", fmt.Sprintf("extra-%d", i), hs(summary(&m)))
	}
	// Inputs proto.Unmarshal refuses.
	bad := [][]byte{
		{0x0a, 0x05, 0x01},             // truncated length
		{0x0a},                         // key without value
		{0x0a, 0x02, 0x0a, 0x7f},       // nested truncated
		{0x82, 0x01, 0x02, 0xff, 0xfe}, // refresh_token not UTF-8
		{0x0a, 0x0b, 0x30, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02}, // a 10-byte varint ending above 1
		{0x0a, 0x02, 0x00, 0x01},             // field number 0 inside join
		{0x00, 0x01},                         // field number 0 at the top
		{0x80, 0x80, 0x80, 0x80, 0x10, 0x00}, // field number 2^29: above the maximum
		{0xa4, 0x06},                         // an end group with no start
		{0xa3, 0x06, 0xac, 0x06},             // a group ended by another number
		{0xa3, 0x06},                         // a group never ended
		{0x0e},                               // wire type 6
		{0x0f, 0x00},                         // wire type 7
		{0x0a, 0x04, 0xa3, 0x06, 0xa4, 0x07}, // a mismatched group inside join
		{0x82, 0x01, 0x02, 0xff, 0xfe, 0x0a, 0x05, 0x01},                               // bad UTF-8, then a truncated field: the first error wins
		{0x72, 0x04, 0x0a, 0x02, 0xff, 0xfe},                                           // bad UTF-8 inside subscribed_quality_update
		{0xca, 0x01, 0x02, 0x08, 0x80},                                                 // truncated varint inside media_sections_requirement
		{0x0a, 0x03, 0x0a, 0x01, 0x0a},                                                 // truncated room inside join
		{0x0a, 0x0a, 0x12, 0x08, 0x0a, 0x00, 0x22, 0x04, 0xa3, 0x06, 0xa4, 0x07},       // a mismatched group inside a TrackInfo of the participant
		{0x90, 0x01, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00}, // an 11-byte varint
	}
	for i, b := range bad {
		var m livekit.SignalResponse
		err := proto.Unmarshal(b, &m)
		t := ""
		if err != nil {
			t = err.Error()
		}
		line("resp-bad", fmt.Sprintf("bad-%d", i), hx(b), hs(t))
	}
	// protojson text frames: names protojson does not know are an error
	// (readResponse then stops the read worker); names it knows decode.
	//	json <name> <hex text> <hex error or empty> <hex summary when ok>
	texts := []string{
		`{"foo":1}`,
		`{"join":{"bogus":true}}`,
		`{"join":{"room":{"name":"r","nope":"x"}}}`,
		`{"pongResp":{"lastPingTimestamp":"5","timestamp":"6"}}`,
		`{"pong":"-1"}`,
		`{"subscribedQualityUpdate":{"trackSid":"TR_x"}}`,
		`{"subscribed_quality_update":{"track_sid":"TR_x","subscribedQualities":[{"quality":"HIGH","enabled":true}]}}`,
		`{"dataTrackSubscriberHandles":{"subHandles":{"9":{"trackSid":"DT_9"},"2":{}}}}`,
		`{"refreshToken":"a","join":{}}`,
		"{\n  \"join\": {},\n  \"x\": 1}",
	}
	for i, t := range texts {
		var m livekit.SignalResponse
		err := protojson.Unmarshal([]byte(t), &m)
		e, sum := "", ""
		if err != nil {
			e = err.Error()
		} else {
			sum = summary(&m)
		}
		line("json", fmt.Sprintf("json-%d", i), hs(t), hs(e), hs(sum))
	}
}

func candidatesOut() {
	for _, c := range candidates() {
		line("cand", c.name, hs(trickleJSON(c.c)))
	}
	inputs := []string{
		trickleJSON(candidates()[0].c),
		`{"candidate":"candidate:1 1 udp 1 1.2.3.4 5 typ host","sdpMid":"0","sdpMLineIndex":0,"usernameFragment":"abc"}`,
		`{"Candidate":"x","SDPMID":"2","SdpMLineIndex":3}`,
		`{"candidate":"a","candidate":"b"}`,
		`{"candidate":"a","sdpMid":null,"sdpMLineIndex":null}`,
		`{"candidate":"a","sdpMLineIndex":65536}`,
		`{"candidate":"a","sdpMLineIndex":-1}`,
		`{"candidate":"a","sdpMLineIndex":1.5}`,
		`{"candidate":5}`,
		`{"candidate":"a","extra":[1,2]}`,
		`{"candidate":"a\u00e9\ud800"}`,
		`[]`,
		`null`,
		``,
		`{"candidate":"a"} x`,
		`{"candidate":"a",}`,
	}
	opt := func(s *string) string {
		if s == nil {
			return "-"
		}
		return hs(*s)
	}
	for _, in := range inputs {
		var ci webrtc.ICECandidateInit
		err := json.Unmarshal([]byte(in), &ci)
		ok := "ok"
		if err != nil {
			ok = "err"
		}
		idx := "-"
		if ci.SDPMLineIndex != nil {
			idx = hs(fmt.Sprint(*ci.SDPMLineIndex))
		}
		line("cparse", hs(in), ok, hs(ci.Candidate), opt(ci.SDPMid), idx, opt(ci.UsernameFragment))
	}
}

type nopHandler struct {
	mu   sync.Mutex
	msgs []string
	got  chan struct{}
}

func (h *nopHandler) SetLogger(logger.Logger) {}
func (h *nopHandler) HandleMessage(msg proto.Message) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if r, ok := msg.(*livekit.SignalResponse); ok {
		h.msgs = append(h.msgs, summary(r))
	} else {
		h.msgs = append(h.msgs, fmt.Sprintf("nil %v", msg))
	}
	if h.got != nil {
		select {
		case h.got <- struct{}{}:
		default:
		}
	}
	return nil
}

type closeHandler struct{ closed chan struct{} }

func (c *closeHandler) OnTransportClose() { close(c.closed) }

func newTransport(h *nopHandler, c *closeHandler) signalling.SignalTransport {
	return signalling.NewSignalTransportWebSocket(signalling.SignalTransportWebSocketParams{
		Logger:                 logger.GetLogger(),
		Version:                lksdk.Version,
		Protocol:               lksdk.PROTOCOL,
		Signalling:             signalling.NewSignalling(signalling.SignallingParams{Logger: logger.GetLogger()}),
		SignalTransportHandler: c,
		SignalHandler:          h,
	})
}

var errCaptured = errors.New("captured")

func mask(s string) string {
	return strings.ReplaceAll(s, "os="+runtime.GOOS, "os=GOOS")
}

func urlsOut() {
	inputs := []string{
		"http://h:7880", "https://h", "ws://h/", "wss://h/base/", "http://h//a/../b", "http://h?x=1",
		"localhost:7880", "http://h#frag", "http://h/a%2Fb/", "https://h/base", "wss://h/./x/./", "HTTP://h",
		"http://[::1]:7880/p", "http://user:pw@h/", "http://h/a b", "ws://h:7880/rtc", "",
		// url.Parse failures: each reason as Go words it.
		"http://exa mple.com", "http://h:port", "http://h\x01", "http://[::1", "://x", "http://h/%zz",
		"http://h/a?b#c%zz", "http://[zz]", "http://[1.2.3.4]", "http://h:1:2", "ws://h:1:2", "http://a[b]",
		"http://[fe80::1%25]", "http://[::1]x", "http://u ser@h", "http://us%zzer@h", "http://h%41",
		"http://[::1%25%zz]", "http://[1:2:3:4:5:6:7:8:9]", "http://[::ffff:1.2.3.256]", "http://[1::2::3]",
		"1http://h", "http://[1:2]", "http://[12345::]", "http://[::1.2.3]", "http://[%31::]", "wss://h:99999999999999999999",
		"http://[1:2:3:4:5:6:7:8]:80/x", "http://h\x7f", "http://\u00e9.example/", "http://[::1]:", "http://h%c3%a9/",
	}
	var captured string
	websocket.DefaultDialer.Proxy = func(req *http.Request) (*url.URL, error) {
		u := *req.URL
		if u.Scheme == "http" {
			u.Scheme = "ws"
		} else {
			u.Scheme = "wss"
		}
		captured = u.String()
		return nil, errCaptured
	}
	sig := signalling.NewSignalling(signalling.SignallingParams{Logger: logger.GetLogger()})
	for _, in := range inputs {
		for _, form := range []string{"join", "resume", "resume-nosid", "validate", "validate-after-resume"} {
			captured = ""
			var res string
			switch form {
			case "validate", "validate-after-resume":
				// After a failed resume, engine.go resumeConnection calls
				// validate with getConnectParams() (Reconnect false) and the
				// participant's SID.
				sid := ""
				if form == "validate-after-resume" {
					sid = "PA_abc"
				}
				req, err := sig.HTTPRequestForValidate(context.Background(), lksdk.Version, lksdk.PROTOCOL, in, "tok", &signalling.ConnectParams{AutoSubscribe: true}, sid)
				if err != nil {
					res = "!" + err.Error()
				} else {
					res = req.URL.String()
				}
			default:
				tr := newTransport(&nopHandler{}, &closeHandler{closed: make(chan struct{})})
				var err error
				switch form {
				case "join":
					err = tr.Join(context.Background(), in, "tok", signalling.ConnectParams{AutoSubscribe: true}, nil, webrtc.SessionDescription{})
				case "resume":
					err = tr.Reconnect(context.Background(), in, "tok", signalling.ConnectParams{AutoSubscribe: true}, "PA_abc")
				case "resume-nosid":
					err = tr.Reconnect(context.Background(), in, "tok", signalling.ConnectParams{AutoSubscribe: true}, "")
				}
				if errors.Is(err, errCaptured) {
					res = captured
				} else {
					res = "!" + err.Error()
				}
			}
			line("url", form, hs(in), hs(mask(res)))
		}
	}
	websocket.DefaultDialer.Proxy = http.ProxyFromEnvironment
}

// ---------------------------------------------------------------- fakes

func readHead(br *bufio.Reader) ([]byte, error) {
	var head []byte
	for {
		l, err := br.ReadBytes('\n')
		head = append(head, l...)
		if err != nil {
			return head, err
		}
		if string(l) == "\r\n" {
			return head, nil
		}
	}
}

func headerValue(head []byte, name string) string {
	for _, l := range strings.Split(string(head), "\r\n") {
		if i := strings.IndexByte(l, ':'); i > 0 && strings.EqualFold(l[:i], name) {
			return strings.TrimSpace(l[i+1:])
		}
	}
	return ""
}

// acceptKey is the Sec-WebSocket-Accept gorilla's own Upgrader answers the
// key with: the fake servers below write their handshakes by hand, and the
// value has to be the one the dialer checks.
func acceptKey(key string) string {
	r, err := http.NewRequest(http.MethodGet, "http://127.0.0.1/", nil)
	if err != nil {
		panic(err)
	}
	r.Header.Set("Connection", "Upgrade")
	r.Header.Set("Upgrade", "websocket")
	r.Header.Set("Sec-WebSocket-Version", "13")
	r.Header.Set("Sec-WebSocket-Key", key)
	ours, theirs := net.Pipe()
	go func() {
		up := websocket.Upgrader{CheckOrigin: func(*http.Request) bool { return true }}
		if c, err := up.Upgrade(hijacked{conn: theirs, header: http.Header{}}, r, nil); err == nil {
			_ = c.Close()
		}
		_ = theirs.Close()
	}()
	head, err := readHead(bufio.NewReader(ours))
	_ = ours.Close()
	if err != nil {
		panic(err)
	}
	return headerValue(head, "Sec-WebSocket-Accept")
}

// hijacked is the ResponseWriter the Upgrader needs: one it can take the
// connection from.
type hijacked struct {
	conn   net.Conn
	header http.Header
}

func (h hijacked) Header() http.Header         { return h.header }
func (h hijacked) Write(b []byte) (int, error) { return h.conn.Write(b) }
func (h hijacked) WriteHeader(int)             {}
func (h hijacked) Hijack() (net.Conn, *bufio.ReadWriter, error) {
	return h.conn, bufio.NewReadWriter(bufio.NewReader(h.conn), bufio.NewWriter(h.conn)), nil
}

// A server frame: FIN and opcode, unmasked.
func frame(fin bool, op byte, payload []byte) []byte {
	b := op
	if fin {
		b |= 0x80
	}
	out := []byte{b}
	switch n := len(payload); {
	case n < 126:
		out = append(out, byte(n))
	case n < 65536:
		out = append(out, 126, byte(n>>8), byte(n))
	default:
		out = append(out, 127)
		var l [8]byte
		binary.BigEndian.PutUint64(l[:], uint64(n))
		out = append(out, l[:]...)
	}
	return append(out, payload...)
}

// Reads one client frame and returns "fin rsv op masked payload" with the
// payload unmasked.
func readFrame(br *bufio.Reader) (string, error) {
	var h [2]byte
	if _, err := io.ReadFull(br, h[:]); err != nil {
		return "", err
	}
	n := uint64(h[1] & 0x7f)
	switch n {
	case 126:
		var l [2]byte
		if _, err := io.ReadFull(br, l[:]); err != nil {
			return "", err
		}
		n = uint64(binary.BigEndian.Uint16(l[:]))
	case 127:
		var l [8]byte
		if _, err := io.ReadFull(br, l[:]); err != nil {
			return "", err
		}
		n = binary.BigEndian.Uint64(l[:])
	}
	var key [4]byte
	masked := h[1]&0x80 != 0
	if masked {
		if _, err := io.ReadFull(br, key[:]); err != nil {
			return "", err
		}
	}
	p := make([]byte, n)
	if _, err := io.ReadFull(br, p); err != nil {
		return "", err
	}
	if masked {
		for i := range p {
			p[i] ^= key[i%4]
		}
	}
	return fmt.Sprintf("frame fin=%d rsv=%d op=%d masked=%t payload=%s", h[0]>>7, (h[0]>>4)&7, h[0]&0x0f, masked, hex.EncodeToString(p)), nil
}

type step struct {
	kind string // head-reply, send, read-frame, read-eof, sleep, close, read-head
	arg  []byte
}

// The fake LiveKit of one scenario: it runs `steps` on the first accepted
// connection and records what it read.
func runFake(ln net.Listener, steps []step, got *[]string, done chan struct{}) {
	defer close(done)
	c, err := ln.Accept()
	if err != nil {
		return
	}
	defer c.Close()
	br := bufio.NewReader(c)
	var key string
	for _, s := range steps {
		switch s.kind {
		case "read-head":
			head, err := readHead(br)
			key = headerValue(head, "Sec-WebSocket-Key")
			*got = append(*got, "head "+string(head))
			if err != nil {
				return
			}
		case "reply":
			// ACCEPT in the reply stands for the accept key of the
			// request's Sec-WebSocket-Key.
			b := bytes.ReplaceAll(s.arg, []byte("ACCEPT"), []byte(acceptKey(key)))
			if _, err := c.Write(b); err != nil {
				return
			}
		case "read-frame":
			f, err := readFrame(br)
			if err != nil {
				*got = append(*got, "read-error")
				return
			}
			*got = append(*got, f)
		case "read-eof":
			c.SetReadDeadline(time.Now().Add(3 * time.Second))
			_, err := br.ReadByte()
			if err == io.EOF {
				*got = append(*got, "eof")
			} else {
				*got = append(*got, fmt.Sprintf("not-eof %v", err))
			}
		case "sleep":
			time.Sleep(time.Duration(s.arg[0]) * 10 * time.Millisecond)
		case "close":
			return
		}
	}
}

func joinFrame() []byte {
	b := mustMarshal(&livekit.SignalResponse{Message: &livekit.SignalResponse_Join{Join: &livekit.JoinResponse{
		Room: &livekit.Room{Sid: "RM_1", Name: "voice:ch1"}, Participant: &livekit.ParticipantInfo{Sid: "PA_bot", Identity: "music-bot"},
		SubscriberPrimary: true, FastPublish: true, PingTimeout: 15, PingInterval: 5,
	}}})
	return frame(true, 2, b)
}

const upgradeOK = "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ACCEPT\r\n\r\n"

func wsScenarios() {
	refresh, _ := protojson.Marshal(&livekit.SignalResponse{Message: &livekit.SignalResponse_RefreshToken{RefreshToken: "tok2"}})
	speakers := mustMarshal(&livekit.SignalResponse{Message: &livekit.SignalResponse_SpeakersChanged{SpeakersChanged: &livekit.SpeakersChanged{Speakers: []*livekit.SpeakerInfo{{Sid: "PA_h", Level: 0.25, Active: true}}}}})
	closeMsg := append([]byte{0x03, 0xe8}, []byte("bye")...)
	type scenario struct {
		name       string
		token      string
		deadlineMs int
		steps      []step
		// after the first message: messages to wait for, then the leave
		afterMsgs int
		send      []proto.Message
	}
	leave := &livekit.SignalRequest{Message: &livekit.SignalRequest_Leave{Leave: &livekit.LeaveRequest{Reason: livekit.DisconnectReason_CLIENT_INITIATED}}}
	bigOffer := &livekit.SignalRequest{Message: &livekit.SignalRequest_Offer{Offer: &livekit.SessionDescription{Type: "offer", Sdp: strings.Repeat("a=x\r\n", 1640)}}}
	exact := &livekit.SignalRequest{Message: &livekit.SignalRequest_Offer{Offer: &livekit.SessionDescription{Type: "offer", Sdp: strings.Repeat("y", 4096-14)}}}
	b := func(s string) []byte { return []byte(s) }
	scenarios := []scenario{
		{name: "ok", token: "tok.en/+=", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), joinFrame()...)},
			{"reply", frame(true, 9, b("p1"))},
			{"read-frame", nil},
			{"reply", frame(true, 1, refresh)},
			{"reply", frame(false, 2, speakers[:3])},
			{"reply", frame(true, 9, nil)},
			{"read-frame", nil},
			{"reply", frame(true, 0, speakers[3:])},
			{"reply", frame(true, 10, b("unsolicited"))},
			{"read-frame", nil},
			{"reply", frame(true, 8, closeMsg)},
			{"read-frame", nil},
			{"close", nil},
		}, afterMsgs: 2, send: []proto.Message{leave}},
		// Messages over gorilla's 4096-byte write buffer go out in frames.
		{name: "big-send", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), joinFrame()...)},
			{"read-frame", nil},
			{"read-frame", nil},
			{"read-frame", nil},
			{"read-frame", nil},
			{"read-frame", nil},
			{"close", nil},
		}, send: []proto.Message{bigOffer, exact}},
		// Protocol errors: gorilla answers with a 1002 close and stops.
		{name: "masked-from-server", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(append(b(upgradeOK), joinFrame()...), 0x82, 0x81, 1, 2, 3, 4, 0x41)},
			{"read-frame", nil},
			{"close", nil},
		}},
		{name: "bad-close-code", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(append(b(upgradeOK), joinFrame()...), frame(true, 8, []byte{0x03, 0xee})...)},
			{"read-frame", nil},
			{"close", nil},
		}},
		{name: "rsv-and-opcode", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(append(b(upgradeOK), joinFrame()...), 0xf3, 0x00)},
			{"read-frame", nil},
			{"close", nil},
		}},
		{name: "close-one-byte-and-ping-long", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), joinFrame()...)},
			{"reply", frame(true, 9, bytes.Repeat([]byte{'p'}, 125))},
			{"read-frame", nil},
			{"reply", frame(true, 8, []byte{0x03})},
			{"read-frame", nil},
			{"close", nil},
		}},
		{name: "close-bad-utf8", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(append(b(upgradeOK), joinFrame()...), frame(true, 8, []byte{0x03, 0xe8, 0xff})...)},
			{"read-frame", nil},
			{"close", nil},
		}},
		{name: "data-before-fin", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(append(append(b(upgradeOK), joinFrame()...), frame(false, 2, []byte{0x82})...), frame(true, 2, []byte{0x01})...)},
			{"read-frame", nil},
			{"close", nil},
		}},
		// The 101 and the first frame arrive apart; a close with no status.
		{name: "split-close-nostatus", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", b(upgradeOK)},
			{"sleep", []byte{5}},
			{"reply", joinFrame()},
			{"reply", frame(true, 8, nil)},
			{"read-frame", nil},
			{"close", nil},
		}},
		// The server goes away without a close frame.
		{name: "eof-after-join", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), joinFrame()...)},
			{"close", nil},
		}},
		// A 1 KiB+ and a 64 KiB+ message (16- and 64-bit lengths).
		{name: "long-frames", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), frame(true, 2, mustMarshal(&livekit.SignalResponse{Message: &livekit.SignalResponse_RefreshToken{RefreshToken: strings.Repeat("a", 1000)}}))...)},
			{"reply", frame(true, 2, mustMarshal(&livekit.SignalResponse{Message: &livekit.SignalResponse_RefreshToken{RefreshToken: strings.Repeat("b", 70000)}}))},
			{"reply", frame(true, 8, []byte{0x03, 0xe9})},
			{"read-frame", nil},
			{"close", nil},
		}, afterMsgs: 1},
		// The first frame does not decode: the join fails.
		{name: "first-frame-bad", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), frame(true, 2, []byte{0x0a, 0x05})...)},
			{"read-eof", nil},
		}},
		// The first frame is protojson text.
		{name: "first-frame-text", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), frame(true, 1, mustJSON(&livekit.SignalResponse{Message: &livekit.SignalResponse_Join{Join: &livekit.JoinResponse{Room: &livekit.Room{Name: "txt"}, SubscriberPrimary: true}}}))...)},
			{"close", nil},
		}},
		{name: "status-401", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", b("HTTP/1.1 401 Unauthorized\r\nContent-Length: 13\r\n\r\ninvalid token")},
			{"read-eof", nil},
		}},
		{name: "no-upgrade-header", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", b("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ACCEPT\r\n\r\n")},
			{"read-eof", nil},
		}},
		{name: "no-connection-header", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", b("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: ACCEPT\r\n\r\n")},
			{"read-eof", nil},
		}},
		{name: "bad-accept", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", b("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: AAAAAAAAAAAAAAAAAAAAAAAAAAA=\r\n\r\n")},
			{"read-eof", nil},
		}},
		// Token lists and case: still a valid upgrade.
		{name: "token-lists", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(b("HTTP/1.1 101 OK\r\nupgrade: WebSocket\r\nconnection: keep-alive, UPGRADE\r\nsec-websocket-accept: ACCEPT\r\n\r\n"), joinFrame()...)},
			{"close", nil},
		}},
		// No answer to the upgrade within the context's deadline.
		{name: "silent-deadline", token: "t", deadlineMs: 300, steps: []step{
			{"read-head", nil},
			{"sleep", []byte{60}},
		}},
		// A data frame that claims 2^40 bytes and brings three: gorilla
		// reads the payload as it comes, so the end of the connection is
		// an unexpected EOF, not an allocation of the claimed length.
		{name: "huge-length-eof", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), 0x82, 0x7f, 0, 0, 1, 0, 0, 0, 0, 0, 'a', 'b', 'c')},
			{"close", nil},
		}},
		// The same after the join, in the read worker, then a second
		// fragment that would overflow the message length.
		{name: "huge-length-after-join", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(append(b(upgradeOK), joinFrame()...), 0x82, 0x7f, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 'a')},
			{"close", nil},
		}},
		// A 64-bit length with the top bit set.
		{name: "length-top-bit", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), 0x82, 0x7f, 0x80, 0, 0, 0, 0, 0, 0, 0)},
			{"read-eof", nil},
		}},
		// Two fragments whose lengths add up past 2^63.
		{name: "length-sum-overflow", token: "t", steps: []step{
			{"read-head", nil},
			{"reply", append(append(b(upgradeOK), 0x02, 0x01, 'x'), 0x80, 0x7f, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff)},
			{"read-eof", nil},
		}},
		// Header values: Request.Write turns CR and LF into spaces and trims.
		{name: "token-empty", token: "", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), joinFrame()...)},
			{"close", nil},
		}},
		{name: "token-crlf", token: " a\r\nb\t", steps: []step{
			{"read-head", nil},
			{"reply", append(b(upgradeOK), joinFrame()...)},
			{"close", nil},
		}},
	}
	for _, sc := range scenarios {
		ln, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			panic(err)
		}
		port := fmt.Sprint(ln.Addr().(*net.TCPAddr).Port)
		var got []string
		done := make(chan struct{})
		go runFake(ln, sc.steps, &got, done)
		h := &nopHandler{got: make(chan struct{}, 16)}
		ch := &closeHandler{closed: make(chan struct{})}
		tr := newTransport(h, ch)
		ctx := context.Background()
		var cancel context.CancelFunc = func() {}
		if sc.deadlineMs > 0 {
			ctx, cancel = context.WithTimeout(ctx, time.Duration(sc.deadlineMs)*time.Millisecond)
		}
		u := "http://127.0.0.1:" + port
		err = tr.Join(ctx, u, sc.token, signalling.ConnectParams{AutoSubscribe: true}, nil, webrtc.SessionDescription{})
		cancel()
		result := ""
		if err != nil {
			result = err.Error()
			// engine.go cleanupConnection after a failed join.
			tr.Close()
		} else {
			<-h.got
			tr.Start()
			for i := 0; i < sc.afterMsgs; i++ {
				select {
				case <-h.got:
				case <-time.After(5 * time.Second):
					panic("no message in " + sc.name)
				}
			}
			for _, m := range sc.send {
				if err := tr.SendMessage(m); err != nil {
					panic(err)
				}
			}
			select {
			case <-ch.closed:
			case <-time.After(5 * time.Second):
				// The fake's script ended without closing: Close() it.
				tr.Close()
			}
		}
		<-done
		ln.Close()
		line("ws", sc.name, hs(strings.ReplaceAll(u, port, "PORT")), fmt.Sprint(sc.deadlineMs), hs(sc.token))
		for _, s := range sc.steps {
			line("ws-step", s.kind, hx(s.arg))
		}
		for _, g := range got {
			g = strings.ReplaceAll(g, port, "PORT")
			if strings.HasPrefix(g, "head ") {
				k := headerValue([]byte(g), "Sec-WebSocket-Key")
				g = strings.ReplaceAll(g, k, "KEY")
			}
			line("ws-got", hs(mask(g)))
		}
		h.mu.Lock()
		for _, m := range h.msgs {
			line("ws-msg", hs(m))
		}
		h.mu.Unlock()
		line("ws-result", hs(strings.ReplaceAll(result, port, "PORT")))
		line("ws-end")
	}
}

func mustJSON(m proto.Message) []byte {
	b, err := protojson.Marshal(m)
	if err != nil {
		panic(err)
	}
	return b
}

// ---------------------------------------------------------------- validate

func validateScenarios() {
	type scenario struct {
		name   string
		reply  string
		close  bool
		silent bool
		url    string // empty: the fake's URL
		token  string // empty: "tok"
	}
	scenarios := []scenario{
		{name: "200", reply: "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok"},
		{name: "401", reply: "HTTP/1.1 401 Unauthorized\r\nContent-Length: 13\r\n\r\ninvalid token"},
		{name: "404", reply: "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\n\r\nnope"},
		{name: "503", reply: "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 4\r\n\r\nbusy"},
		{name: "500", reply: "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\n\r\nboom"},
		{name: "403-empty", reply: "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"},
		{name: "401-broken", reply: "HTTP/1.1 401 Unauthorized\r\nContent-Length: 50\r\n\r\npartial", close: true},
		{name: "503-broken", reply: "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 50\r\n\r\npartial", close: true},
		{name: "500-broken", reply: "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 50\r\n\r\npartial", close: true},
		{name: "500-chunked", reply: "HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"},
		{name: "500-close-delimited", reply: "HTTP/1.1 500 Internal Server Error\r\n\r\nuntil close", close: true},
		{name: "garbage", reply: "NOT HTTP\r\n\r\n", close: true},
		{name: "silent", silent: true},
		{name: "refused", url: "http://127.0.0.1:CLOSED"},
		{name: "no-host", url: "localhost:7880"},
		{name: "empty-url", url: ""},
		// A token with a newline: the WebSocket upgrade writes it with a
		// space (Request.Write), net/http's Transport refuses it.
		{name: "token-newline", reply: "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok", token: "a\nb"},
	}
	for _, sc := range scenarios {
		ln, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			panic(err)
		}
		port := fmt.Sprint(ln.Addr().(*net.TCPAddr).Port)
		u := "http://127.0.0.1:" + port
		closedPort := ""
		if sc.url != "" || sc.name == "empty-url" {
			u = sc.url
			if strings.Contains(u, "CLOSED") {
				l2, _ := net.Listen("tcp", "127.0.0.1:0")
				closedPort = fmt.Sprint(l2.Addr().(*net.TCPAddr).Port)
				l2.Close()
				u = strings.ReplaceAll(u, "CLOSED", closedPort)
			}
		}
		var mu sync.Mutex
		var heads []string
		stop := make(chan struct{})
		go func() {
			for {
				c, err := ln.Accept()
				if err != nil {
					return
				}
				go func(c net.Conn) {
					defer c.Close()
					br := bufio.NewReader(c)
					for {
						head, err := readHead(br)
						if err != nil {
							return
						}
						if strings.HasPrefix(string(head), "GET /rtc/validate") {
							mu.Lock()
							heads = append(heads, string(head))
							mu.Unlock()
							if sc.silent {
								<-stop
								return
							}
							c.Write([]byte(sc.reply))
							if sc.close {
								return
							}
						} else {
							c.Write([]byte("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"))
						}
					}
				}(c)
			}
		}()
		token := sc.token
		if token == "" {
			token = "tok"
		}
		r := lksdk.NewRoom(lksdk.NewRoomCallback())
		err = r.JoinWithContextAndToken(context.Background(), u, token, lksdk.WithConnectTimeout(10*time.Second))
		close(stop)
		ln.Close()
		text := ""
		if err != nil {
			text = err.Error()
		}
		msk := func(s string) string {
			if closedPort != "" {
				s = strings.ReplaceAll(s, closedPort, "CLOSED")
			}
			return mask(strings.ReplaceAll(s, port, "PORT"))
		}
		dl, cn := "0", "0"
		if errors.Is(err, context.DeadlineExceeded) {
			dl = "1"
		}
		if errors.Is(err, context.Canceled) {
			cn = "1"
		}
		line("val", sc.name, hs(msk(u)), hs(msk(text)), dl, cn, hs(token))
		c, s := "0", "0"
		if sc.close {
			c = "1"
		}
		if sc.silent {
			s = "1"
		}
		line("val-reply", hs(sc.reply), c, s)
		mu.Lock()
		for _, h := range heads {
			line("val-got", hs(msk(h)))
		}
		mu.Unlock()
		line("val-end")
	}
}

// ---------------------------------------------------------------- proxy

// proxy <scenario> <hex proxy URL> <hex dial URL> ; proxy-got lines ; proxy-result ; proxy-end
func proxyScenarios() {
	type scenario struct {
		name   string
		user   string
		status string
	}
	for _, sc := range []scenario{
		{name: "connect", status: "HTTP/1.1 200 Connection established\r\n\r\n"},
		{name: "connect-auth", user: "user:pa%20ss@", status: "HTTP/1.1 200 OK\r\nX-Proxy: 1\r\n\r\n"},
		{name: "connect-user-only", user: "user@", status: "HTTP/1.1 200 OK\r\n\r\n"},
		{name: "connect-407", status: "HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n"},
	} {
		ln, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			panic(err)
		}
		port := fmt.Sprint(ln.Addr().(*net.TCPAddr).Port)
		var got []string
		done := make(chan struct{})
		go func() {
			defer close(done)
			c, err := ln.Accept()
			if err != nil {
				return
			}
			defer c.Close()
			br := bufio.NewReader(c)
			head, err := readHead(br)
			got = append(got, "connect "+string(head))
			if err != nil {
				return
			}
			c.Write([]byte(sc.status))
			if !strings.Contains(sc.status, " 200 ") {
				io.Copy(io.Discard, br)
				return
			}
			head, err = readHead(br)
			k := headerValue(head, "Sec-WebSocket-Key")
			got = append(got, "head "+strings.ReplaceAll(string(head), k, "KEY"))
			if err != nil {
				return
			}
			c.Write(append([]byte(strings.ReplaceAll(upgradeOK, "ACCEPT", acceptKey(k))), joinFrame()...))
			io.Copy(io.Discard, br)
		}()
		proxyURL := "http://" + sc.user + "127.0.0.1:" + port
		dialURL := "ws://lk.test:7880"
		cctx, ccancel := context.WithTimeout(context.Background(), 30*time.Second)
		cmd := exec.CommandContext(cctx, os.Args[0], "child-proxy", dialURL)
		// Windows names are case-insensitive: drop every proxy variable,
		// then set the one this scenario uses.
		var env []string
		for _, kv := range os.Environ() {
			k := strings.ToUpper(strings.SplitN(kv, "=", 2)[0])
			if k == "HTTP_PROXY" || k == "HTTPS_PROXY" || k == "NO_PROXY" || k == "REQUEST_METHOD" {
				continue
			}
			env = append(env, kv)
		}
		cmd.Env = append(env, "HTTP_PROXY="+proxyURL)
		out, err := cmd.Output()
		ccancel()
		if err != nil {
			panic(fmt.Sprint(err, string(out)))
		}
		<-done
		ln.Close()
		line("proxy", sc.name, hs(strings.ReplaceAll(proxyURL, port, "PORT")), hs(dialURL), hs(sc.status))
		for _, g := range got {
			line("proxy-got", hs(mask(g)))
		}
		line("proxy-result", hs(strings.TrimSpace(string(out))))
		line("proxy-end")
	}
}

func childProxy(dialURL string) {
	h := &nopHandler{got: make(chan struct{}, 4)}
	tr := newTransport(h, &closeHandler{closed: make(chan struct{})})
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	err := tr.Join(ctx, dialURL, "tok", signalling.ConnectParams{AutoSubscribe: true}, nil, webrtc.SessionDescription{})
	if err != nil {
		fmt.Println("error " + err.Error())
		return
	}
	tr.Close()
	h.mu.Lock()
	fmt.Println("ok " + strings.ReplaceAll(h.msgs[0], "\n", "|"))
	h.mu.Unlock()
}

// ---------------------------------------------------------------- socks

// The address gorilla dials for a proxy URL (http.ProxyURL), and the
// join's error when that dial fails with "recorded":
//
//	proxy-addr <hex proxy URL> <hex address dialed or empty> <hex error>
func proxyAddrs() {
	for _, pu := range []string{
		"socks5://h", "socks5h://h", "socks5://h:9", "socks5://[::1]", "socks5://h:", "socks5://u:p@h",
		"socks5://1.2.3.4", "http://h", "https://h", "http://h:3128", "http://[::1]", "http://h:", "https://u:p@h:8443",
	} {
		u, err := url.Parse(pu)
		if err != nil {
			panic(err)
		}
		var dialed string
		websocket.DefaultDialer.NetDialContext = func(ctx context.Context, network, addr string) (net.Conn, error) {
			dialed = addr
			return nil, errors.New("recorded")
		}
		websocket.DefaultDialer.Proxy = http.ProxyURL(u)
		tr := newTransport(&nopHandler{}, &closeHandler{closed: make(chan struct{})})
		err = tr.Join(context.Background(), "http://lk.test:7880", "tok", signalling.ConnectParams{AutoSubscribe: true}, nil, webrtc.SessionDescription{})
		line("proxy-addr", hs(pu), hs(dialed), hs(err.Error()))
	}
	websocket.DefaultDialer.NetDialContext = nil
	websocket.DefaultDialer.Proxy = http.ProxyFromEnvironment
}

// The SOCKS5 client of golang.org/x/net/proxy as gorilla reaches it
// (proxyFromURL -> proxy.FromURL), against a scripted fake: what the fake
// read, and the join's result.
//
//	socks <scenario> <hex proxy URL> <hex dial URL>
//	socks-step <read|write|ws|close> <hex arg>   read's arg is the byte count
//	socks-got <hex what was read, or "eof"/"short <hex>">
//	socks-result <hex "ok <summary>" or "error <text>">
//	socks-end
func socksScenarios() {
	type st struct {
		kind string
		arg  []byte
	}
	rd := func(n int) st { return st{"read", []byte{byte(n)}} }
	wr := func(b ...byte) st { return st{"write", b} }
	ok4 := wr(5, 0, 0, 1, 0, 0, 0, 0, 0, 0)
	ws := st{"ws", nil}
	cl := st{"close", nil}
	// CONNECT lk.test:7880 is 5 1 0 3 7 "lk.test" 0x1e 0xc8: 14 bytes. A
	// reply the client stops reading in the middle of is followed by a
	// close, not a read: the reset that follows has an OS-specific text.
	type scenario struct {
		name  string
		user  string
		proxy string // "socks5" or "socks5h"; "closed" dials a closed port
		dial  string
		steps []st
	}
	scenarios := []scenario{
		{name: "noauth", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), ok4, ws}},
		{name: "noauth-socks5h", proxy: "socks5h", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), ok4, ws}},
		{name: "noauth-server-picks-2", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 2), rd(14), ok4, ws}},
		{name: "noauth-server-picks-1", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 1), rd(14), ok4, ws}},
		{name: "auth", user: "user:pw@", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(4), wr(5, 2), rd(9), wr(1, 0), rd(14), ok4, ws}},
		{name: "auth-escaped", user: "us%20er:p%40w@", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(4), wr(5, 2), rd(11), wr(1, 0), rd(14), ok4, ws}},
		{name: "auth-server-picks-0", user: "user:pw@", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(4), wr(5, 0), rd(14), ok4, ws}},
		{name: "user-only", user: "user@", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(4), wr(5, 2), rd(7), wr(1, 0), rd(14), ok4, ws}},
		{name: "auth-fail", user: "user:pw@", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(4), wr(5, 2), rd(9), wr(1, 1), st{"read-eof", nil}}},
		{name: "auth-bad-version", user: "user:pw@", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(4), wr(5, 2), rd(9), wr(2, 0), st{"read-eof", nil}}},
		{name: "auth-empty-user", user: ":pw@", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(4), wr(5, 2), st{"read-eof", nil}}},
		{name: "auth-method-1", user: "user:pw@", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(4), wr(5, 1), st{"read-eof", nil}}},
		{name: "no-acceptable", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0xff), st{"read-eof", nil}}},
		{name: "bad-version", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(4, 0), st{"read-eof", nil}}},
		{name: "reply-refused", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), wr(5, 5, 0, 1, 0, 0, 0, 0, 0, 0), cl}},
		{name: "reply-code-42", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), wr(5, 42, 0, 1, 0, 0, 0, 0, 0, 0), cl}},
		{name: "reply-bad-version", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), wr(4, 0, 0, 1, 0, 0, 0, 0, 0, 0), cl}},
		{name: "reply-reserved", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), wr(5, 0, 1, 1, 0, 0, 0, 0, 0, 0), cl}},
		{name: "reply-addr-type", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), wr(5, 0, 0, 9), st{"read-eof", nil}}},
		{name: "reply-fqdn", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), wr(5, 0, 0, 3, 3, 'a', 'b', 'c', 0, 80), ws}},
		{name: "reply-ipv6", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), wr(5, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 80), ws}},
		{name: "target-ipv4", proxy: "socks5", dial: "http://10.0.0.2:7880", steps: []st{rd(3), wr(5, 0), rd(10), ok4, ws}},
		{name: "target-mapped", proxy: "socks5", dial: "http://[::ffff:10.0.0.2]:7880", steps: []st{rd(3), wr(5, 0), rd(10), ok4, ws}},
		{name: "target-ipv6", proxy: "socks5", dial: "http://[2001:db8::1]:7880", steps: []st{rd(3), wr(5, 0), rd(22), ok4, ws}},
		{name: "target-default-port", proxy: "socks5", dial: "http://lk.test", steps: []st{rd(3), wr(5, 0), rd(14), ok4, ws}},
		{name: "eof-after-greeting", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), cl}},
		{name: "short-method-reply", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5), cl}},
		{name: "short-connect-reply", proxy: "socks5", dial: "http://lk.test:7880", steps: []st{rd(3), wr(5, 0), rd(14), wr(5, 0, 0, 1, 0, 0), cl}},
		{name: "proxy-closed", proxy: "closed", dial: "http://lk.test:7880"},
	}
	for _, sc := range scenarios {
		ln, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			panic(err)
		}
		port := fmt.Sprint(ln.Addr().(*net.TCPAddr).Port)
		scheme := sc.proxy
		if scheme == "closed" {
			scheme = "socks5"
			ln.Close()
		}
		proxyURL := scheme + "://" + sc.user + "127.0.0.1:" + port
		var got []string
		done := make(chan struct{})
		go func() {
			defer close(done)
			if sc.proxy == "closed" {
				return
			}
			c, err := ln.Accept()
			if err != nil {
				return
			}
			defer c.Close()
			br := bufio.NewReader(c)
			for _, s := range sc.steps {
				c.SetReadDeadline(time.Now().Add(3 * time.Second))
				switch s.kind {
				case "read":
					b := make([]byte, int(s.arg[0]))
					n, err := io.ReadFull(br, b)
					if err != nil {
						got = append(got, "short "+hex.EncodeToString(b[:n]))
						return
					}
					got = append(got, hex.EncodeToString(b))
				case "read-eof":
					_, err := br.ReadByte()
					if err == io.EOF {
						got = append(got, "eof")
					} else {
						got = append(got, fmt.Sprintf("not-eof %v", err))
					}
				case "write":
					c.Write(s.arg)
				case "ws":
					head, err := readHead(br)
					k := headerValue(head, "Sec-WebSocket-Key")
					got = append(got, "head "+strings.ReplaceAll(string(head), k, "KEY"))
					if err != nil {
						return
					}
					c.Write(append([]byte(strings.ReplaceAll(upgradeOK, "ACCEPT", acceptKey(k))), joinFrame()...))
					io.Copy(io.Discard, br)
				case "close":
					return
				}
			}
		}()
		u, err := url.Parse(proxyURL)
		if err != nil {
			panic(err)
		}
		websocket.DefaultDialer.Proxy = http.ProxyURL(u)
		h := &nopHandler{got: make(chan struct{}, 4)}
		tr := newTransport(h, &closeHandler{closed: make(chan struct{})})
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		err = tr.Join(ctx, sc.dial, "tok", signalling.ConnectParams{AutoSubscribe: true}, nil, webrtc.SessionDescription{})
		cancel()
		result := ""
		if err != nil {
			result = "error " + err.Error()
		} else {
			tr.Close()
			h.mu.Lock()
			result = "ok " + strings.ReplaceAll(h.msgs[0], "\n", "|")
			h.mu.Unlock()
		}
		tr.Close()
		<-done
		ln.Close()
		websocket.DefaultDialer.Proxy = http.ProxyFromEnvironment
		line("socks", sc.name, hs(strings.ReplaceAll(proxyURL, port, "PORT")), hs(sc.dial))
		for _, s := range sc.steps {
			line("socks-step", s.kind, hx(s.arg))
		}
		for _, g := range got {
			line("socks-got", hs(mask(g)))
		}
		line("socks-result", hs(strings.ReplaceAll(result, port, "PORT")))
		line("socks-end")
	}
}

// ---------------------------------------------------------------- schema

// The protojson names, field numbers and kinds of SignalResponse and of
// every message reachable from it, as Rust source.
func schema() {
	resp := (&livekit.SignalResponse{}).ProtoReflect().Descriptor()
	// Every member of the oneof, so that the decoder knows each member's
	// wire type and validates its contents as proto.Unmarshal does, and so
	// that protojson knows every name Go knows.
	var handled []protoreflect.FieldNumber
	for i := 0; i < resp.Fields().Len(); i++ {
		handled = append(handled, resp.Fields().Get(i).Number())
	}
	var msgs []protoreflect.MessageDescriptor
	idx := map[protoreflect.FullName]int{}
	var enums []protoreflect.EnumDescriptor
	eidx := map[protoreflect.FullName]int{}
	var visit func(m protoreflect.MessageDescriptor)
	visit = func(m protoreflect.MessageDescriptor) {
		if _, ok := idx[m.FullName()]; ok {
			return
		}
		if strings.HasPrefix(string(m.FullName()), "google.protobuf.") {
			panic("well-known type in closure: " + m.FullName())
		}
		idx[m.FullName()] = len(msgs)
		msgs = append(msgs, m)
		fs := m.Fields()
		for i := 0; i < fs.Len(); i++ {
			f := fs.Get(i)
			if f.Message() != nil {
				visit(f.Message())
			}
			if f.Enum() != nil {
				if _, ok := eidx[f.Enum().FullName()]; !ok {
					eidx[f.Enum().FullName()] = len(enums)
					enums = append(enums, f.Enum())
				}
			}
		}
	}
	// Index 0 is SignalResponse itself.
	idx[resp.FullName()] = 0
	msgs = append(msgs, resp)
	for _, n := range handled {
		f := resp.Fields().ByNumber(n)
		if f.Message() != nil {
			visit(f.Message())
		}
	}
	kind := func(f protoreflect.FieldDescriptor) string {
		switch f.Kind() {
		case protoreflect.MessageKind, protoreflect.GroupKind:
			return fmt.Sprintf("K::Message(%d)", idx[f.Message().FullName()])
		case protoreflect.EnumKind:
			return fmt.Sprintf("K::Enum(%d)", eidx[f.Enum().FullName()])
		}
		names := map[protoreflect.Kind]string{
			protoreflect.BoolKind: "Bool", protoreflect.Int32Kind: "Int32", protoreflect.Sint32Kind: "Sint32",
			protoreflect.Uint32Kind: "Uint32", protoreflect.Int64Kind: "Int64", protoreflect.Sint64Kind: "Sint64",
			protoreflect.Uint64Kind: "Uint64", protoreflect.Sfixed32Kind: "Sfixed32", protoreflect.Fixed32Kind: "Fixed32",
			protoreflect.FloatKind: "Float", protoreflect.Sfixed64Kind: "Sfixed64", protoreflect.Fixed64Kind: "Fixed64",
			protoreflect.DoubleKind: "Double", protoreflect.StringKind: "String", protoreflect.BytesKind: "Bytes",
		}
		return "K::" + names[f.Kind()]
	}
	fmt.Println("// Generated by crates/server/tools/lk-signal-vectors.go (`schema`) from")
	fmt.Println("// livekit/protocol v1.53.2's descriptors: SignalResponse and every message")
	fmt.Println("// reachable from it. Do not edit.")
	fmt.Println()
	fmt.Println("use super::proto::{EnumDesc, FieldDesc, Kind as K, MsgDesc};")
	fmt.Println()
	fmt.Println("pub(super) static MESSAGES: &[MsgDesc] = &[")
	for i, m := range msgs {
		fmt.Printf("    // %d\n    MsgDesc {\n        name: %q,\n        map_entry: %t,\n        fields: &[\n", i, m.FullName(), m.IsMapEntry())
		fs := m.Fields()
		for j := 0; j < fs.Len(); j++ {
			f := fs.Get(j)
			oneof := ""
			if od := f.ContainingOneof(); od != nil {
				oneof = string(od.FullName())
			}
			fmt.Printf("            FieldDesc { number: %d, json: %q, proto: %q, kind: %s, repeated: %t, packed: %t, map: %t, oneof: %t, oneof_name: %q },\n",
				f.Number(), f.JSONName(), f.Name(), kind(f), f.Cardinality() == protoreflect.Repeated && !f.IsMap(), f.IsPacked(), f.IsMap(), f.ContainingOneof() != nil, oneof)
		}
		fmt.Println("        ],\n    },")
	}
	fmt.Println("];")
	fmt.Println()
	fmt.Println("pub(super) static ENUMS: &[EnumDesc] = &[")
	for i, e := range enums {
		fmt.Printf("    // %d\n    EnumDesc {\n        name: %q,\n        values: &[", i, e.FullName())
		vs := e.Values()
		for j := 0; j < vs.Len(); j++ {
			v := vs.Get(j)
			fmt.Printf("(%q, %d)", v.Name(), v.Number())
			if j+1 < vs.Len() {
				fmt.Print(", ")
			}
		}
		fmt.Println("],\n    },")
	}
	fmt.Println("];")
}

// A wss server that sends the 101 and one frame, then closes its TCP
// connection without a TLS close_notify: gorilla's ReadMessage after the
// frame. The certificate is made here for "localhost" and trusted through
// DefaultDialer.TLSClientConfig.
//
//	tls-eof <hex first message> <hex error of the second ReadMessage>
func tlsEOF() {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		panic(err)
	}
	tmpl := &x509.Certificate{
		SerialNumber: big.NewInt(1),
		Subject:      pkix.Name{CommonName: "localhost"},
		DNSNames:     []string{"localhost"},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(time.Hour),
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &key.PublicKey, key)
	if err != nil {
		panic(err)
	}
	cert, err := x509.ParseCertificate(der)
	if err != nil {
		panic(err)
	}
	pool := x509.NewCertPool()
	pool.AddCert(cert)
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		panic(err)
	}
	defer ln.Close()
	go func() {
		raw, err := ln.Accept()
		if err != nil {
			return
		}
		c := tls.Server(raw, &tls.Config{Certificates: []tls.Certificate{{Certificate: [][]byte{der}, PrivateKey: key}}})
		br := bufio.NewReader(c)
		head, _ := readHead(br)
		k := headerValue(head, "Sec-WebSocket-Key")
		c.Write([]byte(strings.ReplaceAll(upgradeOK, "ACCEPT", acceptKey(k))))
		c.Write(frame(true, 2, []byte("one")))
		// The TCP connection ends with no close_notify.
		raw.Close()
	}()
	d := *websocket.DefaultDialer
	d.TLSClientConfig = &tls.Config{RootCAs: pool}
	port := fmt.Sprint(ln.Addr().(*net.TCPAddr).Port)
	conn, _, err := d.Dial("wss://localhost:"+port+"/rtc", nil)
	if err != nil {
		panic(err)
	}
	defer conn.Close()
	_, first, err := conn.ReadMessage()
	if err != nil {
		panic(err)
	}
	_, _, err = conn.ReadMessage()
	line("tls-eof", hx(first), hs(err.Error()))
}

// The live check against a real LiveKit server (not part of the vectors):
// `live <http url> <key> <secret> <room>` joins <room> as "music-bot"
// through the SDK's transport, prints every message's summary, sends a
// leave, and prints validate's result for the good token and for a token
// signed with the wrong secret. The Rust side is ws.rs's ignored
// live_livekit_like_go, run in another room; the two outputs are compared
// after masking (the room, the sids, a token in a text).
//
//	live-msg <hex summary>
//	live-validate-ok <hex error or empty>
//	live-validate-bad <hex error> <hex the token sent>
func live(u, key, secret, room string) {
	tok := func(sec string) string {
		at := auth.NewAccessToken(key, sec)
		at.SetIdentity("music-bot").SetValidFor(time.Hour).SetVideoGrant(&auth.VideoGrant{RoomJoin: true, Room: room})
		t, err := at.ToJWT()
		if err != nil {
			panic(err)
		}
		return t
	}
	h := &nopHandler{got: make(chan struct{}, 64)}
	ch := &closeHandler{closed: make(chan struct{})}
	tr := newTransport(h, ch)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	err := tr.Join(ctx, u, tok(secret), signalling.ConnectParams{AutoSubscribe: true}, nil, webrtc.SessionDescription{})
	cancel()
	if err != nil {
		panic(err)
	}
	tr.Start()
	time.Sleep(2 * time.Second)
	leave := &livekit.SignalRequest{Message: &livekit.SignalRequest_Leave{Leave: &livekit.LeaveRequest{Reason: livekit.DisconnectReason_CLIENT_INITIATED}}}
	if err := tr.SendMessage(leave); err != nil {
		panic(err)
	}
	select {
	case <-ch.closed:
	case <-time.After(5 * time.Second):
	}
	tr.Close()
	h.mu.Lock()
	for _, m := range h.msgs {
		line("live-msg", hs(m))
	}
	h.mu.Unlock()
	sig := signalling.NewSignalling(signalling.SignallingParams{Logger: logger.GetLogger()})
	for _, c := range []struct{ name, secret string }{{"live-validate-ok", secret}, {"live-validate-bad", secret + "x"}} {
		t := tok(c.secret)
		req, err := sig.HTTPRequestForValidate(context.Background(), lksdk.Version, lksdk.PROTOCOL, u, t, &signalling.ConnectParams{AutoSubscribe: true}, "")
		if err != nil {
			panic(err)
		}
		// engine.go validate, as RTCEngine runs it.
		resp, err := http.DefaultClient.Do(req)
		text := ""
		if err != nil {
			text = err.Error()
		} else if resp.StatusCode != http.StatusOK {
			switch resp.StatusCode {
			case http.StatusUnauthorized:
				text = "unauthorized: "
			case http.StatusNotFound:
				text = "not found"
			case http.StatusServiceUnavailable:
				text = "unavailable: "
			}
			if resp.StatusCode != http.StatusNotFound {
				if body, err := io.ReadAll(resp.Body); err == nil {
					text += sig.DecodeErrorResponse(body)
				}
			}
			resp.Body.Close()
		}
		line(c.name, hs(text), hs(t))
	}
}

// gorilla's write errors on a real connection (conn.go write, writeFatal):
// after a close frame went out, and after Conn.Close. The connection's
// addresses are masked as LOCAL and REMOTE; an empty field is no error.
//
//	write-err <name> <hex first write> <hex then a message> <hex then a control frame>
func writeErrors() {
	up := websocket.Upgrader{}
	srv := &http.Server{Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		c, err := up.Upgrade(w, r, nil)
		if err != nil {
			return
		}
		for {
			if _, _, err := c.ReadMessage(); err != nil {
				return
			}
		}
	})}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		panic(err)
	}
	go srv.Serve(ln)
	defer srv.Close()
	d := websocket.Dialer{}
	dial := func() *websocket.Conn {
		c, _, err := d.Dial("ws://"+ln.Addr().String()+"/", nil)
		if err != nil {
			panic(err)
		}
		return c
	}
	text := func(c *websocket.Conn, err error) string {
		if err == nil {
			return ""
		}
		s := strings.ReplaceAll(err.Error(), c.LocalAddr().String(), "LOCAL")
		return strings.ReplaceAll(s, c.RemoteAddr().String(), "REMOTE")
	}
	dl := time.Now().Add(time.Second)
	c := dial()
	e0 := c.WriteControl(websocket.CloseMessage, websocket.FormatCloseMessage(1000, ""), dl)
	e1 := c.WriteMessage(websocket.BinaryMessage, []byte("x"))
	e2 := c.WriteControl(websocket.PingMessage, nil, dl)
	line("write-err", "after-close-frame", hs(text(c, e0)), hs(text(c, e1)), hs(text(c, e2)))
	c.Close()
	c = dial()
	c.Close()
	e1 = c.WriteMessage(websocket.BinaryMessage, []byte("x"))
	e2 = c.WriteControl(websocket.CloseMessage, websocket.FormatCloseMessage(1000, ""), dl)
	line("write-err", "after-conn-close", hs(""), hs(text(c, e1)), hs(text(c, e2)))
}

func main() {
	if len(os.Args) > 1 {
		switch os.Args[1] {
		case "child-proxy":
			childProxy(os.Args[2])
			return
		case "schema":
			schema()
			return
		case "live":
			live(os.Args[2], os.Args[3], os.Args[4], os.Args[5])
			return
		}
	}
	requests()
	responsesOut()
	candidatesOut()
	urlsOut()
	wsScenarios()
	validateScenarios()
	proxyScenarios()
	proxyAddrs()
	socksScenarios()
	tlsEOF()
	writeErrors()
}

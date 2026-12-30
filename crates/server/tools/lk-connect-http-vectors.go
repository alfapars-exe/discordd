//go:build ignore

// Writes U12's vectors for crates/server/src/music/handlers.rs: what the
// real handlers.MusicHandler.Play answers when Enqueue fails in
// connectBotToRoom, for the errors getOrCreateBot can return
// (music_bot_service.go:1286-1305 wraps with "livekit connect failed: ",
// music_bot_pipeline.go:80-126 with "livekit connect: " and "publish
// track: "). The SDK's own error values are used.
//
// A line: name, deadline or canceled or neither (errors.Is), whether the
// request was gone, the error text, the status (0: nothing written), the
// body with the request id as it came.
//
// Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-connect-http-vectors.go > ../crates/server/tests/lk_connect_http_go_vectors.txt
package main

import (
	"context"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"

	"github.com/argeinfina/hichat/handlers"
	"github.com/argeinfina/hichat/models"
	"github.com/argeinfina/hichat/pkg"
	"github.com/argeinfina/hichat/services"
	lksdk "github.com/livekit/server-sdk-go/v2"
)

type perms struct{}

func (perms) ResolveChannelPermissions(context.Context, string, string) (models.Permission, error) {
	return models.PermSpeak | models.PermViewChannel, nil
}
func (perms) ResolveChannelPermissionsBulk(context.Context, string, []string) (map[string]models.Permission, error) {
	return nil, nil
}

type music struct {
	services.MusicBotService
	err    error
	before func()
}

func (m music) Enqueue(context.Context, string, string, string) ([]models.MusicTrack, error) {
	m.before()
	return nil, m.err
}

type recorder struct {
	*httptest.ResponseRecorder
	wrote bool
}

func (r *recorder) WriteHeader(c int)           { r.wrote = true; r.ResponseRecorder.WriteHeader(c) }
func (r *recorder) Write(b []byte) (int, error) { r.wrote = true; return r.ResponseRecorder.Write(b) }

func main() {
	slog.SetDefault(slog.New(slog.NewTextHandler(io.Discard, nil)))
	connect := func(e error) error {
		return fmt.Errorf("livekit connect failed: %w", fmt.Errorf("livekit connect: %w", e))
	}
	publish := func(e error) error {
		return fmt.Errorf("livekit connect failed: %w", fmt.Errorf("publish track: %w", e))
	}
	cases := []struct {
		name string
		gone bool
		err  error
	}{
		{"join-deadline", false, connect(context.DeadlineExceeded)},
		{"join-deadline-gone", true, connect(context.DeadlineExceeded)},
		{"join-canceled", false, connect(context.Canceled)},
		{"join-canceled-gone", true, connect(context.Canceled)},
		{"join-timeout", false, connect(lksdk.ErrConnectionTimeout)},
		{"join-text-like-deadline", false, connect(errors.New("dial tcp: context deadline exceeded"))},
		{"join-refused", false, connect(errors.New("unauthorized: invalid token"))},
		{"publish-timeout", false, publish(lksdk.ErrTrackPublishTimeout)},
		{"publish-no-connection", false, publish(lksdk.ErrNoPeerConnection)},
		{"lookup-deadline", false, fmt.Errorf("livekit connect failed: %w", fmt.Errorf("livekit instance lookup: %w",
			fmt.Errorf("failed to get livekit instance by server: %w", context.DeadlineExceeded)))},
		{"lookup-not-found", false, fmt.Errorf("livekit connect failed: %w", fmt.Errorf("livekit instance lookup: %w", pkg.ErrNotFound))},
		{"no-key-source", false, fmt.Errorf("livekit connect failed: %w", errors.New("music room E2EE key source is unavailable"))},
		{"access-forbidden", false, fmt.Errorf("livekit connect failed: %w", pkg.ErrForbidden)},
		{"access-unauthorized", false, fmt.Errorf("livekit connect failed: %w", pkg.ErrUnauthorized)},
		{"access-not-found", false, fmt.Errorf("livekit connect failed: %w", pkg.ErrNotFound)},
	}
	for _, c := range cases {
		ctx, cancel := context.WithCancel(context.WithValue(context.Background(), handlers.UserContextKey, &models.User{ID: "u"}))
		before := func() {}
		if c.gone {
			before = cancel
		}
		h := handlers.NewMusicHandler(music{err: c.err, before: before}, perms{}, nil)
		r := httptest.NewRequest(http.MethodPost, "/", strings.NewReader(`{"url":"https://www.youtube.com/watch?v=x"}`)).WithContext(ctx)
		r.SetPathValue("serverId", "s")
		r.SetPathValue("channelId", "c")
		w := &recorder{ResponseRecorder: httptest.NewRecorder()}
		h.Play(w, r)
		kind := "-"
		if errors.Is(c.err, context.DeadlineExceeded) {
			kind = "deadline"
		} else if errors.Is(c.err, context.Canceled) {
			kind = "canceled"
		}
		status := 0
		if w.wrote {
			status = w.Code
		}
		fmt.Printf("%s\t%s\t%v\t%s\t%d\t%s\n", c.name, kind, c.gone, c.err, status, strings.TrimSpace(w.Body.String()))
		cancel()
	}
}

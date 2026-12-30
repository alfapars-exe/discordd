//go:build ignore

// How playTrack's reaper (services/music_bot_pipeline.go:638-673) reports the
// two tools: Wait on yt-dlp, then on ffmpeg, the context cancelled when the
// grace is over or before. The child is this program again, which does what
// the script in the line says; the Rust test gives it to a shell. The answers
// differ between the systems (a process that ended but was not waited for takes a
// signal on Linux and refuses it on Windows), so run it on both:
//
//	cd server
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/reap-vectors.go > ../crates/server/tests/reap_go_vectors_windows.txt
//	GOOS=linux go build -o <file> ../crates/server/tools/reap-vectors.go    and there > ..._linux.txt
//
// A line: name|grace ms|pause before the reaper, ms|yt script|ff script|yt error|ff error|whole seconds
package main

import (
	"bytes"
	"context"
	"fmt"
	"os"
	"os/exec"
	"runtime"
	"strings"
	"time"
)

const held = "sleep 20 &"

var linux = [][5]string{
	{"both clean", "3000", "0", "true", "true"},
	{"both fail", "3000", "0", "exit 1", "exit 187"},
	{"yt pipe held", "3000", "0", held, "true"},
	{"yt pipe held, ffmpeg fails", "3000", "0", held, "exit 1"},
	{"yt killed, pipe held", "3000", "0", held + " kill -KILL $$", "true"},
	{"ffmpeg pipe held", "3000", "0", "true", held},
	{"both pipes held", "3000", "0", held, held},
	{"yt hangs", "3000", "0", "exec sleep 20", "true"},
	{"ffmpeg hangs", "3000", "0", "true", "exec sleep 20"},
	{"cancelled, both gone", "0", "500", "true", "true"},
	{"cancelled, both failed", "0", "500", "exit 1", "exit 1"},
	{"cancelled, both hang", "0", "500", "exec sleep 20", "exec sleep 20"},
	{"cancelled, yt pipe held", "0", "500", held, "true"},
}

var windows = [][5]string{
	{"both clean", "3000", "0", "exit 0", "exit 0"},
	{"both fail", "3000", "0", "exit 1", "exit 187"},
	{"cancelled, both gone", "0", "1500", "exit 0", "exit 0"},
	{"cancelled, both failed", "0", "1500", "exit 1", "exit 1"},
}

// child does what the few scripts above do in a shell.
func child(script string) {
	if script == held || strings.HasPrefix(script, held+" ") {
		// Left behind, with our stderr open.
		sleeper := exec.Command(os.Args[0], "child", "exec sleep 20")
		sleeper.Stderr = os.Stderr
		if err := sleeper.Start(); err != nil {
			panic(err)
		}
		script = strings.TrimPrefix(strings.TrimPrefix(script, held), " ")
	}
	switch script {
	case "", "true":
	case "exec sleep 20":
		time.Sleep(20 * time.Second)
	case "kill -KILL $$":
		self, err := os.FindProcess(os.Getpid())
		if err != nil {
			panic(err)
		}
		_ = self.Kill()
		time.Sleep(time.Second)
	default:
		var code int
		if _, err := fmt.Sscanf(script, "exit %d", &code); err != nil {
			panic(script)
		}
		os.Exit(code)
	}
}

func main() {
	if len(os.Args) == 3 && os.Args[1] == "child" {
		child(os.Args[2])
		return
	}
	cases := linux
	if runtime.GOOS == "windows" {
		cases = windows
	}
	for _, c := range cases {
		var graceMs, pauseMs int
		fmt.Sscan(c[1], &graceMs)
		fmt.Sscan(c[2], &pauseMs)
		grace := time.Duration(graceMs) * time.Millisecond
		ctx, cancel := context.WithCancel(context.Background())
		start := func(script string) *exec.Cmd {
			cmd := exec.CommandContext(ctx, os.Args[0], "child", script)
			cmd.Stderr = &bytes.Buffer{}
			cmd.WaitDelay = 5 * time.Second
			if err := cmd.Start(); err != nil {
				panic(err)
			}
			return cmd
		}
		ff, yt := start(c[4]), start(c[3])
		time.Sleep(time.Duration(pauseMs) * time.Millisecond)

		started := time.Now()
		var ytErr, ffErr error
		if grace <= 0 {
			// The watchdog, Skip and Seek cancel before the pump ends and the
			// reaper begins. At the same moment it would be a race who gets to
			// the process first.
			cancel()
			time.Sleep(200 * time.Millisecond)
		}
		done := make(chan struct{})
		go func() {
			defer close(done)
			ytErr = yt.Wait()
			ffErr = ff.Wait()
		}()
		if grace > 0 {
			select {
			case <-done:
			case <-time.After(grace):
				cancel()
			}
		}
		<-done
		cancel()
		text := func(err error) string {
			if err == nil {
				return ""
			}
			return err.Error()
		}
		fmt.Printf("%s|%s|%s|%s|%s|%s|%s|%d\n", c[0], c[1], c[2], c[3], c[4], text(ytErr), text(ffErr), int(time.Since(started).Seconds()))
	}
}

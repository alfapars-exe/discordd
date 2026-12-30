//go:build ignore

// Writes the vectors of a signal connection whose peer has stopped reading
// (crates/server/src/music/lk/ws.rs): gorilla's texts, with the addresses
// as LOCAL and REMOTE, and how long each call took, in tenths of a second.
//
//	control-waits  WriteControl(1 s) while a message holds the connection
//	message-after  the message, when Conn.Close ends its write
//	close-returns  Conn.Close itself during that write
//	control-stuck  WriteControl(1 s) whose own write blocks
//	after-stuck    the next message on that connection
//	control-again  the next WriteControl
//
// Run from server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/lk-stuck-write-vectors.go > ../crates/server/tests/lk_stuck_write_go_vectors.txt
package main

import (
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"time"

	"github.com/gorilla/websocket"
)

func dial(url string) *websocket.Conn {
	d := websocket.Dialer{NetDial: func(n, a string) (net.Conn, error) {
		c, err := net.Dial(n, a)
		if err == nil {
			err = c.(*net.TCPConn).SetWriteBuffer(1024)
		}
		return c, err
	}}
	c, _, err := d.Dial("ws"+strings.TrimPrefix(url, "http"), nil)
	if err != nil {
		panic(err)
	}
	return c
}

func line(c *websocket.Conn, name string, since time.Time, err error) {
	text := "<nil>"
	if err != nil {
		text = strings.NewReplacer(c.LocalAddr().String(), "LOCAL", c.RemoteAddr().String(), "REMOTE").Replace(err.Error())
	}
	fmt.Printf("%s\t%d\t%s\n", name, time.Since(since).Round(100*time.Millisecond).Milliseconds()/100, text)
}

func main() {
	// The peer upgrades and never reads.
	up := websocket.Upgrader{ReadBufferSize: 1024}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if c, err := up.Upgrade(w, r, nil); err == nil {
			_ = c.NetConn().(*net.TCPConn).SetReadBuffer(1024)
			select {}
		}
	}))
	big := make([]byte, 64<<20)

	c := dial(srv.URL)
	done := make(chan error)
	go func() { done <- c.WriteMessage(websocket.BinaryMessage, big) }()
	time.Sleep(500 * time.Millisecond)
	t := time.Now()
	line(c, "control-waits", t, c.WriteControl(websocket.PongMessage, []byte("p"), time.Now().Add(time.Second)))
	t = time.Now()
	err := c.Close()
	closed := t
	message := <-done
	line(c, "message-after", closed, message)
	line(c, "close-returns", t, err)

	// Control frames until one blocks.
	c = dial(srv.URL)
	for {
		t = time.Now()
		if err = c.WriteControl(websocket.PongMessage, make([]byte, 125), time.Now().Add(time.Second)); err != nil {
			break
		}
	}
	line(c, "control-stuck", t, err)
	t = time.Now()
	line(c, "after-stuck", t, c.WriteMessage(websocket.BinaryMessage, []byte("x")))
	line(c, "control-again", t, c.WriteControl(websocket.PingMessage, nil, time.Now().Add(time.Second)))
}

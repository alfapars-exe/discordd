// Records what the Go GIF proxy (handlers/gif.go) answers, and what it sends
// to Klipy, for every scenario in crates/server/tests/klipy_scenarios.json.
// The Rust port (crates/server/src/uploads/klipy.rs) replays the same
// scenarios in its unit tests and must match this record.
//
// Klipy's host is a constant in gif.go, so the real handlers are run with
// klipyHTTPClient's transport dialling a fake on 127.0.0.1 instead: a TLS
// listener with a certificate for api.klipy.com that only this test trusts.
// Everything else is Go's own client: http.DefaultTransport's settings, the
// 10 second timeout and CheckRedirect. The fake offers HTTP/1.1 only.
//
// What net/http gives the standard logger meanwhile is recorded too (the
// line about an answer nobody asked for): in the server pkg/logx turns each
// such line into an INFO record with via_stdlog.
//
// The file is compiled into the handlers package through an overlay, so
// nothing is added to server/. From server/:
//
//	printf '{"Replace":{"%s/handlers/zz_klipy_golden_test.go":"%s/../crates/server/tools/klipy_golden_test.go"}}' "$(pwd -W)" "$(pwd -W)" > "$OVERLAY"
//	KLIPY_SCENARIOS=../crates/server/tests/klipy_scenarios.json KLIPY_GOLDEN=../crates/server/tests/klipy_go_golden.json \
//	  GOFLAGS=-mod=mod GOPROXY=off go test -overlay "$OVERLAY" -run TestKlipyGolden -count=1 -timeout 900s ./handlers/
//
// where OVERLAY is a file outside the repository, given as a Windows path
// on Windows (pwd -W is Git Bash's; elsewhere use pwd). KLIPY_ONLY=text
// keeps the scenarios whose name contains the text.
package handlers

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
	"encoding/base64"
	"encoding/json"
	"log"
	"math"
	"math/big"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/argeinfina/hichat/models"
)

type klipyPart struct {
	T     *string `json:"t"`
	B64   *string `json:"b64"`
	Rep   *string `json:"rep"`
	N     int     `json:"n"`
	Pause int     `json:"pause"`
}

type klipyReply struct {
	Parts []klipyPart `json:"parts"`
	After string      `json:"after"`
	Late  []klipyPart `json:"late"`
}

// klipyLog collects what is written to the standard logger, a line a write.
type klipyLog struct {
	mu    sync.Mutex
	lines []string
}

func (l *klipyLog) Write(p []byte) (int, error) {
	l.mu.Lock()
	l.lines = append(l.lines, strings.TrimRight(string(p), "\n"))
	l.mu.Unlock()
	return len(p), nil
}

func (l *klipyLog) take() []string {
	l.mu.Lock()
	defer l.mu.Unlock()
	out := append([]string{}, l.lines...)
	l.lines = nil
	return out
}

type klipyCall struct {
	Route string `json:"route"`
	Query string `json:"query"`
}

type klipyScenario struct {
	Name    string       `json:"name"`
	Key     string       `json:"key"`
	Calls   []klipyCall  `json:"calls"`
	Replies []klipyReply `json:"replies"`
}

type klipySeen struct {
	Conn int    `json:"conn"`
	Head string `json:"head"`
}

type klipyAnswer struct {
	Status  int    `json:"status"`
	Body    string `json:"body"`
	Seconds int    `json:"seconds"`
}

type klipyRecord struct {
	Name     string        `json:"name"`
	Answers  []klipyAnswer `json:"answers"`
	Dials    []string      `json:"dials"`
	Upstream []klipySeen   `json:"upstream"`
	Logs     []string      `json:"logs"`
}

// klipyWrite writes the parts: one write, or one for each stretch between
// two pauses.
func klipyWrite(t *testing.T, c net.Conn, parts []klipyPart) error {
	var out bytes.Buffer
	for _, p := range parts {
		switch {
		case p.Pause > 0:
			if _, err := c.Write(out.Bytes()); err != nil {
				return err
			}
			out.Reset()
			time.Sleep(time.Duration(p.Pause) * time.Millisecond)
		case p.T != nil:
			out.WriteString(*p.T)
		case p.B64 != nil:
			raw, err := base64.StdEncoding.DecodeString(*p.B64)
			if err != nil {
				t.Fatal(err)
			}
			out.Write(raw)
		case p.Rep != nil:
			out.WriteString(strings.Repeat(*p.Rep, p.N))
		}
	}
	_, err := c.Write(out.Bytes())
	return err
}

type klipyFake struct {
	t       *testing.T
	ln      net.Listener
	mu      sync.Mutex
	replies []klipyReply
	seen    []klipySeen
	conns   int
	done    chan struct{}
}

func (f *klipyFake) serve() {
	for {
		c, err := f.ln.Accept()
		if err != nil {
			return
		}
		f.mu.Lock()
		idx := f.conns
		f.conns++
		f.mu.Unlock()
		go f.conn(c, idx)
	}
}

func (f *klipyFake) conn(c net.Conn, idx int) {
	defer c.Close()
	br := bufio.NewReader(c)
	for {
		var head bytes.Buffer
		for !bytes.HasSuffix(head.Bytes(), []byte("\r\n\r\n")) {
			b, err := br.ReadByte()
			if err != nil {
				return
			}
			head.WriteByte(b)
		}
		f.mu.Lock()
		f.seen = append(f.seen, klipySeen{Conn: idx, Head: head.String()})
		var reply *klipyReply
		if len(f.replies) > 0 {
			reply = &f.replies[0]
			f.replies = f.replies[1:]
		}
		f.mu.Unlock()
		if reply == nil {
			return
		}
		if err := klipyWrite(f.t, c, reply.Parts); err != nil {
			return
		}
		if len(reply.Late) > 0 {
			if err := klipyWrite(f.t, c, reply.Late); err != nil {
				return
			}
		}
		switch reply.After {
		case "keep":
		case "stall":
			<-f.done
			return
		default:
			return
		}
	}
}

func klipyCert(t *testing.T) (tls.Certificate, *x509.CertPool) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	tmpl := &x509.Certificate{
		SerialNumber: big.NewInt(1),
		Subject:      pkix.Name{CommonName: "api.klipy.com"},
		DNSNames:     []string{"api.klipy.com"},
		NotBefore:    time.Now().Add(-time.Hour),
		NotAfter:     time.Now().Add(time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	der, err := x509.CreateCertificate(rand.Reader, tmpl, tmpl, &key.PublicKey, key)
	if err != nil {
		t.Fatal(err)
	}
	leaf, err := x509.ParseCertificate(der)
	if err != nil {
		t.Fatal(err)
	}
	pool := x509.NewCertPool()
	pool.AddCert(leaf)
	return tls.Certificate{Certificate: [][]byte{der}, PrivateKey: key}, pool
}

func TestKlipyGolden(t *testing.T) {
	in, out := os.Getenv("KLIPY_SCENARIOS"), os.Getenv("KLIPY_GOLDEN")
	if in == "" || out == "" {
		t.Skip("set KLIPY_SCENARIOS and KLIPY_GOLDEN")
	}
	// go test runs in the package directory; the paths are given from server/.
	if !filepath.IsAbs(in) {
		in = filepath.Join("..", in)
	}
	if !filepath.IsAbs(out) {
		out = filepath.Join("..", out)
	}
	raw, err := os.ReadFile(in)
	if err != nil {
		t.Fatal(err)
	}
	var file struct {
		Scenarios []klipyScenario `json:"scenarios"`
	}
	if err := json.Unmarshal(raw, &file); err != nil {
		t.Fatal(err)
	}
	cert, pool := klipyCert(t)
	saved := klipyHTTPClient.Transport
	defer func() { klipyHTTPClient.Transport = saved }()
	logged := &klipyLog{}
	flags := log.Flags()
	log.SetFlags(0)
	log.SetOutput(logged)
	defer func() {
		log.SetOutput(os.Stderr)
		log.SetFlags(flags)
	}()

	only := os.Getenv("KLIPY_ONLY")
	records := make([]klipyRecord, len(file.Scenarios))
	for i, sc := range file.Scenarios {
		if only != "" && !strings.Contains(sc.Name, only) {
			continue
		}
		records[i].Name = sc.Name
		ln, err := tls.Listen("tcp", "127.0.0.1:0", &tls.Config{Certificates: []tls.Certificate{cert}, NextProtos: []string{"http/1.1"}})
		if err != nil {
			t.Fatal(err)
		}
		fake := &klipyFake{t: t, ln: ln, replies: append([]klipyReply(nil), sc.Replies...), done: make(chan struct{})}
		go fake.serve()
		var dialMu sync.Mutex
		var dials []string
		// Go's default transport, with only the address it dials and the
		// roots it trusts replaced. No proxy: the run must not depend on
		// the environment.
		tr := http.DefaultTransport.(*http.Transport).Clone()
		tr.Proxy = nil
		tr.TLSClientConfig = &tls.Config{RootCAs: pool}
		tr.DialContext = func(ctx context.Context, network, addr string) (net.Conn, error) {
			dialMu.Lock()
			dials = append(dials, addr)
			dialMu.Unlock()
			return (&net.Dialer{}).DialContext(ctx, "tcp", ln.Addr().String())
		}
		klipyHTTPClient.Transport = tr
		h := NewGifHandler(sc.Key)
		for _, call := range sc.Calls {
			target := "/api/gifs/" + call.Route
			if call.Query != "" {
				target += "?" + call.Query
			}
			req := httptest.NewRequest(http.MethodGet, target, nil)
			req = req.WithContext(context.WithValue(req.Context(), UserContextKey, &models.User{ID: "11111111-2222-3333-4444-555555555555"}))
			rec := httptest.NewRecorder()
			start := time.Now()
			if call.Route == "search" {
				h.Search(rec, req)
			} else {
				h.Trending(rec, req)
			}
			records[i].Answers = append(records[i].Answers, klipyAnswer{
				Status: rec.Code, Body: rec.Body.String(), Seconds: int(math.Round(time.Since(start).Seconds())),
			})
			// Let the transport notice a connection the fake just closed.
			time.Sleep(30 * time.Millisecond)
		}
		close(fake.done)
		tr.CloseIdleConnections()
		ln.Close()
		records[i].Logs = logged.take()
		fake.mu.Lock()
		records[i].Upstream = append([]klipySeen{}, fake.seen...)
		fake.mu.Unlock()
		dialMu.Lock()
		records[i].Dials = append([]string{}, dials...)
		dialMu.Unlock()
	}
	var kept []klipyRecord
	for _, r := range records {
		if r.Name != "" {
			kept = append(kept, r)
		}
	}
	var buf bytes.Buffer
	buf.WriteString("{\"records\":[\n")
	for i, r := range kept {
		line, err := json.Marshal(r)
		if err != nil {
			t.Fatal(err)
		}
		buf.Write(line)
		if i+1 < len(kept) {
			buf.WriteByte(',')
		}
		buf.WriteByte('\n')
	}
	buf.WriteString("]}\n")
	if err := os.WriteFile(out, buf.Bytes(), 0o644); err != nil {
		t.Fatal(err)
	}
}

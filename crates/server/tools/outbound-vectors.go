//go:build ignore

// Prints vectors for the Rust port of the outbound HTTP clients
// (crates/server/src/gohttp, msgextras/fetch.rs, email/resend.rs): what Go's
// net/http puts on the wire and answers for the link preview client's
// transport settings and for the e-mail client, against scripted fakes on
// 127.0.0.1, plus the proxy decisions of http.ProxyFromEnvironment and the
// host forms net/http derives from an internationalized name.
// Run from server/:
//
//	go run ../crates/server/tools/outbound-vectors.go > ../crates/server/tests/outbound_go_vectors.txt
//
// The e-mail scenarios run in a child process each (this program started
// again with `child`), because resend-go reads RESEND_BASE_URL and net/http
// reads the proxy variables once per process.
//
// Lines (tab separated; `hex` fields are hex with a trailing dot):
//
//	proxy <http_proxy> <https_proxy> <no_proxy> <cgi 0|1> <url> <proxy URL | - | !error>
//	idna <hex host> <Host header | !> <dialled host | !>
//	decode <hex 2xx body> <hex id> <hex error text, empty for none>
//	ctxend <case> <hex error text> <timeout true|false>   (a case Go races may have several lines)
//	scenario <name> <client preview|email> <url> <http_proxy> <https_proxy> <no_proxy> <sends> <timeout_ms> <listeners>
//	conn <listener> <kind http|socks>
//	step <mode http|tls> <delay_ms> <close 0|1|2> <hex reply>   (2: reset 300 ms after the reply)
//	expect <listener> <connection> <hex bytes received>
//	result <send> <hex text>
//	end
//
// In a scenario `PORTn` stands for the port of listener n. In results the
// client's own port of a loopback connection is `LOCAL`, and a connection
// reset reads `RECV: RESET` (Windows' "wsarecv: " and the system's words,
// in its language; Linux's "read: connection reset by peer").
package main

import (
	"bufio"
	"bytes"
	"compress/gzip"
	"context"
	"crypto/tls"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"os/exec"
	"regexp"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/argeinfina/hichat/models"
	"github.com/argeinfina/hichat/pkg/email"
	"github.com/resend/resend-go/v3"
	"golang.org/x/net/http/httpproxy"
)

func hx(b []byte) string { return hex.EncodeToString(b) + "." }

type step struct {
	mode  string // "http" or "tls"
	delay int
	close bool
	// reset: 300 ms after the reply the connection is closed with a RST
	// (SO_LINGER 0).
	reset bool
	reply string
}

type connScript struct {
	listener int
	kind     string // "http" or "socks"
	steps    []step
}

type scenario struct {
	name                          string
	client                        string
	url                           string
	httpProxy, httpsProxy, noProx string
	sends                         int
	timeoutMs                     int
	listeners                     int
	conns                         []connScript
}

type capture struct {
	mu   sync.Mutex
	data map[[2]int][][]byte
}

func (c *capture) add(l, conn int, b []byte) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.data[[2]int{l, conn}] = append(c.data[[2]int{l, conn}], append([]byte(nil), b...))
}

// readRequest reads one HTTP request: its head and, for a chunked or
// counted body, the body.
func readRequest(br *bufio.Reader) []byte {
	var out []byte
	for !bytes.HasSuffix(out, []byte("\r\n\r\n")) {
		b, err := br.ReadByte()
		if err != nil {
			return out
		}
		out = append(out, b)
	}
	head := string(out)
	if strings.Contains(head, "\r\nTransfer-Encoding: chunked\r\n") {
		for !bytes.HasSuffix(out, []byte("0\r\n\r\n")) {
			b, err := br.ReadByte()
			if err != nil {
				return out
			}
			out = append(out, b)
		}
	} else if i := strings.Index(head, "\r\nContent-Length: "); i >= 0 {
		rest := head[i+len("\r\nContent-Length: "):]
		n, _ := strconv.Atoi(rest[:strings.Index(rest, "\r\n")])
		body := make([]byte, n)
		got, _ := io.ReadFull(br, body)
		out = append(out, body[:got]...)
	}
	return out
}

// readHello reads a TLS ClientHello record and names its server name and
// its ALPN protocols.
func readHello(br *bufio.Reader) []byte {
	head := make([]byte, 5)
	if _, err := io.ReadFull(br, head); err != nil {
		return []byte("no hello")
	}
	rec := make([]byte, int(head[3])<<8|int(head[4]))
	if _, err := io.ReadFull(br, rec); err != nil || head[0] != 22 || len(rec) < 4 || rec[0] != 1 {
		return []byte("no hello")
	}
	p := rec[4:]
	skip := func(n int) bool {
		if len(p) < n {
			return false
		}
		p = p[n:]
		return true
	}
	vec := func(lenBytes int) []byte {
		if len(p) < lenBytes {
			return nil
		}
		n := 0
		for i := 0; i < lenBytes; i++ {
			n = n<<8 | int(p[i])
		}
		p = p[lenBytes:]
		if len(p) < n {
			return nil
		}
		v := p[:n]
		p = p[n:]
		return v
	}
	skip(2 + 32)
	vec(1) // session id
	vec(2) // cipher suites
	vec(1) // compression
	exts := vec(2)
	sni, alpn := "", []string{}
	for len(exts) >= 4 {
		typ := int(exts[0])<<8 | int(exts[1])
		n := int(exts[2])<<8 | int(exts[3])
		if len(exts) < 4+n {
			break
		}
		body := exts[4 : 4+n]
		exts = exts[4+n:]
		switch typ {
		case 0:
			if len(body) >= 5 {
				sni = string(body[5:])
			}
		case 16:
			list := body[2:]
			for len(list) > 0 {
				l := int(list[0])
				alpn = append(alpn, string(list[1:1+l]))
				list = list[1+l:]
			}
		}
	}
	return []byte("sni=" + sni + ";alpn=" + strings.Join(alpn, ","))
}

func serve(l net.Listener, idx int, scripts []connScript, ports []int, cap *capture, wg *sync.WaitGroup) {
	defer wg.Done()
	for n := 0; ; n++ {
		c, err := l.Accept()
		if err != nil {
			return
		}
		if n >= len(scripts) {
			cap.add(idx, n, []byte("unexpected connection"))
			c.Close()
			continue
		}
		wg.Add(1)
		go func(c net.Conn, n int, sc connScript) {
			defer wg.Done()
			defer c.Close()
			br := bufio.NewReader(c)
			if sc.kind == "socks" {
				// Greeting, the optional user/password exchange, the request.
				g := make([]byte, 2)
				io.ReadFull(br, g)
				methods := make([]byte, int(g[1]))
				io.ReadFull(br, methods)
				rec := "socks methods=" + hex.EncodeToString(methods)
				if bytes.IndexByte(methods, 2) >= 0 {
					c.Write([]byte{5, 2})
					h := make([]byte, 2)
					io.ReadFull(br, h)
					user := make([]byte, int(h[1]))
					io.ReadFull(br, user)
					pl, _ := br.ReadByte()
					pass := make([]byte, int(pl))
					io.ReadFull(br, pass)
					rec += " user=" + string(user) + " pass=" + string(pass)
					c.Write([]byte{1, 0})
				} else {
					c.Write([]byte{5, 0})
				}
				h := make([]byte, 4)
				io.ReadFull(br, h)
				host := ""
				switch h[3] {
				case 1:
					a := make([]byte, 4)
					io.ReadFull(br, a)
					host = net.IP(a).String()
				case 3:
					ln, _ := br.ReadByte()
					a := make([]byte, int(ln))
					io.ReadFull(br, a)
					host = string(a)
				case 4:
					a := make([]byte, 16)
					io.ReadFull(br, a)
					host = net.IP(a).String()
				}
				p := make([]byte, 2)
				io.ReadFull(br, p)
				rec += fmt.Sprintf(" cmd=%d atyp=%d addr=%s:%d", h[1], h[3], host, int(p[0])<<8|int(p[1]))
				cap.add(idx, n, []byte(rec))
				c.Write([]byte{5, 0, 0, 1, 0, 0, 0, 0, 0, 0})
			}
			for _, st := range sc.steps {
				var got []byte
				if st.mode == "tls" {
					got = readHello(br)
				} else {
					got = readRequest(br)
				}
				if len(got) == 0 {
					return
				}
				cap.add(idx, n, got)
				time.Sleep(time.Duration(st.delay) * time.Millisecond)
				reply := st.reply
				for i, p := range ports {
					reply = strings.ReplaceAll(reply, "PORT"+strconv.Itoa(i), strconv.Itoa(p))
				}
				c.Write([]byte(reply))
				if st.reset {
					time.Sleep(300 * time.Millisecond)
					c.(*net.TCPConn).SetLinger(0)
					c.Close()
					return
				}
				if st.close {
					return
				}
			}
			// The script is over: wait for the client to hang up.
			io.Copy(io.Discard, br)
		}(c, n, scripts[n])
	}
}

var localPort = regexp.MustCompile(`127\.0\.0\.1:[0-9]+->`)

// Windows words a reset in the system's language.
var wsarecv = regexp.MustCompile(`wsarecv: [^\n]*`)

func normalize(s string, ports []int) string {
	s = localPort.ReplaceAllString(s, "127.0.0.1:LOCAL->")
	for i, p := range ports {
		s = strings.ReplaceAll(s, ":"+strconv.Itoa(p), ":PORT"+strconv.Itoa(i))
	}
	s = wsarecv.ReplaceAllString(s, "RECV: RESET")
	s = strings.ReplaceAll(s, "read: connection reset by peer", "RECV: RESET")
	return s
}

func fnv64(b []byte) uint64 {
	h := uint64(0xcbf29ce484222325)
	for _, c := range b {
		h ^= uint64(c)
		h *= 0x100000001b3
	}
	return h
}

// previewClient is NewLinkPreviewService's client with a dialer that goes
// to 127.0.0.1 whatever the host, and without the address checks.
func previewClient(timeout time.Duration, dialled *[]string) *http.Client {
	transport := &http.Transport{
		DialContext: func(ctx context.Context, network, addr string) (net.Conn, error) {
			*dialled = append(*dialled, addr)
			_, port, err := net.SplitHostPort(addr)
			if err != nil {
				return nil, fmt.Errorf("invalid address: %w", err)
			}
			d := &net.Dialer{Timeout: 5 * time.Second}
			return d.DialContext(ctx, network, net.JoinHostPort("127.0.0.1", port))
		},
		TLSClientConfig:    &tls.Config{InsecureSkipVerify: false, MinVersion: tls.VersionTLS12},
		DisableKeepAlives:  true,
		ForceAttemptHTTP2:  false,
		MaxIdleConns:       10,
		IdleConnTimeout:    30 * time.Second,
		DisableCompression: false,
	}
	return &http.Client{
		Transport: transport,
		Timeout:   timeout,
		CheckRedirect: func(req *http.Request, via []*http.Request) error {
			if len(via) >= 3 {
				return fmt.Errorf("too many redirects (max %d)", 3)
			}
			return nil
		},
	}
}

func isTimeout(err error) bool {
	var ne net.Error
	return errors.Is(err, context.DeadlineExceeded) || (errors.As(err, &ne) && ne.Timeout())
}

func runPreview(sc scenario, ports []int) []string {
	raw := sc.url
	for i, p := range ports {
		raw = strings.ReplaceAll(raw, "PORT"+strconv.Itoa(i), strconv.Itoa(p))
	}
	var dialled []string
	client := previewClient(time.Duration(sc.timeoutMs)*time.Millisecond, &dialled)
	req, err := http.NewRequest(http.MethodGet, raw, nil)
	if err != nil {
		return []string{"err " + normalize(err.Error(), ports)}
	}
	req.Header.Set("User-Agent", "Mozilla/5.0 (compatible; MqviBot/1.0; +https://mqvi.net)")
	req.Header.Set("Accept", "text/html,application/xhtml+xml")
	req.Header.Set("Accept-Language", "en-US,en;q=0.9")
	resp, err := client.Do(req)
	dial := " dial=" + normalize(strings.Join(dialled, ","), ports)
	if err != nil {
		return []string{fmt.Sprintf("err %s timeout=%v%s", normalize(err.Error(), ports), isTimeout(err), dial)}
	}
	defer resp.Body.Close()
	body, readErr := io.ReadAll(io.LimitReader(resp.Body, 512*1024))
	head := body
	if len(head) > 48 {
		head = head[:48]
	}
	return []string{fmt.Sprintf("ok %d url=%s ct=%s enc=%s cl=%d body=%d:%016x:%s readerr=%v readtimeout=%v%s",
		resp.StatusCode, normalize(resp.Request.URL.String(), ports), resp.Header.Get("Content-Type"),
		resp.Header.Get("Content-Encoding"), resp.ContentLength, len(body), fnv64(body), hex.EncodeToString(head),
		readErr != nil, readErr != nil && isTimeout(readErr), dial)}
}

// child is one e-mail scenario's sends, under the environment the parent
// set: RESEND_BASE_URL and the proxy variables.
func child(sends, timeoutMs int) {
	sender := email.NewResendSender(" 're_test_key' ", "noreply@example.test", "https://app.example.test")
	for i := 0; i < sends; i++ {
		if i > 0 {
			// The connection of the previous send is idle by now.
			time.Sleep(150 * time.Millisecond)
		}
		ctx := context.Background()
		cancel := func() {}
		if timeoutMs > 0 {
			ctx, cancel = context.WithTimeout(ctx, time.Duration(timeoutMs)*time.Millisecond)
		}
		key := ""
		if i > 0 {
			key = "key-" + strconv.Itoa(i)
		}
		id, err := sender.SendPreparedCategoryEmail(ctx, key, models.EmailDeliveryPayload{
			From: "HiChat <noreply@example.test>", To: "user@example.test", Subject: "S <" + strconv.Itoa(i) + ">", HTML: "<p>hi & bye</p>",
		})
		cancel()
		if err != nil {
			fmt.Printf("result\t%d\t%s\n", i, hx([]byte("err "+err.Error())))
		} else {
			fmt.Printf("result\t%d\t%s\n", i, hx([]byte("id "+id)))
		}
	}
}

func runEmail(sc scenario, ports []int) []string {
	sub := func(s string) string {
		for i, p := range ports {
			s = strings.ReplaceAll(s, "PORT"+strconv.Itoa(i), strconv.Itoa(p))
		}
		return s
	}
	exe, _ := os.Executable()
	cmd := exec.Command(exe, "child", strconv.Itoa(sc.sends), strconv.Itoa(sc.timeoutMs))
	for _, kv := range os.Environ() {
		k := strings.ToUpper(strings.SplitN(kv, "=", 2)[0])
		switch k {
		case "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "ALL_PROXY", "RESEND_BASE_URL", "REQUEST_METHOD":
		default:
			cmd.Env = append(cmd.Env, kv)
		}
	}
	cmd.Env = append(cmd.Env, "RESEND_BASE_URL="+sub(sc.url))
	if sc.httpProxy != "" {
		cmd.Env = append(cmd.Env, "HTTP_PROXY="+sub(sc.httpProxy))
	}
	if sc.httpsProxy != "" {
		cmd.Env = append(cmd.Env, "HTTPS_PROXY="+sub(sc.httpsProxy))
	}
	if sc.noProx != "" {
		cmd.Env = append(cmd.Env, "NO_PROXY="+sub(sc.noProx))
	}
	cmd.Stderr = os.Stderr
	out, err := cmd.Output()
	if err != nil {
		panic(err)
	}
	var results []string
	for _, line := range strings.Split(strings.TrimSpace(string(out)), "\n") {
		f := strings.Split(strings.TrimSpace(line), "\t")
		text, _ := hex.DecodeString(strings.TrimSuffix(f[2], "."))
		results = append(results, normalize(string(text), ports))
	}
	return results
}

func run(sc scenario) {
	listeners := make([]net.Listener, sc.listeners)
	ports := make([]int, sc.listeners)
	for i := range listeners {
		l, err := net.Listen("tcp", "127.0.0.1:0")
		if err != nil {
			panic(err)
		}
		listeners[i] = l
		ports[i] = l.Addr().(*net.TCPAddr).Port
	}
	cap := &capture{data: map[[2]int][][]byte{}}
	var wg sync.WaitGroup
	for i, l := range listeners {
		var scripts []connScript
		for _, c := range sc.conns {
			if c.listener == i {
				scripts = append(scripts, c)
			}
		}
		wg.Add(1)
		go serve(l, i, scripts, ports, cap, &wg)
	}
	var results []string
	if sc.client == "preview" {
		results = runPreview(sc, ports)
	} else {
		results = runEmail(sc, ports)
	}
	// Let the fakes record what is still on its way, then stop them.
	time.Sleep(300 * time.Millisecond)
	for _, l := range listeners {
		l.Close()
	}
	fmt.Printf("scenario\t%s\t%s\t%s\t%s\t%s\t%s\t%d\t%d\t%d\n", sc.name, sc.client, sc.url, sc.httpProxy, sc.httpsProxy, sc.noProx, sc.sends, sc.timeoutMs, sc.listeners)
	for _, c := range sc.conns {
		fmt.Printf("conn\t%d\t%s\n", c.listener, c.kind)
		for _, st := range c.steps {
			cl := 0
			if st.close {
				cl = 1
			}
			if st.reset {
				cl = 2
			}
			fmt.Printf("step\t%s\t%d\t%d\t%s\n", st.mode, st.delay, cl, hx([]byte(st.reply)))
		}
	}
	cap.mu.Lock()
	keys := make([][2]int, 0, len(cap.data))
	for k := range cap.data {
		keys = append(keys, k)
	}
	sort.Slice(keys, func(a, b int) bool {
		if keys[a][0] != keys[b][0] {
			return keys[a][0] < keys[b][0]
		}
		return keys[a][1] < keys[b][1]
	})
	for _, k := range keys {
		for _, b := range cap.data[k] {
			fmt.Printf("expect\t%d\t%d\t%s\n", k[0], k[1], hx([]byte(normalize(string(b), ports))))
		}
	}
	cap.mu.Unlock()
	for i, r := range results {
		fmt.Printf("result\t%d\t%s\n", i, hx([]byte(r)))
	}
	fmt.Println("end")
}

func gz(parts ...string) string {
	var out bytes.Buffer
	for _, p := range parts {
		w := gzip.NewWriter(&out)
		w.Write([]byte(p))
		w.Close()
	}
	return out.String()
}

func reply(status string, headers []string, body string) string {
	s := "HTTP/1.1 " + status + "\r\n"
	for _, h := range headers {
		s += h + "\r\n"
	}
	return s + "Content-Length: " + strconv.Itoa(len(body)) + "\r\n\r\n" + body
}

func chunked(status string, headers []string, parts ...string) string {
	s := "HTTP/1.1 " + status + "\r\n"
	for _, h := range headers {
		s += h + "\r\n"
	}
	s += "Transfer-Encoding: chunked\r\n\r\n"
	for _, p := range parts {
		s += fmt.Sprintf("%x\r\n%s\r\n", len(p), p)
	}
	return s + "0\r\n\r\n"
}

func one(steps ...step) []connScript { return []connScript{{0, "http", steps}} }

func proxyVectors() {
	type env struct{ http, https, no string }
	envs := []env{
		{"", "", ""},
		{"http://proxy.test:3128", "", ""},
		{"", "http://sproxy.test:3128", ""},
		{"proxy.test:3128", "sproxy.test", ""},
		{"http://user:p%40ss@proxy.test:3128", "https://sproxy.test", ""},
		{"socks5://user:pw@127.0.0.1:1080", "socks5h://sproxy.test:1080", ""},
		{"http://proxy.test:3128", "http://sproxy.test:3128", "example.test"},
		{"http://proxy.test:3128", "http://sproxy.test:3128", ".example.test"},
		{"http://proxy.test:3128", "http://sproxy.test:3128", "*.example.test"},
		{"http://proxy.test:3128", "http://sproxy.test:3128", "example.test:8080, other.test"},
		{"http://proxy.test:3128", "http://sproxy.test:3128", "10.0.0.0/8,192.168.1.7,[2001:db8::1],2001:db8:1::/48"},
		{"http://proxy.test:3128", "http://sproxy.test:3128", "*"},
		{"http://proxy.test:3128", "http://sproxy.test:3128", "foo.test, * "},
		{"http://proxy.test:3128", "http://sproxy.test:3128", "bücher.test,:8443,10.1.2.3:99"},
		{"://bad", "http://[::1", ""},
		{"ftp://proxy.test", "weird://sproxy.test:1", ""},
	}
	urls := []string{
		"http://example.test/a", "https://example.test/a", "http://www.example.test:8080/", "https://www.example.test:8443/",
		"http://notexample.test/", "https://other.test:444/", "http://localhost/", "https://localhost:9/", "http://127.0.0.1:81/",
		"https://[::1]/", "http://10.1.2.3/", "http://10.1.2.3:99/", "https://192.168.1.7/", "https://192.168.1.8/",
		"http://[2001:db8::1]/", "https://[2001:db8:1::5]:8443/", "http://xn--bcher-kva.test/", "https://B\u00dcCHER.test/",
		"http://EXAMPLE.TEST/", "https://foo.test./",
	}
	for _, e := range envs {
		for _, cgi := range []bool{false, true} {
			if cgi && e.http == "" {
				continue
			}
			cfg := &httpproxy.Config{HTTPProxy: e.http, HTTPSProxy: e.https, NoProxy: e.no, CGI: cgi}
			f := cfg.ProxyFunc()
			for _, raw := range urls {
				u, err := url.Parse(raw)
				if err != nil {
					panic(err)
				}
				p, err := f(u)
				res := "-"
				if err != nil {
					res = "!" + err.Error()
				} else if p != nil {
					res = p.String()
				}
				c := 0
				if cgi {
					c = 1
				}
				fmt.Printf("proxy\t%s\t%s\t%s\t%d\t%s\t%s\n", e.http, e.https, e.no, c, raw, res)
			}
		}
	}
}

// idnaVectors asks net/http itself: the Host header a fake receives and the
// address the transport hands to DialContext for each host.
func idnaVectors() {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		panic(err)
	}
	defer l.Close()
	hosts := make(chan string, 1)
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				return
			}
			br := bufio.NewReader(c)
			req := string(readRequest(br))
			host := ""
			for _, line := range strings.Split(req, "\r\n") {
				if strings.HasPrefix(line, "Host: ") {
					host = line[6:]
				}
			}
			hosts <- host
			c.Write([]byte("HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n"))
			c.Close()
		}
	}()
	names := []string{
		"example.test", "EXAMPLE.Test", "b\u00fccher.example", "B\u00dcCHER.example", "xn--bcher-kva.example", "XN--BCHER-KVA.example",
		"\u0431\u0443\u043a\u0432\u0430.\u0440\u0444", "fa\u00df.de", "\u03b2\u03cc\u03bb\u03bf\u03c2.com", "\u65e5\u672c\u8a9e.jp", "\u4e2d\u6587\u3002\u4e2d\u56fd",
		"a..b.test", "-leading.test", "trailing-.test", "ab--cd.test", "xn--a.test", "xn--.test", "xn--zz-zz-zz.test",
		"under_score.test", "a\u200db.test", "a\u00adb.test", "\u2168.test", "\uff45\uff58\uff41\uff4d\uff50\uff4c\uff45.test",
		"e\u0301.test", "\u00e9.test", "caf\u00e9.example.", "\U0001f600.test", "\u05d0\u05d1.test", "a\u05d0.test", "1.2.3.4", "0x7f.1",
		strings.Repeat("a", 64) + ".test", strings.Repeat("\u00fc", 30) + ".test", "\u0131.test", "\u0130.test", "\u017f.test",
	}
	for _, name := range names {
		dialled := "!"
		transport := &http.Transport{
			DialContext: func(ctx context.Context, network, addr string) (net.Conn, error) {
				h, _, _ := net.SplitHostPort(addr)
				dialled = h
				return net.Dial("tcp", l.Addr().String())
			},
			DisableKeepAlives: true,
		}
		client := &http.Client{Transport: transport, Timeout: 3 * time.Second}
		header := "!"
		req, err := http.NewRequest(http.MethodGet, "http://"+name+":8080/", nil)
		if err == nil {
			resp, err := client.Do(req)
			if err == nil {
				resp.Body.Close()
				header = strings.TrimSuffix(<-hosts, ":8080")
			} else if dialled != "!" {
				// The request was written before it failed.
				select {
				case h := <-hosts:
					header = strings.TrimSuffix(h, ":8080")
				case <-time.After(200 * time.Millisecond):
				}
			}
		}
		fmt.Printf("idna\t%s\t%s\t%s\n", hx([]byte(name)), header, dialled)
	}
}

// decodeVectors is what resend-go does with a 2xx body:
// json.NewDecoder(resp.Body).Decode(&resend.SendEmailResponse{}).
func decodeVectors() {
	bodies := []string{
		"", " \n\t", `{"id":"a"}`, ` {"id":"a"} trailing <b>`, `{"id":"a"}{"id":"b"}`, `{"ID":"up"}`, `{"id":"a","Id":"b"}`,
		`{"id":null}`, `null`, `nul`, `nulL`, `{}`, `{"other":[1,{"id":"deep"}]}`, `{"id":"\u00e9\ud83d\ude00\n"}`,
		`<html>`, `x`, `'a'`, `{"id":"a"`, `{"id":"a",}`, `{"id" "a"}`, `{"id":"a" "b":1}`, `{id:1}`, `{,}`, `{"id":}`,
		`[1 2]`, `[1,]`, `[`, `[]`, `[1,2]`, `"str"`, `"str`, "\"a\x01b\"", `"a\qb"`, `"\u12g4"`, `"\u12`, "\"\\u\x00\"",
		`12`, `12x`, `-`, `-x`, `1.`, `1.x`, `1e`, `1ex`, `1e+`, `1e+x`, `01`, `1.5e3`, `true`, `trux`, `tx`, `fals`, `falsx`, `fx`, `nx`, `nux`,
		`{"id":1}`, `{"id":1.5,"id":"later"}`, `{"id":true}`, `{"id":[1]}`, `{"id":{"a":1}}`, `{"id":"first","id":2}`, `{"id":1,"id":true}`,
		`{"a":1}x`, "\x00", "\x7f", "\x80", "\xa0", "\xa1", "\xad", "\xe9", "\xff", "\"", `\`, "{\"id\":\"a\x1f\"}", "\t\v", "{\"a\":\n\x0c}",
		"\xef\xbb\xbf{}", `{"id":"\ud800"}`, "{\"id\":\"\xff\"}", `{"a":{"b":[{"c":"]"}]},"id":"n"}`, `{"id":"a"}}`, `[[[[`, `{"a":tru}`, `{"a":-}`,
	}
	for _, body := range bodies {
		var out resend.SendEmailResponse
		text := ""
		if err := json.NewDecoder(strings.NewReader(body)).Decode(&out); err != nil {
			text = err.Error()
		}
		fmt.Printf("decode\t%s\t%s\t%s\n", hx([]byte(body)), hx([]byte(out.Id)), hx([]byte(text)))
	}
}

// wrapped is a RoundTripper that is not an *http.Transport, as the e-mail
// client's idempotencyTransport and lksdk's failover transport are: Client
// then arms its own timer (setRequestCancel) instead of relying on the
// request's context.
type wrapped struct{ base http.RoundTripper }

func (w wrapped) RoundTrip(r *http.Request) (*http.Response, error) { return w.base.RoundTrip(r) }

// ctxVectors: what a request answers when its context ends while the
// connection is being made (a lookup that stalls) or while the body is
// read, for the transport used directly (the preview client) and behind a
// wrapper (the e-mail client), with the context's deadline just before the
// client's own (the diagnostics e-mail: a minute each, the context first).
// The opposite order behind a wrapper is left out: there Go races the
// request's deadline against Request.Cancel, and both its text ("context
// deadline exceeded" or "net/http: request canceled ...") and its suffix
// vary from run to run.
func ctxVectors() {
	stall := func(ctx context.Context, network, addr string) (net.Conn, error) {
		// The dial runs on context.WithoutCancel(ctx): it never sees the
		// request's end, and fails later with the resolver's own text.
		time.Sleep(400 * time.Millisecond)
		return nil, &net.OpError{Op: "dial", Net: "tcp", Err: &net.DNSError{Err: "i/o timeout", Name: "stall.test", IsTimeout: true}}
	}
	answer := func(name string, rt http.RoundTripper, clientTimeout, ctxTimeout, cancelAfter time.Duration, method, url string) string {
		ctx := context.Background()
		var cancel context.CancelFunc = func() {}
		if ctxTimeout > 0 {
			ctx, cancel = context.WithTimeout(ctx, ctxTimeout)
		}
		if cancelAfter > 0 {
			ctx, cancel = context.WithCancel(ctx)
			time.AfterFunc(cancelAfter, cancel)
		}
		defer cancel()
		client := &http.Client{Transport: rt, Timeout: clientTimeout}
		req, _ := http.NewRequestWithContext(ctx, method, url, nil)
		resp, err := client.Do(req)
		if err == nil {
			_, err = io.ReadAll(resp.Body)
			resp.Body.Close()
		}
		text := ""
		if err != nil {
			text = err.Error()
		}
		if i := strings.Index(url, "127.0.0.1:"); i >= 0 {
			text = strings.ReplaceAll(text, url[i:i+len("127.0.0.1:")+strings.IndexByte(url[i+len("127.0.0.1:"):], '/')], "127.0.0.1:PORT")
		}
		return fmt.Sprintf("ctxend\t%s\t%s\t%v\n", name, hx([]byte(text)), err != nil && isTimeout(err))
	}
	run := func(name string, rt http.RoundTripper, clientTimeout, ctxTimeout, cancelAfter time.Duration, method, url string) {
		fmt.Print(answer(name, rt, clientTimeout, ctxTimeout, cancelAfter, method, url))
	}
	direct := func() http.RoundTripper {
		return &http.Transport{DialContext: stall, DisableKeepAlives: true}
	}
	run("lookup outlives the client timeout", direct(), 150*time.Millisecond, 0, 0, "GET", "http://stall.test/")
	run("lookup outlives a cancel", direct(), 5*time.Second, 0, 100*time.Millisecond, "GET", "http://stall.test/")
	run("lookup outlives the context, wrapped", wrapped{direct()}, 5*time.Second, 150*time.Millisecond, 0, "POST", "http://stall.test/emails")
	run("lookup outlives the context just before the client, wrapped", wrapped{direct()}, 151*time.Millisecond, 150*time.Millisecond, 0, "POST", "http://stall.test/emails")
	// A body that stalls after its head.
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		panic(err)
	}
	defer l.Close()
	go func() {
		for {
			c, err := l.Accept()
			if err != nil {
				return
			}
			go func(c net.Conn) {
				readRequest(bufio.NewReader(c))
				c.Write([]byte("HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n{\"id\""))
				time.Sleep(time.Second)
				c.Close()
			}(c)
		}
	}()
	body := "http://" + l.Addr().String() + "/emails"
	plain := func() http.RoundTripper { return &http.Transport{DisableKeepAlives: true} }
	run("body outlives the context just before the client, wrapped", wrapped{plain()}, 301*time.Millisecond, 300*time.Millisecond, 0, "POST", body)
	// The diagnostics e-mail: a minute of context, then a minute of client
	// timer armed by Do a moment later, and a provider that takes the
	// request but never answers. The context ends the exchange on its
	// connection; the client's timer has nearly always fired by the time Do
	// looks (client.go:405-421).
	h, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		panic(err)
	}
	defer h.Close()
	go func() {
		for {
			c, err := h.Accept()
			if err != nil {
				return
			}
			go func(c net.Conn) {
				readRequest(bufio.NewReader(c))
				time.Sleep(time.Second)
				c.Close()
			}(c)
		}
	}()
	// Go races its own timer's Request.Cancel against the context here, so
	// the text before the suffix varies: both suffixed answers are printed
	// (sorted) and the Rust port must give one of them. In about 2 runs of
	// 100 (more on a busy machine) the timer loses altogether and the bare
	// "context deadline exceeded" comes back. That answer is left out on
	// purpose: it is also what a client deadline armed too late gives every
	// time, so a check that took it would check nothing.
	seen := map[string]bool{}
	for range 40 {
		l := answer("head outlives the context, the client a moment later, wrapped", wrapped{plain()}, 300*time.Millisecond, 300*time.Millisecond, 0, "POST", "http://"+h.Addr().String()+"/emails")
		text, _ := hex.DecodeString(strings.Split(l, "\t")[2])
		if strings.HasSuffix(string(text), " (Client.Timeout exceeded while awaiting headers)") {
			seen[l] = true
		}
	}
	lines := make([]string, 0, len(seen))
	for l := range seen {
		lines = append(lines, l)
	}
	sort.Strings(lines)
	fmt.Print(strings.Join(lines, ""))
}

func main() {
	if len(os.Args) > 1 && os.Args[1] == "ctx" {
		ctxVectors()
		return
	}
	if len(os.Args) > 1 && os.Args[1] == "child" {
		sends, _ := strconv.Atoi(os.Args[2])
		timeout, _ := strconv.Atoi(os.Args[3])
		child(sends, timeout)
		return
	}
	proxyVectors()
	idnaVectors()
	decodeVectors()
	ctxVectors()

	page := "<html><head><title>T</title></head><body></body></html>"
	html := []string{"Content-Type: text/html; charset=utf-8"}
	big := "<html><head><title>big</title></head>" + strings.Repeat("0123456789abcdef", 40000)
	zipped := gz(page)
	previews := []scenario{
		{name: "preview plain", url: "http://127.0.0.1:PORT0/a/b?q=1", listeners: 1, conns: one(step{reply: reply("200 OK", html, page)})},
		{name: "preview gzip", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", append(html, "Content-Encoding: gzip"), zipped)})},
		{name: "preview gzip chunked", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: chunked("200 OK", append(html, "Content-Encoding: gzip"), zipped[:7], zipped[7:20], zipped[20:])})},
		{name: "preview gzip upper case", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", append(html, "Content-Encoding: GZIP"), zipped)})},
		{name: "preview x-gzip is not decoded", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", append(html, "Content-Encoding: x-gzip"), zipped)})},
		{name: "preview deflate is not decoded", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", append(html, "Content-Encoding: deflate"), "raw")})},
		{name: "preview gzip two members", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", append(html, "Content-Encoding: gzip"), gz("<html><head>", "<title>two</title></head>"))})},
		{name: "preview gzip empty body", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", append(html, "Content-Encoding: gzip"), "")})},
		{name: "preview gzip until close", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{close: true, reply: "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Encoding: gzip\r\n\r\n" + zipped})},
		{name: "preview gzip corrupt", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", append(html, "Content-Encoding: gzip"), "this is not gzip data at all")})},
		{name: "preview gzip truncated", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", append(html, "Content-Encoding: gzip"), zipped[:len(zipped)-9])})},
		{name: "preview gzip oversized", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", append(html, "Content-Encoding: gzip"), gz(big))})},
		{name: "preview oversized", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("200 OK", html, big)})},
		{name: "preview chunked with extension and trailer", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nTransfer-Encoding: chunked\r\nTrailer: X-T\r\n\r\n5;ext=1\r\n<html\r\n6\r\n><head\r\n0\r\nX-T: v\r\n\r\n"})},
		{name: "preview until close", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{close: true, reply: "HTTP/1.0 200 OK\r\nContent-Type: text/html\r\n\r\n" + page})},
		{name: "preview informational first", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: "HTTP/1.1 103 Early Hints\r\nLink: </s.css>\r\n\r\n" + reply("200 OK", html, page)})},
		{name: "preview 204", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: "HTTP/1.1 204 No Content\r\nContent-Type: text/html\r\n\r\n"})},
		{name: "preview 404", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("404 Not Found", html, "gone")})},
		{name: "preview folded header and odd spacing", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: "HTTP/1.1 200  OK \r\ncontent-TYPE:   text/html  \r\nX-Long: a\r\n  b\r\nContent-Length: 4\r\n\r\nbody"})},
		{name: "preview closes without answer", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{close: true, reply: ""})},
		{name: "preview garbage answer", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{close: true, reply: "garbage\r\n\r\n"})},
		{name: "preview bad status code", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{close: true, reply: "HTTP/1.1 2x0 OK\r\n\r\n"})},
		{name: "preview bad content length", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{close: true, reply: "HTTP/1.1 200 OK\r\nContent-Length: 1x\r\n\r\nbody"})},
		{name: "preview short body", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{close: true, reply: "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 100\r\n\r\n<html>"})},
		{name: "preview slow head", url: "http://127.0.0.1:PORT0/", timeoutMs: 500, listeners: 1, conns: one(step{delay: 1500, reply: reply("200 OK", html, page)})},
		{name: "preview slow body", url: "http://127.0.0.1:PORT0/", timeoutMs: 600, listeners: 1, conns: one(step{reply: "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 100\r\n\r\n<html>"}, step{})},
		{name: "preview redirect chain", url: "http://127.0.0.1:PORT0/start?x=1", listeners: 3, conns: []connScript{
			{0, "http", []step{{reply: reply("302 Found", []string{"Location: http://127.0.0.1:PORT1/b?y=2#frag"}, "moved")}}},
			{1, "http", []step{{reply: reply("301 Moved Permanently", []string{"Location: http://user:pw@localhost:PORT2/c"}, "")}}},
			{2, "http", []step{{reply: reply("200 OK", html, page)}}},
		}},
		{name: "preview relative redirects 303 307 308", url: "http://127.0.0.1:PORT0/dir/start", listeners: 1, conns: []connScript{
			{0, "http", []step{{reply: reply("307 Temporary Redirect", []string{"Location: next"}, "")}}},
			{0, "http", []step{{reply: reply("308 Permanent Redirect", []string{"Location: ../up?z"}, "")}}},
			{0, "http", []step{{reply: reply("200 OK", html, page)}}},
		}},
		{name: "preview third redirect refused", url: "http://127.0.0.1:PORT0/0", listeners: 1, conns: []connScript{
			{0, "http", []step{{reply: reply("302 Found", []string{"Location: /1"}, "")}}},
			{0, "http", []step{{reply: reply("303 See Other", []string{"Location: /2"}, "")}}},
			{0, "http", []step{{reply: reply("302 Found", []string{"Location: /3"}, "")}}},
			{0, "http", []step{{reply: reply("200 OK", html, page)}}},
		}},
		{name: "preview redirect without location", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("302 Found", html, "nowhere")})},
		{name: "preview redirect to another scheme", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("302 Found", []string{"Location: ftp://127.0.0.1/x"}, "")})},
		{name: "preview 300 and 305 are answers", url: "http://127.0.0.1:PORT0/", listeners: 1, conns: one(step{reply: reply("305 Use Proxy", []string{"Location: /x"}, "")})},
		{name: "preview idn host", url: "http://B\u00fccher.Example:PORT0/p", listeners: 1, conns: one(step{reply: reply("200 OK", html, page)})},
		{name: "preview idn redirect", url: "http://127.0.0.1:PORT0/", listeners: 2, conns: []connScript{
			{0, "http", []step{{reply: reply("302 Found", []string{"Location: http://\u65e5\u672c\u8a9e.example:PORT1/\u00fc?q=\u00e9"}, "")}}},
			{1, "http", []step{{reply: reply("200 OK", html, page)}}},
		}},
		{name: "preview tls hello", url: "https://b\u00fccher.example:PORT0/", listeners: 1, conns: one(step{mode: "tls", close: true})},
		{name: "preview tls hello ip", url: "https://127.0.0.1:PORT0/", listeners: 1, conns: one(step{mode: "tls", close: true})},
	}
	for _, sc := range previews {
		sc.client = "preview"
		if sc.timeoutMs == 0 {
			sc.timeoutMs = 8000
		}
		for i := range sc.conns {
			for j := range sc.conns[i].steps {
				if sc.conns[i].steps[j].mode == "" {
					sc.conns[i].steps[j].mode = "http"
				}
			}
		}
		run(sc)
	}

	jsonh := []string{"Content-Type: application/json"}
	okID := func(id string) string { return reply("200 OK", jsonh, `{"id":"`+id+`"}`) }
	base := "http://127.0.0.1:PORT0/"
	emails := []scenario{
		{name: "email keep-alive", url: base, sends: 3, listeners: 1, conns: one(step{reply: okID("a")}, step{reply: chunked("200 OK", jsonh, `{"id"`, `:"b"}`)}, step{reply: okID("c")})},
		{name: "email gzip answer", url: base, sends: 2, listeners: 1, conns: one(step{reply: reply("200 OK", append(jsonh, "Content-Encoding: gzip"), gz(`{"id":"zipped"}`))}, step{reply: okID("after")})},
		{name: "email connection close", url: base, sends: 2, listeners: 1, conns: []connScript{
			{0, "http", []step{{close: true, reply: reply("200 OK", append(jsonh, "Connection: close"), `{"id":"a"}`)}}},
			{0, "http", []step{{reply: okID("b")}}},
		}},
		{name: "email idle connection closed by the server", url: base, sends: 2, listeners: 1, conns: []connScript{
			{0, "http", []step{{close: true, reply: okID("a")}}},
			{0, "http", []step{{reply: okID("b")}}},
		}},
		{name: "email unread tail is drained", url: base, sends: 2, listeners: 1, conns: one(
			step{reply: reply("200 OK", jsonh, `{"id":"a"}`+strings.Repeat(" ", 3000))}, step{reply: okID("b")})},
		{name: "email unread chunked tail is drained", url: base, sends: 2, listeners: 1, conns: one(
			step{reply: chunked("200 OK", jsonh, `{"id":"a"}`, strings.Repeat(" ", 2000), "tail")}, step{reply: okID("b")})},
		{name: "email stalled tail closes the connection", url: base, sends: 2, listeners: 1, conns: []connScript{
			{0, "http", []step{{reply: "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 5000\r\n\r\n" + `{"id":"a"}`}}},
			{0, "http", []step{{reply: okID("b")}}},
		}},
		{name: "email error body tail", url: base, sends: 2, listeners: 1, conns: one(
			step{reply: reply("500 Internal Server Error", jsonh, `{"message":"boom"}`+strings.Repeat("\n", 700))}, step{reply: okID("b")})},
		{name: "email base path", url: "http://127.0.0.1:PORT0/v1/x?q=1", sends: 1, listeners: 1, conns: one(step{reply: okID("a")})},
		{name: "email 204", url: base, sends: 2, listeners: 1, conns: one(step{reply: "HTTP/1.1 204 No Content\r\n\r\n"}, step{reply: okID("b")})},
		{name: "email empty 200", url: base, sends: 1, listeners: 1, conns: one(step{reply: reply("200 OK", jsonh, "")})},
		{name: "email 301 same host", url: base, sends: 2, listeners: 1, conns: one(
			step{reply: reply("301 Moved Permanently", []string{"Location: /moved"}, "")}, step{reply: okID("moved")},
			step{reply: reply("302 Found", []string{"Location: /again?x=1"}, "see other")}, step{reply: okID("again")})},
		{name: "email 303 other host", url: base, sends: 1, listeners: 2, conns: []connScript{
			{0, "http", []step{{reply: reply("303 See Other", []string{"Location: http://localhost:PORT1/elsewhere"}, "")}}},
			{1, "http", []step{{reply: okID("elsewhere")}}},
		}},
		{name: "email 307 is the answer", url: base, sends: 1, listeners: 1, conns: one(step{reply: reply("307 Temporary Redirect", []string{"Location: /moved"}, "")})},
		{name: "email 308 is the answer", url: base, sends: 1, listeners: 1, conns: one(step{reply: reply("308 Permanent Redirect", append(jsonh, "Location: /moved"), `{"message":"go there"}`)})},
		{name: "email redirect loop", url: base, sends: 1, listeners: 1, conns: one(
			step{reply: reply("302 Found", []string{"Location: /1"}, "")}, step{reply: reply("302 Found", []string{"Location: /2"}, "")},
			step{reply: reply("302 Found", []string{"Location: /3"}, "")}, step{reply: reply("302 Found", []string{"Location: /4"}, "")},
			step{reply: reply("302 Found", []string{"Location: /5"}, "")}, step{reply: reply("302 Found", []string{"Location: /6"}, "")},
			step{reply: reply("302 Found", []string{"Location: /7"}, "")}, step{reply: reply("302 Found", []string{"Location: /8"}, "")},
			step{reply: reply("302 Found", []string{"Location: /9"}, "")}, step{reply: reply("302 Found", []string{"Location: /10"}, "")},
			step{reply: reply("302 Found", []string{"Location: /11"}, "")})},
		{name: "email 409 immutable", url: base, sends: 2, listeners: 1, conns: one(
			step{reply: reply("409 Conflict", jsonh, `{"statusCode":409,"name":"invalid_idempotent_request","message":"changed"}`)},
			step{reply: reply("409 Conflict", jsonh, `{"statusCode":409,"name":"concurrent_idempotent_requests","message":"busy"}`)})},
		{name: "email provider errors", url: base, sends: 5, listeners: 1, conns: one(
			step{reply: reply("429 Too Many Requests", append(jsonh, "ratelimit-limit: 2", "ratelimit-remaining: 0", "ratelimit-reset: 1", "retry-after: 1"), `{"message":"slow down"}`)},
			step{reply: reply("422 Unprocessable Entity", jsonh, `{"statusCode":422,"name":"validation_error","message":"bad <to>"}`)},
			step{reply: reply("400 Bad Request", []string{"Content-Type: text/plain"}, "nope")},
			step{reply: reply("500 Internal Server Error", jsonh, `{"message":""}`)},
			step{reply: reply("503 Service Unavailable", jsonh, `not json`)})},
		{name: "email slow answer", url: base, sends: 1, timeoutMs: 500, listeners: 1, conns: one(step{delay: 1500, reply: okID("late")})},
		{name: "email closes without answer", url: base, sends: 1, listeners: 1, conns: one(step{close: true, reply: ""})},
		// A 2xx whose body stops coming: the decoder's read ends with the
		// context's deadline; with a syntax error already read, that error
		// comes first and nothing is waited for.
		{name: "email 2xx body stalls", url: base, sends: 1, timeoutMs: 600, listeners: 1, conns: one(step{reply: "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n" + `{"id":"a`})},
		{name: "email 2xx number stalls", url: base, sends: 1, timeoutMs: 600, listeners: 1, conns: one(step{reply: "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n12"})},
		{name: "email 2xx syntax error then stall", url: base, sends: 1, timeoutMs: 5000, listeners: 1, conns: one(step{reply: "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n" + `{"id":x`})},
		{name: "email 2xx chunked body stalls", url: base, sends: 1, timeoutMs: 600, listeners: 1, conns: one(step{reply: "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"id\r\n"})},
		// A 2xx whose connection is reset inside the body: the read's error.
		{name: "email 2xx body reset", url: base, sends: 1, listeners: 1, conns: one(step{reset: true, reply: "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n" + `{"id":"a`})},
		{name: "email 2xx syntax error then reset", url: base, sends: 1, listeners: 1, conns: one(step{reset: true, reply: "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n" + `{"id" 1`})},
		{name: "email 2xx body cut short", url: base, sends: 1, listeners: 1, conns: one(step{close: true, reply: "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n" + `{"id":"a`})},
		{name: "email 500 body reset", url: base, sends: 1, listeners: 1, conns: one(step{reset: true, reply: "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n" + `{"message":"bo`})},
		{name: "email kept connection closed without answer", url: base, sends: 3, listeners: 1, conns: []connScript{
			{0, "http", []step{{reply: okID("a")}, {close: true, reply: ""}}},
			{0, "http", []step{{reply: okID("c")}}},
		}},
		{name: "email redirect retried on a dead kept connection", url: base, sends: 1, listeners: 1, conns: []connScript{
			{0, "http", []step{{reply: reply("301 Moved Permanently", []string{"Location: /moved"}, "")}, {close: true, reply: ""}}},
			{0, "http", []step{{reply: okID("moved")}}},
		}},
		{name: "email garbage answer", url: base, sends: 1, listeners: 1, conns: one(step{close: true, reply: "garbage\r\n\r\n"})},
		{name: "email http proxy", url: "http://resend.example.test/api/", httpProxy: "http://user:p%40ss@127.0.0.1:PORT0", sends: 2, listeners: 1, conns: one(step{reply: okID("a")}, step{reply: okID("b")})},
		{name: "email proxy without scheme", url: "http://resend.example.test:8080/", httpProxy: "127.0.0.1:PORT0", sends: 1, listeners: 1, conns: one(step{reply: okID("a")})},
		{name: "email proxy bypassed for loopback", url: base, httpProxy: "http://127.0.0.1:PORT1", sends: 1, listeners: 2, conns: one(step{reply: okID("direct")})},
		{name: "email no_proxy", url: "http://localhost:PORT0/", httpProxy: "http://127.0.0.1:PORT1", noProx: "example.test", sends: 1, listeners: 2, conns: one(step{reply: okID("direct")})},
		{name: "email connect refused by proxy", url: "https://resend.example.test/", httpsProxy: "http://user:pw@127.0.0.1:PORT0", sends: 1, listeners: 1, conns: one(step{close: true, reply: "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"})},
		{name: "email connect then tls", url: "https://resend.example.test:8443/", httpsProxy: "http://127.0.0.1:PORT0", sends: 1, listeners: 1, conns: one(step{reply: "HTTP/1.1 200 Connection established\r\n\r\n"}, step{mode: "tls", close: true})},
		{name: "email https proxy hello", url: "http://resend.example.test/", httpProxy: "https://localhost:PORT0", sends: 1, listeners: 1, conns: one(step{mode: "tls", close: true})},
		{name: "email direct tls hello", url: "https://localhost:PORT0/", sends: 1, listeners: 1, conns: one(step{mode: "tls", close: true})},
		{name: "email socks5 proxy", url: "http://resend.example.test/", httpProxy: "socks5://user:pw@127.0.0.1:PORT0", sends: 2, listeners: 1, conns: []connScript{{0, "socks", []step{{reply: okID("a")}, {reply: okID("b")}}}}},
		{name: "email socks5 without credentials", url: "http://10.11.12.13:8080/", httpProxy: "socks5://127.0.0.1:PORT0", sends: 1, listeners: 1, conns: []connScript{{0, "socks", []step{{reply: okID("a")}}}}},
	}
	for _, sc := range emails {
		sc.client = "email"
		for i := range sc.conns {
			for j := range sc.conns[i].steps {
				if sc.conns[i].steps[j].mode == "" {
					sc.conns[i].steps[j].mode = "http"
				}
			}
		}
		run(sc)
	}
}

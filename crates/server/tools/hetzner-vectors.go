//go:build ignore

// Prints what hcloud-go v2.53.0 (HiChat's Hetzner client, on
// http.DefaultClient's rules: &http.Client{}) sends and answers for the
// cases the Rust port's tests replay (crates/server/src/ops/hetzner/tests.rs):
// redirects followed as net/http follows them, a body that ends early, too
// many redirects, and the proxy tunnel to the real endpoint refused (the
// only case that uses hcloud's constant endpoint; the proxy is a local
// listener, so nothing leaves the machine). Run from server/:
//
//	go run ../crates/server/tools/hetzner-vectors.go
//
// Lines: `case <name>`, then `request <hex head>` for each request the
// fake (or the proxy) received, then `result <hex text>`; PORT stands for
// the fake's port.
package main

import (
	"bufio"
	"context"
	"encoding/hex"
	"fmt"
	"net"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/hetznercloud/hcloud-go/v2/hcloud"
)

const serverOK = `{"server":{"id":42,"name":"lk","server_type":{"id":1,"name":"cpx31","cores":4}}}`

func reply(status, headers, body string) string {
	return "HTTP/1.1 " + status + "\r\nContent-Length: " + strconv.Itoa(len(body)) + "\r\n" + headers + "\r\n" + body
}

// fake answers the n-th connection with replies[n] (the last one again once
// they run out), one request per connection, and records the heads.
func fake(replies []string) (port int, heads func() []string) {
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		panic(err)
	}
	got := make(chan string, 64)
	go func() {
		for n := 0; ; n++ {
			c, err := l.Accept()
			if err != nil {
				return
			}
			br := bufio.NewReader(c)
			var head strings.Builder
			for {
				line, err := br.ReadString('\n')
				head.WriteString(line)
				if err != nil || line == "\r\n" {
					break
				}
			}
			got <- strings.TrimRight(head.String(), "\r\n")
			r := replies[min(n, len(replies)-1)]
			c.Write([]byte(r))
			c.Close()
		}
	}()
	port = l.Addr().(*net.TCPAddr).Port
	return port, func() []string {
		var out []string
		for {
			select {
			case h := <-got:
				out = append(out, h)
			case <-time.After(200 * time.Millisecond):
				return out
			}
		}
	}
}

func run(name string, port int, heads func() []string, client *hcloud.Client) {
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	server, _, err := client.Server.GetByID(ctx, 42)
	text := ""
	switch {
	case err != nil:
		text = "err " + err.Error()
	case server == nil:
		text = "none"
	default:
		text = "cores " + strconv.Itoa(server.ServerType.Cores)
	}
	p := strconv.Itoa(port)
	fmt.Printf("case\t%s\n", name)
	for _, h := range heads() {
		fmt.Printf("request\t%s.\n", hex.EncodeToString([]byte(strings.ReplaceAll(h, p, "PORT"))))
	}
	fmt.Printf("result\t%s.\n", hex.EncodeToString([]byte(strings.ReplaceAll(text, p, "PORT"))))
}

func local(port int) *hcloud.Client {
	return hcloud.NewClient(hcloud.WithToken("tok-123"), hcloud.WithEndpoint("http://127.0.0.1:"+strconv.Itoa(port)+"/v1"),
		hcloud.WithBackoffFunc(func(int) time.Duration { return 2 * time.Millisecond }))
}

func main() {
	// ProxyFromEnvironment reads the environment once: set it first. Only
	// https:// requests go to it; the local fakes are http://.
	pport, pheads := fake([]string{"HTTP/1.1 403 Forbidden\r\n\r\n"})
	os.Setenv("HTTPS_PROXY", "http://127.0.0.1:"+strconv.Itoa(pport))
	os.Unsetenv("HTTP_PROXY")
	os.Unsetenv("NO_PROXY")
	run("proxy refuses the tunnel", pport, pheads, hcloud.NewClient(hcloud.WithToken("tok-123")))

	json := "Content-Type: application/json\r\n"
	port, heads := fake([]string{
		reply("302 Found", "Location: /v1/servers/43\r\n", ""),
		reply("200 OK", json, serverOK),
	})
	run("a redirect is followed", port, heads, local(port))

	port, heads = fake([]string{reply("301 Moved Permanently", "Location: /v1/again\r\n", "")})
	run("too many redirects", port, heads, local(port))

	port, heads = fake([]string{"HTTP/1.1 200 OK\r\n" + json + "Content-Length: 100\r\n\r\n{\"server\""})
	run("the body ends early", port, heads, local(port))

	port, heads = fake([]string{"HTTP/1.1 503 Service Unavailable\r\n" + json + "Content-Length: 100\r\n\r\n{\"error\""})
	run("an error body ends early", port, heads, local(port))
}

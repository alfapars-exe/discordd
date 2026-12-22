//go:build ignore

// Writes vectors for crates/server/src/uploads/httpproxy.rs: what
// golang.org/x/net/http/httpproxy (the package http.ProxyFromEnvironment
// uses) answers for a list of HTTPS_PROXY, HTTP_PROXY and NO_PROXY values
// and request URLs, non-ASCII names included, and the name net/http dials
// for a proxy URL (canonicalAddr's idnaASCIIFromURL, transport.go). Run from
// server/:
//
//	GOFLAGS=-mod=mod GOPROXY=off go run ../crates/server/tools/httpproxy-vectors.go > ../crates/server/tests/httpproxy_go_vectors.json
package main

import (
	"encoding/json"
	"fmt"
	"net/url"
	"os"
	"unicode/utf8"

	"golang.org/x/net/http/httpproxy"
	"golang.org/x/net/idna"
)

type vector struct {
	HTTPSProxy string `json:"https_proxy"`
	HTTPProxy  string `json:"http_proxy"`
	NoProxy    string `json:"no_proxy"`
	CGI        bool   `json:"cgi"`
	URL        string `json:"url"`
	Proxy      string `json:"proxy"`
}

var noProxy = []string{
	"", "*", " * ", "*,foo", "foo,*", "foo, * ,bar", "**",
	"api.klipy.com", "klipy.com", ".klipy.com", "*.klipy.com", "*.api.klipy.com", ".api.klipy.com",
	"API.KLIPY.COM", " api.klipy.com ", "\tklipy.com\t", "api.klipy.com:443", "api.klipy.com:8443",
	"klipy.com:443", ".klipy.com:443", "*.klipy.com:8443", "*.klipy.com:443", "KLIPY.com:443",
	"com", ".com", "lipy.com", "ipy.com", "*klipy.com", "x*.klipy.com", "*.*.klipy.com", "..klipy.com",
	"*.", ".", "*.:443", ":443", "api.klipy.com:", "[api.klipy.com]:443", "api.klipy.com:https",
	"api.klipy.com.", "klipy.com,", ",,", ",klipy.com", "example.org, api.klipy.com",
	"example.org api.klipy.com", "example.org;api.klipy.com", "example.org,klipy.com:8443,other.test",
	"1.2.3.4", "1.2.3.4:80", "1.2.3.4:443", "1.2.3.0/24", "1.2.3.4/32", "1.2.3.4/33", "1.2.3.4/08",
	"1.2.3.0/024", "1.2.3.4/", "/24", "1.2.3.4/-1", "1.2.3.4/+8", "01.2.3.4", "1.2.3", "1.2.3.4.5",
	"1.2.3.0/24:80", "10.0.0.0/8", "0.0.0.0/0", "::/0", "::1", "[::1]", "[::1]:80", "[::1]:443",
	"2001:db8::/32", "2001:DB8::/32", "2001:db8::1", "[2001:db8::1]:443", "[2001:db8::1]:8443",
	"[2001:db8::1]", "2001:db8::1:443", "::ffff:1.2.3.4", "::ffff:1.2.3.0/120", "::ffff:102:304",
	"[::ffff:1.2.3.4]:80", "fe80::1%eth0", "fe80::/10", "localhost", "127.0.0.1", "127.0.0.0/8",
	"1.2.3.4,klipy.com", "klipy.com,1.2.3.0/24,[2001:db8::1]:8443",
	"::ffff:1.2.3.0/90", "::ffff:0:0/96", "::ffff:1.2.3.0/104", "::ffff:1.2.3.0/128", "::/96",
	// contract/parity/gif.mjs: entries that look like api.klipy.com and do
	// not name it.
	"*.klipy.org, klipy.com:8443 ,.api.klipy.com,10.0.0.0/8,[::1],api.klipy.com.evil.test,api.klipy.com:80",
	// Names that are not ASCII: compared in their IDNA form.
	"bücher.example", "*.bücher.example", ".BÜCHER.example", "xn--bcher-kva.example", "bücher.example:8443",
	"ⓑücher.example", "a\u200db.example", "例え.テスト", "xn--r8jz45g.xn--zckzah", "bü_cher.example", "-bücher.example",
}

var targets = []string{
	"https://api.klipy.com/x", "https://api.klipy.com:443/x", "https://api.klipy.com:8443/x",
	"https://klipy.com/", "https://xklipy.com/", "https://sub.api.klipy.com/", "https://API.KLIPY.COM/",
	"https://api.klipy.com./", "http://api.klipy.com/", "http://api.klipy.com:443/", "http://klipy.com:8443/",
	"https://1.2.3.4/", "https://1.2.3.4:80/", "http://1.2.3.4/", "https://1.2.3.5/", "https://1.2.4.4/",
	"https://[2001:db8::1]/", "https://[2001:db8::1]:8443/", "https://[2001:db9::1]/",
	"https://[::ffff:1.2.3.4]/", "http://[::ffff:1.2.3.4]/", "https://localhost/", "https://localhost:9/",
	"https://LOCALHOST/", "https://localhost./", "https://127.0.0.1/", "https://127.9.9.9:1/",
	"https://[::1]/", "https://[::1]:80/", "https://[::ffff:127.0.0.1]/", "https://10.1.2.3/",
	"https://[fe80::1%25eth0]/", "ftp://api.klipy.com/", "https://com/",
	"https://bücher.example/", "https://xn--bcher-kva.example/", "https://sub.bücher.example/",
	"https://BÜCHER.example/", "https://bücher.example:8443/", "https://a\u200db.example/",
	"https://例え.テスト/", "https://bü_cher.example/", "https://-bücher.example/",
}

// Proxy URLs whose host net/http converts before it dials.
var hopProxies = []string{
	"http://proxy.test:3128", "http://bücher.example:3128", "https://BÜCHER.example", "socks5://例え.テスト",
	"http://ⓑücher.example:1", "http://a\u200db.example:1", "http://bü_cher.example:1", "http://-bücher.example:1",
	"http://xn--bcher-kva.example:1", "http://[2001:db8::2]:3128", "http://1.2.3.4:3128",
}

type hop struct {
	Proxy string `json:"proxy"`
	Host  string `json:"host"`
}

// net/http's idnaASCII.
func idnaASCII(v string) string {
	ascii := true
	for i := 0; i < len(v); i++ {
		if v[i] >= utf8.RuneSelf {
			ascii = false
		}
	}
	if ascii {
		return v
	}
	if a, err := idna.Lookup.ToASCII(v); err == nil {
		return a
	}
	return v
}

var proxies = []string{
	"", "proxy.test", "proxy.test:3128", "http://proxy.test", "https://proxy.test", "socks5://proxy.test",
	"socks5h://u:p@proxy.test:1", "HTTP://Proxy.Test:3128", "http://u:p@proxy.test:3128/path?q#f",
	"http://u@proxy.test:3128", "http://:p@proxy.test:3128", "http://u:@proxy.test:3128",
	"http://u%20x:p%40y@proxy.test:3128", "localhost:3128", "127.0.0.1:3128", "[::1]:3128", "//proxy.test",
	"http://", "http:// bad", "proxy test", "ftp://proxy.test", "ftp://proxy.test:21", "http://proxy.test:port",
	"http://[::1", "user:pass@proxy.test:3128", "%zz", ":3128", "http://proxy.test:3128:1", "1.2.3.4",
	"1.2.3.4:3128", "socks5://", "unix:///tmp/x", "http://proxy.test:", "https://proxy.test:8443",
	"http://[2001:db8::2]:3128", "http://[2001:db8::2]", "proxy.test:3128/path", "http:proxy.test",
	"http:/proxy.test", " http://proxy.test", "http://proxy.test ", "\x7f",
}

func main() {
	var out []vector
	add := func(https, plain, no string, cgi bool, raw string) {
		f := (&httpproxy.Config{HTTPSProxy: https, HTTPProxy: plain, NoProxy: no, CGI: cgi}).ProxyFunc()
		u, err := url.Parse(raw)
		if err != nil {
			panic(err)
		}
		p, err := f(u)
		v := vector{HTTPSProxy: https, HTTPProxy: plain, NoProxy: no, CGI: cgi, URL: raw}
		switch {
		case err != nil:
			v.Proxy = "error"
		case p != nil:
			v.Proxy = p.String()
		}
		out = append(out, v)
	}
	for _, no := range noProxy {
		for _, t := range targets {
			add("http://proxy.test:3128", "http://plain.test:8080", no, false, t)
		}
	}
	for _, p := range proxies {
		for _, t := range []string{"https://api.klipy.com/", "http://api.klipy.com/"} {
			add(p, p, "", false, t)
			add(p, p, "", true, t)
		}
	}
	var hops []hop
	for _, p := range hopProxies {
		u, err := url.Parse(p)
		if err != nil {
			panic(err)
		}
		hops = append(hops, hop{Proxy: p, Host: idnaASCII(u.Hostname())})
	}
	hopLine, err := json.Marshal(hops)
	if err != nil {
		panic(err)
	}
	os.Stdout.WriteString("{\"hops\":")
	os.Stdout.Write(hopLine)
	os.Stdout.WriteString(",\n\"vectors\":[\n")
	for i, v := range out {
		line, err := json.Marshal(v)
		if err != nil {
			panic(err)
		}
		os.Stdout.Write(line)
		if i+1 < len(out) {
			fmt.Print(",")
		}
		fmt.Println()
	}
	os.Stdout.WriteString("]}\n")
}

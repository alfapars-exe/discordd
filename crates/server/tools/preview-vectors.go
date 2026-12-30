//go:build ignore

// Prints vectors for the Rust link preview port (msgextras/preview.rs):
// parseOGMetadata over fixed HTML, the URL key GetPreview derives, and the
// relative-URL resolution fetchAndParse applies and isPrivateIP. From
// ogData through isPrivateIP the code below is copied verbatim from services/link_preview_service.go.
// Run from server/:
//
//	go run ../crates/server/tools/preview-vectors.go > ../crates/server/tests/preview_go_vectors.txt
//
// Lines: og <html> <title> <description> <image> <site> <favicon>,
// key <raw> <key or !>, ref <base> <ref> <result or !>, ip <addr> <0|1>;
// strings are hex with a trailing dot.
package main

import (
	"encoding/hex"
	"fmt"
	"io"
	"net"
	"net/url"
	"strings"

	"golang.org/x/net/html"
)

type ogData struct {
	title       string
	description string
	imageURL    string
	siteName    string
	faviconURL  string
}

// parseOGMetadata extracts OG/Twitter Card metadata from HTML.
// Priority: og:title > twitter:title > <title>, stops at <body>.
func parseOGMetadata(r io.Reader) ogData {
	var og ogData
	// Twitter Card values are collected separately and merged after parsing
	// so the documented priority (og:* > twitter:*) holds regardless of the
	// order the <meta> tags appear in the document. Previously a
	// twitter:title earlier in <head> would shadow a later og:title.
	var twTitle, twDesc, twImage string
	var htmlTitle string
	var metaDesc string
	var inTitle bool
	var inHead bool

	tokenizer := html.NewTokenizer(r)

	for {
		tt := tokenizer.Next()
		switch tt {
		case html.ErrorToken:
			goto done

		case html.StartTagToken, html.SelfClosingTagToken:
			tn, hasAttr := tokenizer.TagName()
			tagName := string(tn)

			switch tagName {
			case "head":
				inHead = true

			case "body":
				goto done

			case "title":
				if inHead {
					inTitle = true
				}

			case "meta":
				if !hasAttr {
					continue
				}
				attrs := readAttrs(tokenizer)
				prop := attrs["property"]
				name := attrs["name"]
				content := attrs["content"]

				if content == "" {
					continue
				}

				switch prop {
				case "og:title":
					if og.title == "" {
						og.title = content
					}
				case "og:description":
					if og.description == "" {
						og.description = content
					}
				case "og:image":
					if og.imageURL == "" {
						og.imageURL = content
					}
				case "og:site_name":
					if og.siteName == "" {
						og.siteName = content
					}
				}

				switch name {
				case "twitter:title":
					if twTitle == "" {
						twTitle = content
					}
				case "twitter:description":
					if twDesc == "" {
						twDesc = content
					}
				case "twitter:image":
					if twImage == "" {
						twImage = content
					}
				case "description":
					if metaDesc == "" {
						metaDesc = content
					}
				}

			case "link":
				if !hasAttr {
					continue
				}
				attrs := readAttrs(tokenizer)
				rel := strings.ToLower(attrs["rel"])
				href := attrs["href"]
				if href != "" && (rel == "icon" || rel == "shortcut icon") {
					if og.faviconURL == "" {
						og.faviconURL = href
					}
				}
			}

		case html.TextToken:
			if inTitle {
				htmlTitle = strings.TrimSpace(string(tokenizer.Text()))
			}

		case html.EndTagToken:
			tn, _ := tokenizer.TagName()
			if string(tn) == "title" {
				inTitle = false
			}
			if string(tn) == "head" {
				goto done
			}
		}
	}

done:
	// Merge in documented priority order: og:* > twitter:* > <title>/meta-desc.
	if og.title == "" {
		og.title = twTitle
	}
	if og.title == "" {
		og.title = htmlTitle
	}
	if og.description == "" {
		og.description = twDesc
	}
	if og.description == "" {
		og.description = metaDesc
	}
	if og.imageURL == "" {
		og.imageURL = twImage
	}

	if len(og.title) > 300 {
		og.title = og.title[:300]
	}
	if len(og.description) > 500 {
		og.description = og.description[:500]
	}

	return og
}

func readAttrs(t *html.Tokenizer) map[string]string {
	attrs := make(map[string]string)
	for {
		key, val, more := t.TagAttr()
		if len(key) > 0 {
			attrs[string(key)] = string(val)
		}
		if !more {
			break
		}
	}
	return attrs
}

// ssrfReservedCIDRs are ranges the stdlib net.IP helpers don't classify as
// private but which must still be blocked for SSRF: carrier-grade NAT,
// IETF protocol assignments, test/benchmark nets, and class-E reserved.
var ssrfReservedCIDRs = func() []*net.IPNet {
	nets := make([]*net.IPNet, 0, 7)
	for _, c := range []string{
		"100.64.0.0/10",   // RFC 6598 carrier-grade NAT
		"192.0.0.0/24",    // RFC 6890 IETF protocol assignments
		"192.0.2.0/24",    // TEST-NET-1
		"198.18.0.0/15",   // RFC 2544 benchmarking
		"198.51.100.0/24", // TEST-NET-2
		"203.0.113.0/24",  // TEST-NET-3
		"240.0.0.0/4",     // reserved (class E)
	} {
		if _, n, err := net.ParseCIDR(c); err == nil {
			nets = append(nets, n)
		}
	}
	return nets
}()

// isPrivateIP checks if an IP is in a private/reserved range (SSRF protection).
func isPrivateIP(ip net.IP) bool {
	if ip.IsLoopback() || ip.IsPrivate() || ip.IsLinkLocalUnicast() ||
		ip.IsLinkLocalMulticast() || ip.IsMulticast() || ip.IsUnspecified() {
		return true
	}
	// Normalise IPv4-mapped IPv6 (::ffff:a.b.c.d) so a v6 literal can't
	// smuggle a blocked v4 address (metadata/CGNAT) past the CIDR checks.
	if v4 := ip.To4(); v4 != nil {
		ip = v4
	}
	for _, n := range ssrfReservedCIDRs {
		if n.Contains(ip) {
			return true
		}
	}
	return false
}

func h(s string) string { return hex.EncodeToString([]byte(s)) + "." }

func key(raw string) string {
	parsed, err := url.Parse(raw)
	if err != nil || len(raw) > 4096 || parsed == nil || parsed.Host == "" || parsed.User != nil || (parsed.Scheme != "http" && parsed.Scheme != "https") {
		return "!"
	}
	parsed.Fragment = ""
	parsed.Host = strings.ToLower(parsed.Host)
	return h(parsed.String())
}

func ref(base, r string) string {
	b, err := url.Parse(base)
	if err != nil {
		return "!"
	}
	u, err := b.Parse(r)
	if err != nil {
		return "!"
	}
	return h(u.String())
}

var pages = []string{
	`<html><head><title> Plain &amp; title </title><meta name="description" content="meta desc"></head></html>`,
	`<head><meta property="og:title" content="OG"><meta name="twitter:title" content="TW"><title>T</title></head>`,
	`<head><meta name="twitter:title" content="TW first"><meta property="og:title" content="OG later"></head>`,
	`<head><meta name="twitter:description" content="tw d"><meta name="twitter:image" content="/i.png"><title>x</title></head>`,
	`<HEAD><META PROPERTY="OG:TITLE" CONTENT="upper"><Link Rel="ICON" HREF="/f.ico"></HEAD>`,
	`<head><title>a</title></head><body><meta property="og:title" content="late"></body>`,
	`<head><script>var s = "<title>no</title>";</script><title>yes</title></head>`,
	`<head><!-- <title>comment</title> --><title>after comment</title></head>`,
	`<head><title>&lt;b&gt; &#65;&#x42; &notanentity; &copy &eacute;x &amp</title></head>`,
	`<head><title>` + strings.Repeat("ç", 200) + `</title><meta name=description content="` + strings.Repeat("ab", 300) + `"></head>`,
	`<head><title>bad ` + "\xff\xfe" + ` bytes ` + "\x00" + ` nul</title></head>`,
	`<head><meta property=og:site_name content='Site &quot;N&quot;'><meta property="og:image" content="//cdn.example/x.png"><title>t</title></head>`,
	`<head><link rel="shortcut icon" href="a.ico"><link rel="apple-touch-icon" href="b.png"><title>t</title></head>`,
	`<head><link rel="apple-touch-icon" href="b.png"><link rel="icon" href="a.ico"><title>t</title></head>`,
	`<head><title>first</title><title>second</title></head>`,
	`<head><title>  </title><meta property="og:title" content="  "></head>`,
	`<head><textarea><title>in textarea</title></textarea><title>out</title></head>`,
	`<head><style>title{}</style><noscript><title>ns</title></noscript></head>`,
	`<!DOCTYPE html><html lang=en><head><meta charset=utf-8><title>doc` + "\r\n" + `type</title></head>`,
	`<head><title>unterminated`,
	`<head><meta property="og:title" content="a" content="b"><meta property="og:description"></head>`,
	`<head><![CDATA[<title>cdata</title>]]><title>real</title></head>`,
	`<head><title>x</title></head><meta property="og:title" content="after head">`,
	`<head><meta property="og:image" content="javascript:alert(1)"><title>js</title></head>`,
	`<head><svg><title>svg title</title></svg></head>`,
	`<head><meta name="Description" content="cap name"><meta name="description" content="second"><title>t</title></head>`,
	`<head><title>tab	and` + "\u00a0" + `nbsp` + "\u2003" + `</title></head>`,
	`<head><meta property="og:title" content="` + strings.Repeat("x", 299) + "é" + `"></head>`,
	`<head><title>&#0;&#x110000;&#128;&#x9F;&#xD800;</title></head>`,
	`<head><meta/property="og:title"/content="slash"/></head>`,
	`<head><meta property="og:title" content=unquoted&amp;value></head>`,
	`<title>no head</title>`,
	`<body><title>body first</title>`,
}

var raws = []string{
	"http://Example.COM/a/b?q=1#frag",
	"https://ÜBER.example/p",
	"https://example.com:443/%7Euser/a%2Fb?x=%zz",
	"HTTP://example.com/",
	"https://user:pw@example.com/",
	"ftp://example.com/",
	"//example.com/x",
	"https://",
	"https://[::1]:80/",
	"https://[fe80::1%25en0]/",
	"https://example.com/a b",
	"https://exa mple.com/",
	"https://example.com:99999/",
	"https://example.com:abc/",
	"http://example.com/path;p?#",
	"http://example.com?",
	"http://example.com/\u00e9?\u00e9#\u00e9",
	"https://youtube.com/watch?v=1",
	"http://example.com/%41%2f",
	"https://EXAMPLE.com:8080",
}

var refs = [][2]string{
	{"https://h.example/a/b/c", "/img/a.png"},
	{"https://h.example/a/b/c", "img.png"},
	{"https://h.example/a/b/c", "../x.png"},
	{"https://h.example/a/b/c", "../../../../x.png"},
	{"https://h.example/a/b/c", "//cdn.example/x.png"},
	{"https://h.example/a/b/c?q", "?z=1"},
	{"https://h.example/a/b/c", "#f"},
	{"https://h.example/a/", "./x/./y/../z"},
	{"https://h.example/a", "data:image/png;base64,AAA"},
	{"https://h.example/a", "javascript:alert(1)"},
	{"https://h.example/a", "%zz"},
	{"https://h.example/a", "a b.png"},
	{"https://h.example/a", "é.png"},
	{"https://h.example/a", ""},
	{"https://h.example/a/b", "."},
	{"https://h.example", "x"},
	{"https://h.example/a", "/%2e%2e/x"},
	{"https://h.example/a", "mailto:x@y"},
	{"https://h.example/a", ":x"},
	{"https://h.example/a", "/a:b"},
}

var ips = []string{"127.0.0.1", "10.1.2.3", "172.16.0.1", "172.32.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "100.128.0.1", "192.0.0.8", "192.0.2.1", "198.18.0.1", "198.51.100.2", "203.0.113.9", "240.0.0.1", "255.255.255.255", "224.0.0.1", "0.0.0.0", "8.8.8.8", "::1", "::", "fe80::1", "fc00::1", "ff02::1", "::ffff:10.0.0.1", "::ffff:100.64.0.1", "2001:db8::1", "2606:4700::1", "64:ff9b::a00:1"}

func main() {
	for _, p := range pages {
		og := parseOGMetadata(strings.NewReader(p))
		fmt.Println("og", h(p), h(og.title), h(og.description), h(og.imageURL), h(og.siteName), h(og.faviconURL))
	}
	for _, r := range raws {
		fmt.Println("key", h(r), key(r))
	}
	for _, r := range refs {
		fmt.Println("ref", h(r[0]), h(r[1]), ref(r[0], r[1]))
	}
	for _, a := range ips {
		p := 0
		if isPrivateIP(net.ParseIP(a)) {
			p = 1
		}
		fmt.Println("ip", a, p)
	}
	_ = io.EOF
}

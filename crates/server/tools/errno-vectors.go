//go:build ignore

// Prints what syscall.Errno(n).Error() gives on Linux for n in 0..=140, per
// architecture the server is built for, read from Go's own tables
// ($GOROOT/src/syscall/zerrors_linux_<arch>.go, the `errors` array) and
// Errno.Error's rule (syscall_unix.go): the table's text, or "errno N" for
// a number past the table or a hole in it. Parsing the source lets this
// run on any machine. Run from server/:
//
//	go run ../crates/server/tools/errno-vectors.go > ../crates/server/tests/errno_linux_go_vectors.txt
//
// Lines (tab separated): errno <arch> <n> <text>
package main

import (
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"path/filepath"
	"runtime"
	"strconv"
)

func table(arch string) map[int]string {
	path := filepath.Join(runtime.GOROOT(), "src", "syscall", "zerrors_linux_"+arch+".go")
	f, err := parser.ParseFile(token.NewFileSet(), path, nil, 0)
	if err != nil {
		panic(err)
	}
	out := map[int]string{}
	found := false
	for _, d := range f.Decls {
		g, ok := d.(*ast.GenDecl)
		if !ok || g.Tok != token.VAR {
			continue
		}
		for _, sp := range g.Specs {
			v := sp.(*ast.ValueSpec)
			if len(v.Names) != 1 || v.Names[0].Name != "errors" {
				continue
			}
			found = true
			for _, e := range v.Values[0].(*ast.CompositeLit).Elts {
				kv := e.(*ast.KeyValueExpr)
				n, err := strconv.Atoi(kv.Key.(*ast.BasicLit).Value)
				if err != nil {
					panic(err)
				}
				s, err := strconv.Unquote(kv.Value.(*ast.BasicLit).Value)
				if err != nil {
					panic(err)
				}
				out[n] = s
			}
		}
	}
	if !found {
		panic("no errors table in " + path)
	}
	return out
}

func main() {
	for _, arch := range []string{"amd64", "arm64"} {
		t := table(arch)
		for n := 0; n <= 140; n++ {
			s, ok := t[n]
			if !ok || s == "" {
				s = "errno " + strconv.Itoa(n)
			}
			fmt.Printf("errno\t%s\t%d\t%s\n", arch, n, s)
		}
	}
}

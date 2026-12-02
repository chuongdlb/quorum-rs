// symtool: list exported (and selected unexported) top-level symbols of a Go package directory,
// one per line: kind<TAB>name<TAB>receiver<TAB>file:line
package main

import (
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"sort"
	"strings"
)

func recvName(fd *ast.FuncDecl) string {
	if fd.Recv == nil || len(fd.Recv.List) == 0 {
		return ""
	}
	t := fd.Recv.List[0].Type
	if s, ok := t.(*ast.StarExpr); ok {
		t = s.X
	}
	switch x := t.(type) {
	case *ast.Ident:
		return x.Name
	case *ast.IndexExpr:
		if id, ok := x.X.(*ast.Ident); ok {
			return id.Name
		}
	}
	return "?"
}

func main() {
	dir := os.Args[1]
	all := len(os.Args) > 2 && os.Args[2] == "-all"
	fset := token.NewFileSet()
	files, _ := filepath.Glob(filepath.Join(dir, "*.go"))
	sort.Strings(files)
	for _, f := range files {
		if strings.HasSuffix(f, "_test.go") {
			continue
		}
		af, err := parser.ParseFile(fset, f, nil, parser.ParseComments)
		if err != nil {
			fmt.Fprintln(os.Stderr, err)
			continue
		}
		skip := false
		for _, cg := range af.Comments {
			for _, c := range cg.List {
				if strings.HasPrefix(c.Text, "// +build ignore") || strings.HasPrefix(c.Text, "//go:build ignore") {
					skip = true
				}
			}
		}
		if skip {
			continue
		}
		pos := func(p token.Pos) string { pp := fset.Position(p); return fmt.Sprintf("%s:%d", filepath.Base(pp.Filename), pp.Line) }
		for _, d := range af.Decls {
			switch x := d.(type) {
			case *ast.FuncDecl:
				if x.Name.IsExported() || all {
					r := recvName(x)
					if r != "" && !ast.IsExported(r) && !all {
						continue
					}
					k := "func"
					if r != "" {
						k = "method"
					}
					fmt.Printf("%s\t%s\t%s\t%s\n", k, x.Name.Name, r, pos(x.Pos()))
				}
			case *ast.GenDecl:
				for _, s := range x.Specs {
					switch sp := s.(type) {
					case *ast.TypeSpec:
						if sp.Name.IsExported() || all {
							fmt.Printf("type\t%s\t\t%s\n", sp.Name.Name, pos(sp.Pos()))
						}
					case *ast.ValueSpec:
						for _, n := range sp.Names {
							if n.IsExported() || (all && n.Name != "_") {
								k := "var"
								if x.Tok == token.CONST {
									k = "const"
								}
								fmt.Printf("%s\t%s\t\t%s\n", k, n.Name, pos(n.Pos()))
							}
						}
					}
				}
			}
		}
	}
}

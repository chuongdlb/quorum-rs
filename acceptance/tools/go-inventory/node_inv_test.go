package node

import (
	"context"
	"fmt"
	"reflect"
	"testing"
	"unicode"

	"github.com/ethereum/go-ethereum/internal/debug"
	"github.com/ethereum/go-ethereum/rpc"
)

func zzDump(ns string, rcvr interface{}) {
	ctxT := reflect.TypeOf((*context.Context)(nil)).Elem()
	errT := reflect.TypeOf((*error)(nil)).Elem()
	subT := reflect.TypeOf(rpc.Subscription{})
	isErr := func(t reflect.Type) bool { for t.Kind() == reflect.Ptr { t = t.Elem() }; return t.Implements(errT) }
	isSub := func(t reflect.Type) bool { for t.Kind() == reflect.Ptr { t = t.Elem() }; return t == subT }
	isCtx := func(t reflect.Type) bool { for t.Kind() == reflect.Ptr { t = t.Elem() }; return t == ctxT }
	v := reflect.ValueOf(rcvr)
	typ := v.Type()
	for m := 0; m < typ.NumMethod(); m++ {
		method := typ.Method(m)
		if method.PkgPath != "" { continue }
		ft := method.Func.Type()
		outs := ft.NumOut()
		ok := true
		switch {
		case outs > 2:
			ok = false
		case outs == 2:
			if isErr(ft.Out(0)) || !isErr(ft.Out(1)) { ok = false }
		}
		if !ok { continue }
		kind := "call"
		if ft.NumIn() >= 2 && outs == 2 && isCtx(ft.In(1)) && isSub(ft.Out(0)) && isErr(ft.Out(1)) { kind = "subscription" }
		name := []rune(method.Name); name[0] = unicode.ToLower(name[0])
		fmt.Printf("INV\t%s\t%s\t%s\t%s\n", ns, string(name), kind, typ.String())
	}
}

func TestZZAuditorInventory(t *testing.T) {
	zzDump("admin", &privateAdminAPI{})
	zzDump("admin", &publicAdminAPI{})
	zzDump("web3", &publicWeb3API{})
	zzDump("debug", debug.Handler)
}

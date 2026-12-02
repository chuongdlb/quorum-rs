package main

import (
	"context"
	"fmt"
	"reflect"
	"testing"
	"unicode"

	"github.com/ethereum/go-ethereum/consensus/clique"
	"github.com/ethereum/go-ethereum/consensus/ethash"
	istbackend "github.com/ethereum/go-ethereum/consensus/istanbul/backend"
	"github.com/ethereum/go-ethereum/eth"
	"github.com/ethereum/go-ethereum/eth/downloader"
	"github.com/ethereum/go-ethereum/eth/filters"
	"github.com/ethereum/go-ethereum/eth/tracers"
	"github.com/ethereum/go-ethereum/extension"
	"github.com/ethereum/go-ethereum/internal/ethapi"
	"github.com/ethereum/go-ethereum/les"
	vfluxclient "github.com/ethereum/go-ethereum/les/vflux/client"
	"github.com/ethereum/go-ethereum/permission"
	"github.com/ethereum/go-ethereum/plugin"
	"github.com/ethereum/go-ethereum/plugin/helloworld"
	"github.com/ethereum/go-ethereum/qlight"
	"github.com/ethereum/go-ethereum/raft"
	"github.com/ethereum/go-ethereum/rpc"
	signercore "github.com/ethereum/go-ethereum/signer/core"
	"github.com/ethereum/go-ethereum/p2p/simulations/adapters"
	pluginaccount "github.com/ethereum/go-ethereum/plugin/account"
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
	// internal/ethapi/backend.go GetAPIs (non-proxy variants are what a normal node registers)
	zzDump("eth", &ethapi.PublicEthereumAPI{})
	zzDump("eth", &ethapi.PublicBlockChainAPI{})
	zzDump("eth", &ethapi.PublicTransactionPoolAPI{})
	zzDump("eth(qlight-proxy)", &ethapi.PublicTransactionPoolProxyAPI{})
	zzDump("txpool", &ethapi.PublicTxPoolAPI{})
	zzDump("debug", &ethapi.PublicDebugAPI{})
	zzDump("debug", &ethapi.PrivateDebugAPI{})
	zzDump("eth", &ethapi.PublicAccountAPI{})
	zzDump("personal", &ethapi.PrivateAccountAPI{})
	zzDump("personal(qlight-proxy)", &ethapi.PrivateAccountProxyAPI{})
	zzDump("net", &ethapi.PublicNetAPI{})
	// eth/backend.go APIs
	zzDump("eth", &eth.PublicEthereumAPI{})
	zzDump("eth", &eth.PublicMinerAPI{})
	zzDump("eth", &downloader.PublicDownloaderAPI{})
	zzDump("miner", &eth.PrivateMinerAPI{})
	zzDump("eth", &filters.PublicFilterAPI{})
	zzDump("admin", &eth.PrivateAdminAPI{})
	zzDump("debug", &eth.PublicDebugAPI{})
	zzDump("debug", &eth.PrivateDebugAPI{})
	zzDump("qlight", &qlight.PrivateQLightAPI{})
	zzDump("debug", &tracers.API{})
	// consensus
	zzDump("eth(ethash)", &ethash.API{})
	zzDump("ethash", &ethash.API{})
	zzDump("clique", &clique.API{})
	zzDump("istanbul", &istbackend.API{})
	// quorum services
	zzDump("quorumExtension", &extension.PrivateExtensionAPI{})
	zzDump("quorumExtension(qlight-proxy)", &extension.PrivateExtensionProxyAPI{})
	zzDump("quorumPermission", &permission.QuorumControlsAPI{})
	zzDump("raft", &raft.PublicRaftAPI{})
	zzDump("admin(plugin)", &plugin.PluginManagerAPI{})
	zzDump("plugin@helloworld", &helloworld.ReloadablePluginHelloWorld{})
	// les
	zzDump("les", &les.PrivateLightAPI{})
	zzDump("les", &les.PrivateLightServerAPI{})
	zzDump("debug(les)", &les.PrivateDebugAPI{})
	zzDump("eth(les-client)", &les.LightDummyAPI{})
	zzDump("vflux", &vfluxclient.PrivateClientAPI{})
	zzDump("account(clef)", &signercore.SignerAPI{})
	zzDump("simulation(p2psim-exec-node)", adapters.SnapshotAPI{})
	it := reflect.TypeOf((*pluginaccount.CreatorService)(nil)).Elem()
	for i := 0; i < it.NumMethod(); i++ {
		n := []rune(it.Method(i).Name)
		n[0] = unicode.ToLower(n[0])
		fmt.Printf("INV\tplugin@account\t%s\tcall\t%s\n", string(n), it.String())
	}
	fmt.Printf("INV\trpc\tmodules\tcall\trpc.RPCService(builtin)\n")
}

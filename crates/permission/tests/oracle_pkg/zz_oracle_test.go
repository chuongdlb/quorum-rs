package permission

// Differential oracle for the Rust permission crate. It is not part of GoQuorum: the Rust test
// suite adds this file to the package with `go test -overlay` (the Go sources stay untouched),
// builds the test binary once and runs one scenario per process:
//
//	ORACLE_SCENARIO=<scenario.json> ORACLE_OUT=<result.json> permission.test -test.run TestOracleScenario
//
// The scenario fixes the permission model (v1/v2), the chain configuration (IsQuorum, QIP714Block,
// enhancedPermissioningEnabled transition) and a list of steps (API calls, transaction pool
// submissions, permission checks, node checks, empty blocks). Accounts are named and derived from
// fixed keys so Go and Rust see identical addresses (and identical contract addresses).

import (
	"crypto/ecdsa"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io/ioutil"
	"math/big"
	"os"
	"path/filepath"
	"reflect"
	"sort"
	"strings"
	"testing"
	"time"

	"github.com/ethereum/go-ethereum/accounts"
	"github.com/ethereum/go-ethereum/accounts/abi/bind"
	"github.com/ethereum/go-ethereum/accounts/abi/bind/backends"
	"github.com/ethereum/go-ethereum/accounts/keystore"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/common/hexutil"
	"github.com/ethereum/go-ethereum/consensus/ethash"
	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/eth"
	"github.com/ethereum/go-ethereum/internal/ethapi"
	"github.com/ethereum/go-ethereum/miner"
	"github.com/ethereum/go-ethereum/node"
	"github.com/ethereum/go-ethereum/p2p"
	"github.com/ethereum/go-ethereum/p2p/enode"
	"github.com/ethereum/go-ethereum/params"
	pcore "github.com/ethereum/go-ethereum/permission/core"
	ptype "github.com/ethereum/go-ethereum/permission/core/types"
	v1 "github.com/ethereum/go-ethereum/permission/v1"
	v1bind "github.com/ethereum/go-ethereum/permission/v1/bind"
	v2 "github.com/ethereum/go-ethereum/permission/v2"
	v2bind "github.com/ethereum/go-ethereum/permission/v2/bind"
)

var oracleNames = []string{"g", "a1", "a2", "a3", "a4", "a5"}

func oracleKey(name string) *ecdsa.PrivateKey {
	k, err := crypto.ToECDSA(crypto.Keccak256([]byte("permission-oracle-key-" + name)))
	if err != nil {
		panic(err)
	}
	return k
}

func oracleAddr(name string) common.Address {
	return crypto.PubkeyToAddress(oracleKey(name).PublicKey)
}

type oracleScenario struct {
	Model string `json:"model"` // v1 | v2
	// chain configuration
	IsQuorum   bool   `json:"isQuorum"`
	Qip714     *int64 `json:"qip714"`     // QIP714Block
	Transition *int64 `json:"transition"` // block of a transition with enhancedPermissioningEnabled=true
	// files for the file based permissioning (permissioned-nodes.json, disallowed-nodes.json)
	Permissioned []string                 `json:"permissioned"`
	Disallowed   []string                 `json:"disallowed"`
	Steps        []map[string]interface{} `json:"steps"`
}

type oracleCtx struct {
	t       *testing.T
	sc      *oracleScenario
	ctrl    *PermissionCtrl
	api     *QuorumControlsAPI
	backend *backends.SimulatedBackend
	datadir string
	names   map[common.Address]string
}

func (c *oracleCtx) addr(n string) common.Address {
	if n == "" || n == "create" {
		return common.Address{}
	}
	if strings.HasPrefix(n, "0x") {
		return common.HexToAddress(n)
	}
	return oracleAddr(n)
}

func oracleSetup(t *testing.T, sc *oracleScenario) *oracleCtx {
	ksdir, _, err := tmpKeyStore(false)
	if err != nil {
		t.Fatalf("failed to create keystore: %v", err)
	}
	nodeKey, _ := crypto.GenerateKey()
	guardianKey = oracleKey("g")
	stack, _ = node.New(&node.Config{
		DataDir:           "",
		KeyStoreDir:       ksdir,
		UseLightweightKDF: true,
		P2P:               p2p.Config{PrivateKey: nodeKey},
	})
	ksbackend := stack.AccountManager().Backends(keystore.KeyStoreType)[0].(*keystore.KeyStore)
	alloc := map[common.Address]core.GenesisAccount{}
	for _, n := range oracleNames {
		acct, err := ksbackend.ImportECDSA(oracleKey(n), "foo")
		if err != nil {
			t.Fatal(err)
		}
		if err := ksbackend.TimedUnlock(acct, "foo", 0); err != nil {
			t.Fatal("failed to unlock")
		}
		alloc[acct.Address] = core.GenesisAccount{Balance: big.NewInt(100000000000000)}
		if n == "g" {
			guardianAccount = acct
			guardianAddress = acct.Address
		}
	}
	cfg := *params.AllEthashProtocolChanges
	cfg.IsQuorum = sc.IsQuorum
	if sc.Qip714 != nil {
		cfg.QIP714Block = big.NewInt(*sc.Qip714)
	}
	if sc.Transition != nil {
		yes := true
		cfg.Transitions = []params.Transition{{Block: big.NewInt(*sc.Transition), EnhancedPermissioningEnabled: &yes}}
	}
	ethConf := &eth.Config{
		Genesis: &core.Genesis{Config: &cfg, GasLimit: 10000000000, Alloc: alloc},
		Miner:   miner.Config{Etherbase: guardianAddress},
		Ethash:  ethash.Config{PowMode: ethash.ModeTest},
	}
	if _, err = eth.New(stack, ethConf); err != nil {
		t.Fatalf("failed to register Ethereum protocol: %v", err)
	}
	if err := stack.Lifecycle(&ethereum); err != nil {
		t.Fatal(err)
	}
	sb := backends.NewSimulatedBackendFrom(ethereum)
	contrBackend = sb
	tr, _ := bind.NewKeyedTransactorWithChainID(guardianKey, ethereum.BlockChain().Config().ChainID)
	// a Quorum chain (IsQuorum) without the gas price block only accepts a zero gas price
	tr.GasPrice = big.NewInt(0)
	if sc.Model == "v2" {
		var inst *v2bind.PermUpgr
		permUpgrAddress, _, inst, err = v2bind.DeployPermUpgr(tr, sb, guardianAddress)
		must(t, err)
		permInterfaceAddress, _, _, err = v2bind.DeployPermInterface(tr, sb, permUpgrAddress)
		must(t, err)
		nodeManagerAddress, _, _, err = v2bind.DeployNodeManager(tr, sb, permUpgrAddress)
		must(t, err)
		roleManagerAddress, _, _, err = v2bind.DeployRoleManager(tr, sb, permUpgrAddress)
		must(t, err)
		accountManagerAddress, _, _, err = v2bind.DeployAcctManager(tr, sb, permUpgrAddress)
		must(t, err)
		orgManagerAddress, _, _, err = v2bind.DeployOrgManager(tr, sb, permUpgrAddress)
		must(t, err)
		voterManagerAddress, _, _, err = v2bind.DeployVoterManager(tr, sb, permUpgrAddress)
		must(t, err)
		permImplAddress, _, _, err = v2bind.DeployPermImpl(tr, sb, permUpgrAddress, orgManagerAddress, roleManagerAddress, accountManagerAddress, voterManagerAddress, nodeManagerAddress)
		must(t, err)
		_, err = inst.Init(tr, permInterfaceAddress, permImplAddress)
		must(t, err)
	} else {
		var inst *v1bind.PermUpgr
		permUpgrAddress, _, inst, err = v1bind.DeployPermUpgr(tr, sb, guardianAddress)
		must(t, err)
		permInterfaceAddress, _, _, err = v1bind.DeployPermInterface(tr, sb, permUpgrAddress)
		must(t, err)
		nodeManagerAddress, _, _, err = v1bind.DeployNodeManager(tr, sb, permUpgrAddress)
		must(t, err)
		roleManagerAddress, _, _, err = v1bind.DeployRoleManager(tr, sb, permUpgrAddress)
		must(t, err)
		accountManagerAddress, _, _, err = v1bind.DeployAcctManager(tr, sb, permUpgrAddress)
		must(t, err)
		orgManagerAddress, _, _, err = v1bind.DeployOrgManager(tr, sb, permUpgrAddress)
		must(t, err)
		voterManagerAddress, _, _, err = v1bind.DeployVoterManager(tr, sb, permUpgrAddress)
		must(t, err)
		permImplAddress, _, _, err = v1bind.DeployPermImpl(tr, sb, permUpgrAddress, orgManagerAddress, roleManagerAddress, accountManagerAddress, voterManagerAddress, nodeManagerAddress)
		must(t, err)
		_, err = inst.Init(tr, permInterfaceAddress, permImplAddress)
		must(t, err)
	}
	// the Go tests keep everything pending; the transaction pool reads the head state, so the
	// contracts are committed
	sb.Commit()

	datadir, _ := ioutil.TempDir("", "perm-oracle-datadir")
	if len(sc.Permissioned) > 0 {
		b, _ := json.Marshal(sc.Permissioned)
		must(t, ioutil.WriteFile(filepath.Join(datadir, params.PERMISSIONED_CONFIG), b, 0644))
	}
	if len(sc.Disallowed) > 0 {
		b, _ := json.Marshal(sc.Disallowed)
		must(t, ioutil.WriteFile(filepath.Join(datadir, params.DISALLOWED_CONFIG), b, 0644))
	}

	pconfig := &ptype.PermissionConfig{
		UpgrdAddress:   permUpgrAddress,
		InterfAddress:  permInterfaceAddress,
		ImplAddress:    permImplAddress,
		NodeAddress:    nodeManagerAddress,
		AccountAddress: accountManagerAddress,
		RoleAddress:    roleManagerAddress,
		VoterAddress:   voterManagerAddress,
		OrgAddress:     orgManagerAddress,
		NwAdminOrg:     arbitraryNetworkAdminOrg,
		NwAdminRole:    arbitraryNetworkAdminRole,
		OrgAdminRole:   arbitraryOrgAdminRole,
		Accounts:       []common.Address{guardianAddress},
		SubOrgDepth:    big.NewInt(10),
		SubOrgBreadth:  big.NewInt(10),
	}
	if sc.Model == "v2" {
		pconfig.PermissionsModel = ptype.PERMISSION_V2
	} else {
		pconfig.PermissionsModel = ptype.PERMISSION_V1
	}
	ctrl, err := NewQuorumPermissionCtrl(stack, pconfig, false, ethereum.BlockChain().Config().ChainID)
	must(t, err)
	ctrl.ethClnt = contrBackend
	ctrl.eth = ethereum
	ctrl.contract = NewPermissionContractService(ctrl.ethClnt, ctrl.IsV2Permission(), ctrl.key, ctrl.permConfig, false, false, ethereum.BlockChain().Config().ChainID)
	if sc.Model == "v2" {
		ctrl.backend.(*v2.Backend).Contr = ctrl.contract.(*v2.Init)
	} else {
		ctrl.backend.(*v1.Backend).Contr = ctrl.contract.(*v1.Init)
	}
	must(t, stack.Start())
	go func() { ctrl.errorChan <- nil }()
	must(t, ctrl.AfterStart())
	must(t, ctrl.populateInitPermissions(100, 100, 100, 100))
	c := &oracleCtx{t: t, sc: sc, ctrl: ctrl, api: NewQuorumControlsAPI(ctrl), backend: sb, datadir: datadir, names: map[common.Address]string{}}
	for _, n := range oracleNames {
		c.names[oracleAddr(n)] = n
	}
	return c
}

func must(t *testing.T, err error) {
	if err != nil {
		t.Fatal(err)
	}
}

func (c *oracleCtx) nameOf(a common.Address) string {
	if n, ok := c.names[a]; ok {
		return n
	}
	return strings.ToLower(a.Hex())
}

// snapshot reads the permission caches once. The Go caches (hashicorp/golang-lru) are mutated by
// the watcher goroutines while the test reads them: Get*List takes len(Keys()) and then ranges
// Keys() again, and the cache entries are type asserted, so a key added or evicted in between
// panics (index out of range) or yields a zero entry. The read race is in the cache, not in the
// scenario, so a snapshot that hits it is discarded and retried; the recover keeps the read from
// killing the whole Go test process.
func (c *oracleCtx) snapshot() (res map[string]interface{}, ok bool) {
	defer func() {
		if recover() != nil {
			ok = false
		}
	}()
	orgs := []map[string]interface{}{}
	for _, o := range pcore.OrgInfoMap.GetOrgList() {
		sub := append([]string{}, o.SubOrgList...)
		sort.Strings(sub)
		orgs = append(orgs, map[string]interface{}{"orgId": o.OrgId, "fullOrgId": o.FullOrgId, "parent": o.ParentOrgId, "ultimate": o.UltimateParent,
			"level": o.Level.String(), "sub": sub, "status": int(o.Status)})
	}
	roles := []map[string]interface{}{}
	for _, r := range pcore.RoleInfoMap.GetRoleList() {
		roles = append(roles, map[string]interface{}{"orgId": r.OrgId, "roleId": r.RoleId, "voter": r.IsVoter, "admin": r.IsAdmin, "access": int(r.Access), "active": r.Active})
	}
	nodes := []map[string]interface{}{}
	for _, n := range pcore.NodeInfoMap.GetNodeList() {
		nodes = append(nodes, map[string]interface{}{"orgId": n.OrgId, "url": n.Url, "status": int(n.Status)})
	}
	accts := []map[string]interface{}{}
	for _, a := range pcore.AcctInfoMap.GetAcctList() {
		accts = append(accts, map[string]interface{}{"acct": c.nameOf(a.AcctId), "orgId": a.OrgId, "roleId": a.RoleId, "admin": a.IsOrgAdmin, "status": int(a.Status)})
	}
	key := func(l []map[string]interface{}, fields ...string) {
		sort.Slice(l, func(i, j int) bool {
			for _, f := range fields {
				a, b := fmt.Sprint(l[i][f]), fmt.Sprint(l[j][f])
				if a != b {
					return a < b
				}
			}
			return false
		})
	}
	key(orgs, "orgId")
	key(roles, "orgId", "roleId")
	key(nodes, "orgId", "url")
	key(accts, "acct")
	return map[string]interface{}{"orgs": orgs, "roles": roles, "nodes": nodes, "accts": accts, "enabled": pcore.PermissionsEnabled()}, true
}

// dump returns a complete cache snapshot, waiting for the watchers to finish a write in progress
// when a read collides with it.
func (c *oracleCtx) dump() map[string]interface{} {
	deadline := time.Now().Add(2 * time.Minute)
	for {
		if res, ok := c.snapshot(); ok {
			return res
		}
		if time.Now().After(deadline) {
			panic("permission caches did not yield a consistent snapshot")
		}
		time.Sleep(5 * time.Millisecond)
	}
}

// settle waits until the caches stop changing after a block was committed (the watchers run on
// their own goroutines)
func (c *oracleCtx) settle() map[string]interface{} {
	last, _ := json.Marshal(c.dump())
	stable := 0
	deadline := time.Now().Add(8 * time.Second)
	for time.Now().Before(deadline) {
		time.Sleep(25 * time.Millisecond)
		cur, _ := json.Marshal(c.dump())
		if string(cur) == string(last) {
			stable++
			if stable >= 12 {
				break
			}
		} else {
			stable = 0
			last = cur
		}
	}
	return c.dump()
}

func errStr(err error) interface{} {
	if err == nil {
		return nil
	}
	return err.Error()
}

// call invokes an API method by its Go name; the arguments are converted by parameter type
func (c *oracleCtx) call(name string, args []interface{}) map[string]interface{} {
	m := reflect.ValueOf(c.api).MethodByName(strings.ToUpper(name[:1]) + name[1:])
	if !m.IsValid() {
		c.t.Fatalf("unknown API method %s", name)
	}
	mt := m.Type()
	if mt.NumIn() != len(args) {
		c.t.Fatalf("%s: %d arguments given, %d expected", name, len(args), mt.NumIn())
	}
	in := make([]reflect.Value, len(args))
	for i, a := range args {
		pt := mt.In(i)
		switch {
		case pt == reflect.TypeOf(common.Address{}):
			in[i] = reflect.ValueOf(c.addr(a.(string)))
		case pt == reflect.TypeOf(ethapi.SendTxArgs{}):
			in[i] = reflect.ValueOf(ethapi.SendTxArgs{From: c.addr(a.(string))})
		case pt.Kind() == reflect.String:
			in[i] = reflect.ValueOf(a.(string))
		case pt.Kind() == reflect.Bool:
			in[i] = reflect.ValueOf(a.(bool))
		case pt.Kind() >= reflect.Int && pt.Kind() <= reflect.Uint64:
			in[i] = reflect.ValueOf(a.(float64)).Convert(pt)
		default:
			c.t.Fatalf("%s: unsupported parameter %v", name, pt)
		}
	}
	out := m.Call(in)
	res := map[string]interface{}{}
	for _, o := range out {
		if o.Kind() == reflect.Interface && o.IsNil() {
			continue
		}
		switch v := o.Interface().(type) {
		case error:
			res["err"] = v.Error()
		case string:
			res["ok"] = v
		case bool:
			res["ok"] = v
		default:
			b, _ := json.Marshal(v)
			res["ok"] = json.RawMessage(b)
		}
	}
	return res
}

func hexBytes(s string) []byte {
	b, err := hex.DecodeString(strings.TrimPrefix(s, "0x"))
	if err != nil {
		panic(err)
	}
	return b
}

func str(m map[string]interface{}, k string) string {
	if v, ok := m[k].(string); ok {
		return v
	}
	return ""
}

func TestOracleScenario(t *testing.T) {
	var sc oracleScenario
	blob, err := ioutil.ReadFile(os.Getenv("ORACLE_SCENARIO"))
	must(t, err)
	must(t, json.Unmarshal(blob, &sc))
	c := oracleSetup(t, &sc)
	defer os.RemoveAll(c.datadir)
	signer := types.LatestSignerForChainID(ethereum.BlockChain().Config().ChainID)

	results := []map[string]interface{}{}
	for i, st := range sc.Steps {
		op := str(st, "op")
		r := map[string]interface{}{"i": i, "op": op}
		switch op {
		case "api":
			args, _ := st["args"].([]interface{})
			res := c.call(str(st, "name"), args)
			for k, v := range res {
				r[k] = v
			}
			c.backend.Commit()
			r["dump"] = c.settle()
		case "chain":
			n := int(st["blocks"].(float64))
			for j := 0; j < n; j++ {
				c.backend.Commit()
			}
			r["head"] = ethereum.BlockChain().CurrentBlock().NumberU64()
			r["dump"] = c.settle()
		case "pool":
			// a transaction of a named account through the real transaction pool (validateTx)
			from := str(st, "from")
			var to *common.Address
			if t := str(st, "to"); t != "create" {
				a := c.addr(t)
				to = &a
			}
			value := big.NewInt(int64(floatOr(st, "value", 0)))
			var data []byte
			if d, ok := st["data"].(string); ok {
				data = hexBytes(d)
			}
			gas := uint64(floatOr(st, "gas", 1000000))
			nonce := ethereum.TxPool().Nonce(c.addr(from))
			var tx *types.Transaction
			if to == nil {
				tx = types.NewContractCreation(nonce, value, gas, big.NewInt(0), data)
			} else {
				tx = types.NewTransaction(nonce, *to, value, gas, big.NewInt(0), data)
			}
			stx, err := types.SignTx(tx, signer, oracleKey(from))
			must(t, err)
			if b, _ := st["decoded"].(bool); b {
				// what a transaction received from the network looks like: the RLP decoding gives
				// an empty, non-nil payload
				raw, err := stx.MarshalBinary()
				must(t, err)
				var dec types.Transaction
				must(t, dec.UnmarshalBinary(raw))
				stx = &dec
			}
			r["err"] = errStr(ethereum.TxPool().AddLocal(stx))
		case "allowed":
			var to *common.Address
			if t := str(st, "to"); t != "create" {
				a := c.addr(t)
				to = &a
			}
			txa := ethapi.SendTxArgs{From: c.addr(str(st, "from")), To: to}
			var data []byte
			if d, ok := st["data"].(string); ok {
				data = hexBytes(d)
				hb := hexutil.Bytes(data)
				txa.Data = &hb
			}
			value := int64(floatOr(st, "value", 0))
			if value != 0 {
				txa.Value = (*hexutil.Big)(big.NewInt(value))
			}
			r["api"] = c.api.TransactionAllowed(txa)
			r["core"] = errStr(pcore.CheckAccountPermission(txa.From, to, big.NewInt(value), data, uint64(floatOr(st, "gas", 0)), big.NewInt(0)))
			r["admin"] = pcore.CheckIfAdminAccount(txa.From)
		case "node":
			n, err := enode.ParseV4(str(st, "url"))
			if err != nil {
				r["err"] = err.Error()
				break
			}
			current := enode.MustParseV4(arbitraryNode1).ID().String()
			dir := str(st, "direction")
			if dir == "" {
				dir = "INCOMING"
			}
			r["allowed"] = IsNodePermissioned(n, n.ID().String(), current, c.datadir, dir)
			r["txn"] = pcore.ValidateNodeForTxn(n.ID(), c.addr(str(st, "from")))
		case "dump":
			r["dump"] = c.dump()
		default:
			t.Fatalf("unknown step %q", op)
		}
		results = append(results, r)
	}
	out, err := json.Marshal(map[string]interface{}{"results": results})
	must(t, err)
	must(t, ioutil.WriteFile(os.Getenv("ORACLE_OUT"), out, 0644))
	_ = accounts.Account{}
}

func floatOr(m map[string]interface{}, k string, d float64) float64 {
	if v, ok := m[k].(float64); ok {
		return v
	}
	return d
}

// TestOracleConfig runs `ptype.ParsePermissionConfig` on every file of ORACLE_CONFIGS (a JSON array
// of hex encoded file contents) and writes, per file, the accepted configuration or the error (or
// the panic: a nil `SubOrgDepth` dereferences nil in Go).
func TestOracleConfig(t *testing.T) {
	blob, err := ioutil.ReadFile(os.Getenv("ORACLE_CONFIGS"))
	must(t, err)
	var files []string
	must(t, json.Unmarshal(blob, &files))
	out := []map[string]interface{}{}
	for _, h := range files {
		dir, _ := ioutil.TempDir("", "perm-oracle-config")
		must(t, ioutil.WriteFile(filepath.Join(dir, params.PERMISSION_MODEL_CONFIG), hexBytes(h), 0644))
		r := map[string]interface{}{}
		func() {
			defer func() {
				if p := recover(); p != nil {
					r["panic"] = fmt.Sprint(p)
				}
			}()
			c, err := ptype.ParsePermissionConfig(dir)
			if err != nil {
				r["err"] = err.Error()
				return
			}
			accts := []string{}
			for _, a := range c.Accounts {
				accts = append(accts, strings.ToLower(a.Hex()))
			}
			r["ok"] = map[string]interface{}{
				"model": c.PermissionsModel, "upgr": strings.ToLower(c.UpgrdAddress.Hex()), "interf": strings.ToLower(c.InterfAddress.Hex()),
				"impl": strings.ToLower(c.ImplAddress.Hex()), "node": strings.ToLower(c.NodeAddress.Hex()), "acct": strings.ToLower(c.AccountAddress.Hex()),
				"role": strings.ToLower(c.RoleAddress.Hex()), "voter": strings.ToLower(c.VoterAddress.Hex()), "org": strings.ToLower(c.OrgAddress.Hex()),
				"nwOrg": c.NwAdminOrg, "nwRole": c.NwAdminRole, "orgRole": c.OrgAdminRole, "accounts": accts,
				"depth": c.SubOrgDepth.String(), "breadth": c.SubOrgBreadth.String(),
			}
		}()
		os.RemoveAll(dir)
		out = append(out, r)
	}
	b, err := json.Marshal(out)
	must(t, err)
	must(t, ioutil.WriteFile(os.Getenv("ORACLE_OUT"), b, 0644))
}

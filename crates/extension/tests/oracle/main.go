// Command oracle drives the GoQuorum extension code for the differential tests of the Rust port:
//
//	vectors                     calldata, packed event data and decoded values of the management contract
//	stateset  (stdin JSON)      applies StateShared logs with the Go ExtensionHandler, prints the private state
//	datafile-load <dir>         loads <dir>/activeExtensions.json with the Go JsonFileDataHandler, prints it as JSON
//	datafile-save <dir>  (stdin JSON)  saves the given contracts with the Go JsonFileDataHandler
package main

import (
	"context"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io/ioutil"
	"math/big"
	"os"

	"github.com/ethereum/go-ethereum"
	"github.com/ethereum/go-ethereum/accounts/abi/bind"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/core/mps"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/state"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/extension"
	ec "github.com/ethereum/go-ethereum/extension/extensionContracts"
	"github.com/ethereum/go-ethereum/extension/privacyExtension"
	"github.com/ethereum/go-ethereum/private/engine"
	"github.com/ethereum/go-ethereum/private/engine/notinuse"
)

func fatal(err error) {
	fmt.Fprintln(os.Stderr, err)
	os.Exit(1)
}

func main() {
	if len(os.Args) < 2 {
		fatal(errors.New("usage"))
	}
	switch os.Args[1] {
	case "vectors":
		vectors()
	case "stateset":
		stateset()
	case "dump":
		dump()
	case "datafile-load":
		datafileLoad(os.Args[2])
	case "datafile-save":
		datafileSave(os.Args[2])
	default:
		fatal(errors.New("unknown command"))
	}
}

func hx(b []byte) string { return "0x" + hex.EncodeToString(b) }

// ---------------------------------------------------------------- vectors

// backend records the calls and transactions of the bindings.
type backend struct {
	ret    map[string][]byte // selector -> answer of CallContract
	calls  [][]byte
	sent   []*types.Transaction
	sendTo []bind.PrivateTxArgs
}

func (b *backend) CodeAt(context.Context, common.Address, *big.Int) ([]byte, error) {
	return []byte{1}, nil
}
func (b *backend) CallContract(_ context.Context, call ethereum.CallMsg, _ *big.Int) ([]byte, error) {
	b.calls = append(b.calls, common.CopyBytes(call.Data))
	return b.ret[hex.EncodeToString(call.Data[:4])], nil
}
func (b *backend) PendingCallContract(ctx context.Context, call ethereum.CallMsg) ([]byte, error) {
	return b.CallContract(ctx, call, nil)
}
func (b *backend) PendingCodeAt(context.Context, common.Address) ([]byte, error) { return []byte{1}, nil }
func (b *backend) PendingNonceAt(context.Context, common.Address) (uint64, error) {
	return 7, nil
}
func (b *backend) SuggestGasPrice(context.Context) (*big.Int, error) { return big.NewInt(0), nil }
func (b *backend) EstimateGas(context.Context, ethereum.CallMsg) (uint64, error) {
	return 100000, nil
}
func (b *backend) SendTransaction(_ context.Context, tx *types.Transaction, args bind.PrivateTxArgs) error {
	b.sent = append(b.sent, tx)
	b.sendTo = append(b.sendTo, args)
	return nil
}
func (b *backend) PreparePrivateTransaction(data []byte, privateFrom string) (common.EncryptedPayloadHash, error) {
	return common.BytesToEncryptedPayloadHash(common.Hex2Bytes("aa")), nil
}
func (b *backend) DistributeTransaction(context.Context, *types.Transaction, bind.PrivateTxArgs) (string, error) {
	return "", nil
}
func (b *backend) FilterLogs(context.Context, ethereum.FilterQuery) ([]types.Log, error) {
	return nil, nil
}
func (b *backend) SubscribeFilterLogs(context.Context, ethereum.FilterQuery, chan<- types.Log) (ethereum.Subscription, error) {
	return nil, errors.New("no")
}

type txVec struct {
	Data       string   `json:"data"`
	To         string   `json:"to"`
	Nonce      uint64   `json:"nonce"`
	Gas        uint64   `json:"gas"`
	GasPrice   string   `json:"gasPrice"`
	Value      string   `json:"value"`
	IsPrivate  bool     `json:"isPrivate"`
	PrivateFor []string `json:"privateFor"`
}

func txVector(tx *types.Transaction, args bind.PrivateTxArgs) txVec {
	to := ""
	if tx.To() != nil {
		to = tx.To().Hex()
	}
	return txVec{hx(tx.Data()), to, tx.Nonce(), tx.Gas(), tx.GasPrice().String(), tx.Value().String(), tx.IsPrivate(), args.PrivateFor}
}

func vectors() {
	a1 := common.HexToAddress("0x1111111111111111111111111111111111111111")
	a2 := common.HexToAddress("0x2222222222222222222222222222222222222222")
	a3 := common.HexToAddress("0xdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef")
	mgmt := common.HexToAddress("0x9ccd1e1089c79fe1cca81601fc9ccfa24f77eb58")
	pm := ec.ContractExtenderParsedABI
	pack := func(name string, args ...interface{}) []byte {
		out, err := pm.Methods[name].Outputs.Pack(args...)
		if err != nil {
			fatal(err)
		}
		return out
	}
	sel := func(name string) string { return hex.EncodeToString(pm.Methods[name].ID) }
	be := &backend{ret: map[string][]byte{
		sel("checkIfExtensionFinished"): pack("checkIfExtensionFinished", true),
		sel("checkIfVoted"):             pack("checkIfVoted", true),
		sel("contractToExtend"):         pack("contractToExtend", a1),
		sel("creator"):                  pack("creator", a2),
		sel("totalNumberOfVoters"):      pack("totalNumberOfVoters", big.NewInt(3)),
		sel("walletAddressesToVote"):    pack("walletAddressesToVote", a3),
		sel("sharedDataHash"):           pack("sharedDataHash", "the shared hash=="),
	}}
	c, err := ec.NewContractExtender(mgmt, be)
	if err != nil {
		fatal(err)
	}
	callOpts := &bind.CallOpts{Pending: true, From: a1}
	out := map[string]interface{}{}
	calls := map[string]interface{}{}
	rec := func(name string, v interface{}, err error) {
		if err != nil {
			fatal(err)
		}
		calls[name] = map[string]interface{}{
			"calldata": hx(be.calls[len(be.calls)-1]),
			"answer":   hx(be.ret[sel(name)]),
			"value":    fmt.Sprint(v),
		}
	}
	{
		v, err := c.CheckIfExtensionFinished(callOpts)
		rec("checkIfExtensionFinished", v, err)
		v, err = c.CheckIfVoted(callOpts)
		rec("checkIfVoted", v, err)
		ad, err := c.ContractToExtend(callOpts)
		rec("contractToExtend", ad.Hex(), err)
		ad, err = c.Creator(nil)
		rec("creator", ad.Hex(), err)
		n, err := c.TotalNumberOfVoters(nil)
		rec("totalNumberOfVoters", n, err)
		ad, err = c.WalletAddressesToVote(nil, big.NewInt(2))
		rec("walletAddressesToVote", ad.Hex(), err)
		s, err := c.SharedDataHash(nil)
		rec("sharedDataHash", s, err)
	}
	out["calls"] = calls

	txs := map[string]interface{}{}
	signer := func(_ common.Address, tx *types.Transaction) (*types.Transaction, error) { return tx, nil }
	opts := func(private bool) *bind.TransactOpts {
		o := &bind.TransactOpts{From: a1, Signer: signer, GasLimit: 4712384, GasPrice: big.NewInt(0)}
		if private {
			o.PrivateFrom = "BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo="
			o.PrivateFor = []string{"QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=", "1iTZde/ndBHvzhcl7V68x44Vx7pl8nwx9LqnM/AfJUg="}
		}
		return o
	}
	for _, private := range []bool{true, false} {
		tag := "private"
		if !private {
			tag = "public"
		}
		for _, vote := range []bool{true, false} {
			be.sent, be.sendTo = nil, nil
			if _, err := c.DoVote(opts(private), vote, "0xabcdef0123"); err != nil {
				fatal(err)
			}
			txs[fmt.Sprintf("doVote_%v_%s", vote, tag)] = txVector(be.sent[0], be.sendTo[0])
		}
		be.sent, be.sendTo = nil, nil
		if _, err := c.Finish(opts(private)); err != nil {
			fatal(err)
		}
		txs["finish_"+tag] = txVector(be.sent[0], be.sendTo[0])
		be.sent, be.sendTo = nil, nil
		if _, err := c.SetSharedStateHash(opts(private), "abcdEFGH+/=="); err != nil {
			fatal(err)
		}
		txs["setSharedStateHash_"+tag] = txVector(be.sent[0], be.sendTo[0])
		be.sent, be.sendTo = nil, nil
		if _, _, _, err := ec.DeployContractExtender(opts(private), be, a2, a3, "1234567891234567891234567891234567891234567="); err != nil {
			fatal(err)
		}
		txs["deploy_"+tag] = txVector(be.sent[0], be.sendTo[0])
	}
	out["txs"] = txs

	// events
	ev := map[string]interface{}{}
	shared, err := pm.Events["StateShared"].Inputs.NonIndexed().Pack(a2, "c3RhdGU=", "0x"+hex.EncodeToString(make([]byte, 64)))
	if err != nil {
		fatal(err)
	}
	ad, h, u, err := ec.UnpackStateSharedLog(shared)
	if err != nil {
		fatal(err)
	}
	ev["stateShared"] = map[string]string{"data": hx(shared), "address": ad.Hex(), "hash": h, "uuid": u}
	created, err := pm.Events["NewContractExtensionContractCreated"].Inputs.NonIndexed().Pack(a1, "1234567891234567891234567891234567891234567=", a3)
	if err != nil {
		fatal(err)
	}
	cr, err := ec.UnpackNewExtensionCreatedLog(created)
	if err != nil {
		fatal(err)
	}
	ev["created"] = map[string]string{"data": hx(created), "toExtend": cr.ToExtend.Hex(), "key": cr.RecipientPTMKey, "recipient": cr.RecipientAddress.Hex()}
	// truncated data must fail to unpack
	_, _, _, errShort := ec.UnpackStateSharedLog(shared[:40])
	ev["stateSharedTruncatedFails"] = errShort != nil
	out["events"] = ev
	out["topics"] = map[string]string{
		"AllNodesHaveAccepted":                ec.AllNodesHaveAcceptedTopicHash,
		"CanPerformStateShare":                ec.CanPerformStateShareTopicHash,
		"ExtensionFinished":                   ec.ExtensionFinishedTopicHash,
		"NewContractExtensionContractCreated": ec.NewContractExtensionContractCreatedTopicHash,
		"NewVote":                             ec.NewVoteTopicHash,
		"StateShared":                         ec.StateSharedTopicHash,
		"UpdateMembers":                       ec.UpdateMembersTopicHash,
	}
	out["bin"] = ec.ContractExtenderBin
	out["abi"] = ec.ContractExtenderABI
	emit(out)
}

func emit(v interface{}) {
	b, err := json.Marshal(v)
	if err != nil {
		fatal(err)
	}
	fmt.Println(string(b))
}

// ---------------------------------------------------------------- stateset

type psmr struct {
	core.DefaultPrivateStateManager
	id types.PrivateStateIdentifier
}

func (p *psmr) ResolveForManagedParty(string) (*mps.PrivateStateMetadata, error) {
	return &mps.PrivateStateMetadata{ID: p.id, Type: mps.Resident}, nil
}

type ptm struct {
	notinuse.PrivateTransactionManager
	isSender   bool
	senders    map[common.EncryptedPayloadHash]bool
	uuidHash   common.EncryptedPayloadHash
	uuids      map[common.EncryptedPayloadHash]bool
	stateHash  common.EncryptedPayloadHash
	stateHashes map[common.EncryptedPayloadHash]bool
	missing    bool
	flag       uint64
	managed    []string
	stateData  []byte
	decryptAs  common.Address
	senderKey  string
}

func (p *ptm) IsSender(h common.EncryptedPayloadHash) (bool, error) {
	if v, ok := p.senders[h]; ok {
		return v, nil
	}
	return p.isSender, nil
}
func (p *ptm) Receive(h common.EncryptedPayloadHash) (string, []string, []byte, *engine.ExtraMetadata, error) {
	if h == p.uuidHash || p.uuids[h] {
		return p.senderKey, nil, []byte(`{"somedata":"val"}`), nil, nil
	}
	if (h == p.stateHash || p.stateHashes[h]) && !p.missing {
		return p.senderKey, p.managed, p.stateData, &engine.ExtraMetadata{PrivacyFlag: engine.PrivacyFlagType(p.flag)}, nil
	}
	return "", nil, nil, nil, errors.New("not found")
}
func (p *ptm) DecryptPayload(common.DecryptRequest) ([]byte, *engine.ExtraMetadata, error) {
	return p.decryptAs.Bytes(), nil, nil
}

type event struct {
	Extended   string   `json:"extended"`   // address in the StateShared event
	LogAddress string   `json:"logAddress"` // management contract
	StateJSON  string   `json:"stateJson"`
	StateHash  string   `json:"stateHash"` // base64, 64 bytes
	UUID       string   `json:"uuid"`      // hex, 64 bytes, or ""
	Flag       uint64   `json:"flag"`
	Managed    []string `json:"managed"`
	IsSender   bool     `json:"isSender"`
	SenderPSI  string   `json:"senderPsi"`
	Missing    bool     `json:"missing"`
	DecryptAs  string   `json:"decryptAs"`
	// a second log with a foreign topic, to be ignored
	ExtraLogs int `json:"extraLogs"`
	// more StateShared logs for the same contract in the same call, before and after the main one
	Others []other `json:"others"`
}

type other struct {
	UUID      string `json:"uuid"`
	StateHash string `json:"stateHash"`
	IsSender  bool   `json:"isSender"`
	Before    bool   `json:"before"`
}

type scenario struct {
	Name        string  `json:"name"`
	PSI         string  `json:"psi"`
	Multitenant bool    `json:"multitenant"`
	Events      []event `json:"events"`
}

type result struct {
	LogData  string   `json:"logData"`
	Root     string   `json:"root"`
	Managed  []string `json:"managed"`
	PMHash   string   `json:"pmHash"`
	PMFlag   uint64   `json:"pmFlag"`
	HasPM    bool     `json:"hasPm"`
	Code     string   `json:"code"`
	Balance  string   `json:"balance"`
	Nonce    uint64   `json:"nonce"`
	HasCode  bool     `json:"hasCode"`
}

func stateset() {
	in, _ := ioutil.ReadAll(os.Stdin)
	var scs []scenario
	if err := json.Unmarshal(in, &scs); err != nil {
		fatal(err)
	}
	var all []map[string]interface{}
	for _, sc := range scs {
		statedb, _ := state.New(common.Hash{}, state.NewDatabase(rawdb.NewMemoryDatabase()), nil)
		var res []result
		for _, ev := range sc.Events {
			stateHash, err := base64.StdEncoding.DecodeString(ev.StateHash)
			if err != nil {
				fatal(err)
			}
			p := &ptm{isSender: ev.IsSender, missing: ev.Missing, flag: ev.Flag, managed: ev.Managed,
				stateData: []byte(ev.StateJSON), decryptAs: common.HexToAddress(ev.LogAddress), senderKey: "sender"}
			if ev.UUID != "" {
				p.uuidHash = common.BytesToEncryptedPayloadHash(common.FromHex(ev.UUID))
			}
			p.stateHash = common.BytesToEncryptedPayloadHash(stateHash)
			if ev.DecryptAs != "" {
				p.decryptAs = common.HexToAddress(ev.DecryptAs)
			}
			p.senders = map[common.EncryptedPayloadHash]bool{}
			p.uuids = map[common.EncryptedPayloadHash]bool{}
			p.stateHashes = map[common.EncryptedPayloadHash]bool{}
			if ev.UUID != "" {
				p.senders[p.uuidHash] = ev.IsSender
			}
			for _, o := range ev.Others {
				uh := common.BytesToEncryptedPayloadHash(common.FromHex(o.UUID))
				sh, err := base64.StdEncoding.DecodeString(o.StateHash)
				if err != nil {
					fatal(err)
				}
				p.uuids[uh] = true
				p.senders[uh] = o.IsSender
				p.stateHashes[common.BytesToEncryptedPayloadHash(sh)] = true
			}
			h := privacyExtension.NewExtensionHandler(p)
			h.SupportMultitenancy(sc.Multitenant)
			h.SetPSMR(&psmr{id: types.PrivateStateIdentifier(ev.SenderPSI)})

			data, err := ec.ContractExtenderParsedABI.Events["StateShared"].Inputs.NonIndexed().Pack(common.HexToAddress(ev.Extended), ev.StateHash, ev.UUID)
			if err != nil {
				fatal(err)
			}
			logs := []*types.Log{}
			for i := 0; i < ev.ExtraLogs; i++ {
				logs = append(logs, &types.Log{Topics: []common.Hash{common.HexToHash(ec.NewVoteTopicHash)}, Data: data})
				logs = append(logs, &types.Log{Topics: []common.Hash{common.HexToHash(ec.StateSharedTopicHash), {}}, Data: data})
			}
			mk := func(stateHash, uuid string) *types.Log {
				d, err := ec.ContractExtenderParsedABI.Events["StateShared"].Inputs.NonIndexed().Pack(common.HexToAddress(ev.Extended), stateHash, uuid)
				if err != nil {
					fatal(err)
				}
				return &types.Log{Address: common.HexToAddress(ev.LogAddress), Topics: []common.Hash{common.HexToHash(ec.StateSharedTopicHash)}, Data: d}
			}
			for _, o := range ev.Others {
				if o.Before {
					logs = append(logs, mk(o.StateHash, o.UUID))
				}
			}
			logs = append(logs, &types.Log{Address: common.HexToAddress(ev.LogAddress), Topics: []common.Hash{common.HexToHash(ec.StateSharedTopicHash)}, Data: data})
			for _, o := range ev.Others {
				if !o.Before {
					logs = append(logs, mk(o.StateHash, o.UUID))
				}
			}
			h.CheckExtensionAndSetPrivateState(logs, statedb, types.PrivateStateIdentifier(sc.PSI))

			root, err := statedb.Commit(true)
			if err != nil {
				fatal(err)
			}
			addr := common.HexToAddress(ev.Extended)
			r := result{LogData: hx(data), Root: root.Hex()}
			r.Managed, _ = statedb.GetManagedParties(addr)
			if pmd, err := statedb.GetPrivacyMetadata(addr); err == nil && pmd != nil {
				r.HasPM = true
				r.PMHash = pmd.CreationTxHash.ToBase64()
				r.PMFlag = uint64(pmd.PrivacyFlag)
			}
			r.Code = hx(statedb.GetCode(addr))
			r.HasCode = len(statedb.GetCode(addr)) > 0
			r.Balance = statedb.GetBalance(addr).String()
			r.Nonce = statedb.GetNonce(addr)
			res = append(res, r)
		}
		all = append(all, map[string]interface{}{"name": sc.Name, "results": res})
	}
	emit(all)
}

// ---------------------------------------------------------------- data file

func datafileLoad(dir string) {
	m, err := extension.NewJsonFileDataHandler(dir).Load()
	if err != nil {
		fatal(err)
	}
	emit(m)
}

func datafileSave(dir string) {
	in, _ := ioutil.ReadAll(os.Stdin)
	var m map[types.PrivateStateIdentifier]map[common.Address]*extension.ExtensionContract
	if err := json.Unmarshal(in, &m); err != nil {
		fatal(err)
	}
	if err := extension.NewJsonFileDataHandler(dir).Save(m); err != nil {
		fatal(err)
	}
}

// ---------------------------------------------------------------- dump (the fetcher)

type chain struct {
	extension.ChainAccessor
	sdb  state.Database
	root common.Hash
	blk  *types.Block
}

func (c *chain) GetBlockByHash(common.Hash) *types.Block { return c.blk }
func (c *chain) StateAtPSI(root common.Hash, _ types.PrivateStateIdentifier) (*state.StateDB, *state.StateDB, error) {
	pub, _ := state.New(common.Hash{}, c.sdb, nil)
	priv, err := state.New(c.root, c.sdb, nil)
	return pub, priv, err
}
func (c *chain) CurrentBlock() *types.Block { return c.blk }

type accountSpec struct {
	Address string            `json:"address"`
	Balance string            `json:"balance"`
	Nonce   uint64            `json:"nonce"`
	Code    string            `json:"code"`
	Storage map[string]string `json:"storage"`
	Flag    uint64            `json:"flag"`
	PMHash  string            `json:"pmHash"`
}

// dump builds, per spec, a private state with the account, then gives the dump the extension
// service sends (StateFetcher.GetAddressStateFromBlock), the root of that state and the privacy
// metadata.
func dump() {
	in, _ := ioutil.ReadAll(os.Stdin)
	var specs []accountSpec
	if err := json.Unmarshal(in, &specs); err != nil {
		fatal(err)
	}
	var out []map[string]interface{}
	for _, sp := range specs {
		sdb := state.NewDatabase(rawdb.NewMemoryDatabase())
		st, _ := state.New(common.Hash{}, sdb, nil)
		addr := common.HexToAddress(sp.Address)
		bal, ok := new(big.Int).SetString(sp.Balance, 10)
		if !ok {
			fatal(errors.New("balance"))
		}
		st.SetBalance(addr, bal)
		st.SetNonce(addr, sp.Nonce)
		st.SetCode(addr, common.Hex2Bytes(sp.Code))
		for k, v := range sp.Storage {
			st.SetState(addr, common.HexToHash(k), common.HexToHash(v))
		}
		if sp.Flag != 0 {
			h, _ := base64.StdEncoding.DecodeString(sp.PMHash)
			st.SetPrivacyMetadata(addr, state.NewStatePrivacyMetadata(common.BytesToEncryptedPayloadHash(h), engine.PrivacyFlagType(sp.Flag)))
		}
		root, err := st.Commit(true)
		if err != nil {
			fatal(err)
		}
		blk := types.NewBlockWithHeader(&types.Header{Root: root, Number: big.NewInt(1)})
		f := extension.NewStateFetcher(&chain{sdb: sdb, root: root, blk: blk})
		d, err := f.GetAddressStateFromBlock(blk.Hash(), addr, types.DefaultPrivateStateIdentifier)
		if err != nil {
			fatal(err)
		}
		storageRoot, _ := f.GetStorageRoot(blk.Hash(), addr, types.DefaultPrivateStateIdentifier)
		out = append(out, map[string]interface{}{"root": root.Hex(), "dump": string(d), "storageRoot": storageRoot.Hex()})
	}
	emit(out)
}

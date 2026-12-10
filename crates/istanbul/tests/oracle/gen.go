package main

// istanbuloracle gen <scenario> <seed> <validators> <pool> <steps>
//
// builds a random IBFT / QBFT chain with the real Go engines: proposers prepare and seal
// headers, a random quorum commits them, validator votes (candidates) are cast, and a
// share of the attempts are corrupted. Every attempted header is verified by a Go backend
// (Backend.VerifyHeader); one JSON document on stdout lists the header, Go's verdict, and for
// accepted headers the voting snapshot, plus the istanbul-snapshot<hash> database entries.

import (
	"bytes"
	"crypto/ecdsa"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io/ioutil"
	"math/big"
	"math/rand"
	"os"
	"path/filepath"
	"strconv"
	"time"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus/istanbul"
	istanbulcommon "github.com/ethereum/go-ethereum/consensus/istanbul/common"
	istanbulBackend "github.com/ethereum/go-ethereum/consensus/istanbul/backend"
	ibftengine "github.com/ethereum/go-ethereum/consensus/istanbul/ibft/engine"
	qbftengine "github.com/ethereum/go-ethereum/consensus/istanbul/qbft/engine"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/eth/ethconfig"
	"github.com/ethereum/go-ethereum/ethdb"
	"github.com/ethereum/go-ethereum/node"
	"github.com/ethereum/go-ethereum/params"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/ethereum/go-ethereum/rpc"
)

type memChain struct {
	cfg    *params.ChainConfig
	byHash map[common.Hash]*types.Header
	byNum  map[uint64]*types.Header
	head   *types.Header
}

func (c *memChain) Config() *params.ChainConfig  { return c.cfg }
func (c *memChain) CurrentHeader() *types.Header { return c.head }
func (c *memChain) GetHeader(hash common.Hash, number uint64) *types.Header {
	if h := c.byHash[hash]; h != nil && h.Number.Uint64() == number {
		return h
	}
	return nil
}
func (c *memChain) GetHeaderByNumber(number uint64) *types.Header { return c.byNum[number] }
func (c *memChain) GetHeaderByHash(hash common.Hash) *types.Header { return c.byHash[hash] }
func (c *memChain) insert(h *types.Header) {
	c.byHash[h.Hash()] = h
	c.byNum[h.Number.Uint64()] = h
	c.head = h
}

func genKey(seed int64, i int) *ecdsa.PrivateKey {
	var b [16]byte
	binary.BigEndian.PutUint64(b[:], uint64(seed))
	binary.BigEndian.PutUint64(b[8:], uint64(i)+1)
	k, err := crypto.ToECDSA(crypto.Keccak256(b[:]))
	must(err)
	return k
}

type genStep struct {
	Kind   string `json:"kind"`
	Header string `json:"header"`
	Err    string `json:"err"`
	Snap   string `json:"snap"`
}

type genDoc struct {
	Config  json.RawMessage   `json:"config"`
	Genesis string            `json:"genesis"`
	Steps   []genStep         `json:"steps"`
	DB      map[string]string `json:"db"`
	Accepted int              `json:"accepted"`
	Rejected int              `json:"rejected"`
	Addrs   []string          `json:"addrs"`
}

func ibftExtra(vanity []byte, vals []common.Address) []byte {
	payload, err := rlp.EncodeToBytes(&types.IstanbulExtra{Validators: vals, Seal: []byte{}, CommittedSeal: [][]byte{}})
	must(err)
	return append(append([]byte{}, vanity...), payload...)
}

func qbftExtraBytes(vanity []byte, vals []common.Address) []byte {
	payload, err := rlp.EncodeToBytes(&types.QBFTExtra{VanityData: vanity, Validators: vals, CommittedSeal: [][]byte{}})
	must(err)
	return payload
}

func mkNode(key *ecdsa.PrivateKey, ccJSON []byte) (*istanbulBackend.Backend, ethdb.Database) {
	tmp, err := ioutil.TempDir("", "istanbul-gen-node")
	must(err)
	must(os.MkdirAll(filepath.Join(tmp, "geth"), 0700))
	must(crypto.SaveECDSA(filepath.Join(tmp, "geth", "nodekey"), key))
	stack, err := node.New(&node.Config{DataDir: tmp, Name: "geth"})
	must(err)
	var cc params.ChainConfig
	must(json.Unmarshal(ccJSON, &cc))
	cfg := ethconfig.Defaults
	db := rawdb.NewMemoryDatabase()
	eng := ethconfig.CreateConsensusEngine(stack, &cc, &cfg, nil, false, db)
	os.RemoveAll(tmp) // the node key is read; nothing else lives in the scratch directory
	sb, ok := eng.(*istanbulBackend.Backend)
	if !ok {
		must(fmt.Errorf("not an istanbul engine"))
	}
	return sb, db
}

func scenarioConfig(name string, r *rand.Rand, valAddrs []common.Address) string {
	base := `"chainId":10,"homesteadBlock":0,"eip150Block":0,"eip155Block":0,"eip158Block":0,"byzantiumBlock":0,"constantinopleBlock":0,"petersburgBlock":0,"istanbulBlock":0`
	epoch := 8 + r.Intn(30)
	policy := r.Intn(2)
	period := 1 + r.Intn(3)
	bft := fmt.Sprintf(`"epochlength":%d,"blockperiodseconds":%d,"requesttimeoutseconds":10,"policy":%d`, epoch, period, policy)
	t1 := 10 + r.Intn(40)
	switch name {
	case "ibft":
		return fmt.Sprintf(`{%s,"ibft":{%s}}`, base, bft)
	case "qbft":
		return fmt.Sprintf(`{%s,"qbft":{%s,"blockReward":"0x10"}}`, base, bft)
	case "ibft2qbft":
		return fmt.Sprintf(`{%s,"ibft":{%s},"transitions":[{"block":%d,"algorithm":"qbft"}]}`, base, bft, t1)
	case "qbft-valtrans":
		// validators forced by a header-mode transition (a subset / reordering of the pool)
		l := ""
		for i, a := range valAddrs {
			if i > 0 {
				l += ","
			}
			l += `"` + a.Hex() + `"`
		}
		return fmt.Sprintf(`{%s,"qbft":{%s},"transitions":[{"block":%d,"validators":[%s]}]}`, base, bft, t1, l)
	}
	must(fmt.Errorf("unknown scenario %s", name))
	return ""
}

func gen(a []string) {
	scenario := a[0]
	seed, _ := strconv.ParseInt(a[1], 10, 64)
	nvals, _ := strconv.Atoi(a[2])
	npool, _ := strconv.Atoi(a[3])
	steps, _ := strconv.Atoi(a[4])
	r := rand.New(rand.NewSource(seed))

	keys := make([]*ecdsa.PrivateKey, npool)
	addrs := make([]common.Address, npool)
	keyOf := map[common.Address]*ecdsa.PrivateKey{}
	for i := range keys {
		keys[i] = genKey(seed, i)
		addrs[i] = crypto.PubkeyToAddress(keys[i].PublicKey)
		keyOf[addrs[i]] = keys[i]
	}
	genesisVals := append([]common.Address{}, addrs[:nvals]...)
	// the transition scenario swaps in a different subset of the pool
	trVals := append([]common.Address{}, addrs[npool-nvals:]...)
	ccJSON := []byte(scenarioConfig(scenario, r, trVals))

	// backends[0..npool) are the validators' own (they propose); the extra last one only
	// verifies, so that its snapshot cache is never touched by Prepare (which edits the cached
	// validator set in place at transitions) and the Rust replay sees the same state.
	backends := make([]*istanbulBackend.Backend, npool+1)
	dbs := make([]ethdb.Database, npool+1)
	for i := range keys {
		backends[i], dbs[i] = mkNode(keys[i], ccJSON)
	}
	backends[npool], dbs[npool] = mkNode(keys[0], ccJSON)
	idxOf := map[common.Address]int{}
	for i, ad := range addrs {
		idxOf[ad] = i
	}
	var cc params.ChainConfig
	must(json.Unmarshal(ccJSON, &cc))

	now := uint64(time.Now().Unix())
	t0 := now - 20000
	vanity := make([]byte, 32)
	genesis := &types.Header{
		ParentHash: common.Hash{}, UncleHash: types.CalcUncleHash(nil), Root: types.EmptyRootHash,
		TxHash: types.EmptyRootHash, ReceiptHash: types.EmptyRootHash, Difficulty: istanbulcommon.DefaultDifficulty,
		Number: big.NewInt(0), GasLimit: 8000000, Time: t0, MixDigest: types.IstanbulDigest,
		Extra: ibftExtra(vanity, genesisVals),
	}
	if scenario == "qbft" || scenario == "qbft-valtrans" {
		genesis.Extra = qbftExtraBytes(vanity, genesisVals)
	}
	chain := &memChain{cfg: &cc, byHash: map[common.Hash]*types.Header{}, byNum: map[uint64]*types.Header{}}
	chain.insert(genesis)

	sbV := backends[npool]
	apis := sbV.APIs(chain)
	apiV := apis[0].Service.(*istanbulBackend.API)
	snapJSON := func(n uint64) string {
		bn := rpc.BlockNumber(n)
		s, err := apiV.GetSnapshot(&bn)
		if err != nil {
			return "error: " + err.Error()
		}
		b, err := json.Marshal(s)
		must(err)
		return string(b)
	}
	doc := &genDoc{Config: ccJSON, Genesis: hex.EncodeToString(mustRLP(genesis))}
	for _, ad := range addrs {
		doc.Addrs = append(doc.Addrs, ad.Hex())
	}

	record := func(kind string, h *types.Header, appended bool) {
		err := sbV.VerifyHeader(chain, h, true)
		st := genStep{Kind: kind, Header: hex.EncodeToString(mustRLP(h))}
		if err != nil {
			st.Err = err.Error()
			doc.Rejected++
		} else {
			doc.Accepted++
			if appended {
				chain.insert(h)
				st.Snap = snapJSON(h.Number.Uint64())
				// every backend follows the chain (warm snapshot caches, like a real node)
				for _, b := range backends[:npool] {
					_ = b.VerifyHeader(chain, h, true)
				}
			}
		}
		doc.Steps = append(doc.Steps, st)
	}

	for i := 0; i < steps; i++ {
		head := chain.CurrentHeader()
		number := new(big.Int).Add(head.Number, big.NewInt(1))
		bnHead := rpc.BlockNumber(head.Number.Uint64())
		snap, err := apiV.GetSnapshot(&bnHead)
		if err != nil {
			must(fmt.Errorf("snapshot at head %d: %v", head.Number, err))
		}

		// voting activity
		if r.Intn(100) < 18 {
			who := r.Intn(npool)
			cand := addrs[r.Intn(npool)]
			_, isVal := snap.ValSet.GetByAddress(cand)
			bnow := rpc.BlockNumber(head.Number.Uint64())
			sapi := backends[who].APIs(chain)[0].Service.(*istanbulBackend.API)
			_ = bnow
			if isVal == nil || snap.ValSet.Size() > 3 { // keep a quorum able to sign
				sapi.Propose(cand, isVal == nil)
			}
		}
		if r.Intn(100) < 4 {
			who := r.Intn(npool)
			sapi := backends[who].APIs(chain)[0].Service.(*istanbulBackend.API)
			sapi.Discard(addrs[r.Intn(npool)])
		}

		vlist := snap.ValSet.List()
		if len(vlist) <= 4 { // never let pending removals drop below a signing quorum
			for _, b := range backends[:npool] {
				bapi := b.APIs(chain)[0].Service.(*istanbulBackend.API)
				for _, v := range vlist {
					bapi.Discard(v.Address())
				}
			}
		}
		proposer := vlist[r.Intn(len(vlist))].Address()
		pb := backends[idxOf[proposer]]
		header := &types.Header{ParentHash: head.Hash(), Number: number, GasLimit: 8000000, GasUsed: 0}
		if err := pb.Prepare(chain, header); err != nil {
			continue // this proposer's own view of the validator set disagrees (Go quirk)
		}
		eng := pb.EngineForBlockNumber(number)
		period := pb.Engine() // keep the linter quiet about unused helpers
		_ = period
		cfgPeriod := uint64(1)
		if bp := bftPeriod(&cc, number); bp > 0 {
			cfgPeriod = bp
		}
		header.Time = head.Time + cfgPeriod + uint64(r.Intn(3))
		header.Root = common.BigToHash(big.NewInt(r.Int63()))
		header.TxHash, header.ReceiptHash, header.UncleHash = types.EmptyRootHash, types.EmptyRootHash, types.CalcUncleHash(nil)
		blk := types.NewBlockWithHeader(header)
		sealed, err := eng.Seal(chain, blk, snap.ValSet)
		if err != nil {
			continue
		}
		h2 := sealed.Header()

		isQBFT := pb.IsQBFTConsensusAt(number)
		round := int64(0)
		if isQBFT && r.Intn(100) < 25 {
			round = int64(1 + r.Intn(3))
		}
		F := snap.ValSet.F()
		k := F + 1 + r.Intn(len(vlist)-F)
		perm := r.Perm(len(vlist))
		seals := func(h *types.Header, n int, rnd int64) [][]byte {
			var out [][]byte
			for _, pi := range perm[:n] {
				key := keyOf[vlist[pi].Address()]
				var s []byte
				var err error
				if isQBFT {
					s, err = crypto.Sign(qbftengine.PrepareCommittedSeal(h, uint32(rnd)), key)
				} else {
					s, err = crypto.Sign(crypto.Keccak256(ibftengine.PrepareCommittedSeal(h.Hash())), key)
				}
				must(err)
				out = append(out, s)
			}
			return out
		}
		good := types.CopyHeader(h2)
		must(eng.CommitHeader(good, seals(h2, k, round), big.NewInt(round)))

		if r.Intn(100) < 28 {
			kind, mut := corrupt(r, eng, isQBFT, good, h2, vlist, keyOf, seals, round, F, head, cfgPeriod, now, keys)
			if mut != nil {
				record(kind, mut, false)
				continue
			}
		}
		record("valid", good, true)
	}

	doc.DB = map[string]string{}
	it := dbs[npool].NewIterator([]byte("istanbul-snapshot"), nil)
	for it.Next() {
		doc.DB[hex.EncodeToString(it.Key())] = hex.EncodeToString(it.Value())
	}
	it.Release()
	blob, err := json.Marshal(doc)
	must(err)
	os.Stdout.Write(blob)
}

func bftPeriod(cc *params.ChainConfig, number *big.Int) uint64 {
	var p uint64
	if cc.IBFT != nil && cc.IBFT.BFTConfig != nil {
		p = cc.IBFT.BlockPeriodSeconds
	}
	if cc.QBFT != nil && cc.QBFT.BFTConfig != nil {
		p = cc.QBFT.BlockPeriodSeconds
	}
	cc.GetTransitionValue(number, func(t params.Transition) {
		if t.BlockPeriodSeconds != 0 {
			p = t.BlockPeriodSeconds
		}
	})
	return p
}

func mustRLP(h *types.Header) []byte {
	b, err := rlp.EncodeToBytes(h)
	must(err)
	return b
}

func setExtra(isQBFT bool, h *types.Header, e interface{}) {
	if isQBFT {
		b, err := rlp.EncodeToBytes(e.(*types.QBFTExtra))
		must(err)
		h.Extra = b
		return
	}
	b, err := rlp.EncodeToBytes(e.(*types.IstanbulExtra))
	must(err)
	h.Extra = append(append([]byte{}, h.Extra[:types.IstanbulExtraVanity]...), b...)
}

// corrupt returns a damaged variant of the valid header, or nil when the chosen corruption
// does not apply.
func corrupt(r *rand.Rand, eng istanbul.Engine, isQBFT bool, good, unsealed *types.Header, vlist []istanbul.Validator,
	keyOf map[common.Address]*ecdsa.PrivateKey, seals func(*types.Header, int, int64) [][]byte, round int64, F int,
	head *types.Header, period, now uint64, keys []*ecdsa.PrivateKey) (string, *types.Header) {
	h := types.CopyHeader(good)
	rnd := func(n int) []byte { b := make([]byte, n); r.Read(b); return b }
	var qe *types.QBFTExtra
	var ie *types.IstanbulExtra
	var err error
	if isQBFT {
		qe, err = types.ExtractQBFTExtra(h)
	} else {
		ie, err = types.ExtractIstanbulExtra(h)
	}
	must(err)
	switch r.Intn(20) {
	case 0:
		h.Time = head.Time + period - 1
		if period == 0 {
			return "", nil
		}
		return "time-early", h
	case 1:
		h.Time = now + 5000
		return "time-future", h
	case 2:
		h.MixDigest = common.BytesToHash(rnd(32))
		return "mixdigest", h
	case 3:
		h.UncleHash = common.BytesToHash(rnd(32))
		return "uncle", h
	case 4:
		h.Difficulty = big.NewInt(2)
		return "difficulty", h
	case 5:
		h.Nonce = types.EncodeNonce(uint64(r.Int63()) | 1)
		return "nonce", h
	case 6:
		h.ParentHash = common.BytesToHash(rnd(32))
		return "parent", h
	case 7:
		if isQBFT {
			h.Coinbase = common.BytesToAddress(rnd(20))
			return "proposer", h
		}
		ie.Seal = rnd(65)
		setExtra(false, h, ie)
		return "seal-garbage", h
	case 8: // too few committed seals
		n := F
		if n == 0 {
			return "", nil
		}
		fresh := types.CopyHeader(unsealed)
		must(eng.CommitHeader(fresh, seals(unsealed, n, round), big.NewInt(round)))
		return "few-seals", fresh
	case 9: // committed seal from a non-validator
		ext := rnd(65)
		if isQBFT {
			qe.CommittedSeal = append(qe.CommittedSeal, ext)
			setExtra(true, h, qe)
		} else {
			ie.CommittedSeal = append(ie.CommittedSeal, ext)
			setExtra(false, h, ie)
		}
		return "seal-extra", h
	case 10: // duplicate seal
		if isQBFT {
			qe.CommittedSeal = append(qe.CommittedSeal, qe.CommittedSeal[0])
			setExtra(true, h, qe)
		} else {
			ie.CommittedSeal = append(ie.CommittedSeal, ie.CommittedSeal[0])
			setExtra(false, h, ie)
		}
		return "seal-dup", h
	case 11: // no committed seals
		if isQBFT {
			qe.CommittedSeal = [][]byte{}
			setExtra(true, h, qe)
		} else {
			ie.CommittedSeal = [][]byte{}
			setExtra(false, h, ie)
		}
		return "seal-none", h
	case 12: // short seal
		if isQBFT {
			qe.CommittedSeal[0] = qe.CommittedSeal[0][:60]
			setExtra(true, h, qe)
		} else {
			ie.CommittedSeal[0] = ie.CommittedSeal[0][:60]
			setExtra(false, h, ie)
		}
		return "seal-short", h
	case 13: // truncated extra
		h.Extra = h.Extra[:r.Intn(len(h.Extra))]
		return "extra-truncated", h
	case 14: // garbage extra
		h.Extra = append(append([]byte{}, h.Extra[:types.IstanbulExtraVanity]...), rnd(40+r.Intn(60))...)
		if isQBFT {
			h.Extra = rnd(60 + r.Intn(60))
		}
		return "extra-garbage", h
	case 15: // flipped bit in extra
		b := append([]byte{}, h.Extra...)
		b[r.Intn(len(b))] ^= byte(1 << uint(r.Intn(8)))
		h.Extra = b
		return "extra-bitflip", h
	case 16:
		if !isQBFT {
			return "", nil
		}
		qe.Round += uint32(1 + r.Intn(3))
		setExtra(true, h, qe)
		return "round-changed", h
	case 17:
		if isQBFT {
			qe.Validators = append(qe.Validators, common.BytesToAddress(rnd(20)))
			setExtra(true, h, qe)
		} else {
			ie.Validators = append(ie.Validators, common.BytesToAddress(rnd(20)))
			setExtra(false, h, ie)
		}
		return "validators-extra", h
	case 18:
		if isQBFT {
			qe.Vote = &types.ValidatorVote{RecipientAddress: common.BytesToAddress(rnd(20)), VoteType: 7}
			setExtra(true, h, qe)
			return "vote-type", h
		}
		return "", nil
	default:
		h.Number = new(big.Int).Add(h.Number, big.NewInt(int64(1+r.Intn(3))))
		return "number", h
	}
}

var _ = bytes.Equal

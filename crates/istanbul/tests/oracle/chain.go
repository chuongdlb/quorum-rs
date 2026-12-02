package main

// Commands that run the real GoQuorum istanbul backend over a Go chaindata directory.
//
//	istanbuloracle chain-verify <datadir> <chaindata> <ancient> <batch>
//	    verifies every header of the chain with Backend.VerifyHeaders (batches of <batch>) and
//	    prints one JSON line per block (validators, author and committers at that height) and a
//	    final {"head":N,"errors":K} line. The chaindata must be a writable copy: the backend
//	    stores its istanbul-snapshot<hash> entries in it.
//	istanbuloracle chain-snaps <datadir> <chaindata> <ancient> <height>...
//	    prints api.GetSnapshot (json.Marshal) at the heights.
//	istanbuloracle chain-headers <datadir> <chaindata> <ancient>
//	    stdin: one hex RLP header per line; prints "ok" or the error of Backend.VerifyHeader.
//	istanbuloracle chain-config <datadir> <chaindata> <ancient>
//	    prints the istanbul Config Go derives (CreateConsensusEngine) as JSON.

import (
	"bufio"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io/ioutil"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/ethereum/go-ethereum/common"
	istanbulBackend "github.com/ethereum/go-ethereum/consensus/istanbul/backend"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/eth/ethconfig"
	"github.com/ethereum/go-ethereum/ethdb"
	"github.com/ethereum/go-ethereum/node"
	"github.com/ethereum/go-ethereum/params"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/ethereum/go-ethereum/rpc"
)

type diskChain struct {
	cfg *params.ChainConfig
	db  ethdb.Database
}

func (c *diskChain) Config() *params.ChainConfig { return c.cfg }
func (c *diskChain) CurrentHeader() *types.Header {
	return c.GetHeaderByHash(rawdb.ReadHeadHeaderHash(c.db))
}
func (c *diskChain) GetHeader(hash common.Hash, number uint64) *types.Header {
	return rawdb.ReadHeader(c.db, hash, number)
}
func (c *diskChain) GetHeaderByNumber(number uint64) *types.Header {
	hash := rawdb.ReadCanonicalHash(c.db, number)
	if hash == (common.Hash{}) {
		return nil
	}
	return rawdb.ReadHeader(c.db, hash, number)
}
func (c *diskChain) GetHeaderByHash(hash common.Hash) *types.Header {
	n := rawdb.ReadHeaderNumber(c.db, hash)
	if n == nil {
		return nil
	}
	return rawdb.ReadHeader(c.db, hash, *n)
}

type opened struct {
	db    ethdb.Database
	chain *diskChain
	sb    *istanbulBackend.Backend
	api   *istanbulBackend.API
	stack *node.Node
	cfg   *ethconfig.Config
}

// openChain mirrors what the node does: the chain config comes from the database and the
// engine from ethconfig.CreateConsensusEngine with the node key of the data directory.
func openChain(datadir, chaindata, ancient string) *opened {
	// a scratch node directory holding a copy of the node key
	tmp, err := ioutil.TempDir("", "istanbul-oracle-node")
	must(err)
	must(os.MkdirAll(filepath.Join(tmp, "geth"), 0700))
	key, err := ioutil.ReadFile(filepath.Join(datadir, "geth", "nodekey"))
	must(err)
	must(ioutil.WriteFile(filepath.Join(tmp, "geth", "nodekey"), key, 0600))
	stack, err := node.New(&node.Config{DataDir: tmp, Name: "geth"})
	must(err)

	db, err := rawdb.NewLevelDBDatabaseWithFreezer(chaindata, 128, 128, ancient, "", false)
	must(err)
	genesis := rawdb.ReadCanonicalHash(db, 0)
	cc := rawdb.ReadChainConfig(db, genesis)
	if cc == nil {
		must(fmt.Errorf("no chain config"))
	}
	cfg := ethconfig.Defaults
	engine := ethconfig.CreateConsensusEngine(stack, cc, &cfg, nil, false, db)
	os.RemoveAll(tmp) // the node key is read; nothing else lives in the scratch directory
	sb, ok := engine.(*istanbulBackend.Backend)
	if !ok {
		must(fmt.Errorf("engine is %T, not an istanbul backend", engine))
	}
	chain := &diskChain{cfg: cc, db: db}
	apis := sb.APIs(chain)
	api := apis[0].Service.(*istanbulBackend.API)
	return &opened{db: db, chain: chain, sb: sb, api: api, stack: stack, cfg: &cfg}
}

type blockLine struct {
	N          uint64           `json:"n"`
	Hash       common.Hash      `json:"hash"`
	Err        string           `json:"err"`
	Validators []common.Address `json:"validators"`
	Author     common.Address   `json:"author"`
	Committers []common.Address `json:"committers"`
	SignersErr string           `json:"signersErr,omitempty"`
}

func chainVerify(a []string) {
	o := openChain(a[0], a[1], a[2])
	batch, _ := strconv.Atoi(a[3])
	head := o.chain.CurrentHeader().Number.Uint64()
	out := bufio.NewWriter(os.Stdout)
	defer out.Flush()
	enc := json.NewEncoder(out)

	nerr := 0
	emit := func(n uint64, errText string) {
		h := o.chain.GetHeaderByNumber(n)
		bn := rpc.BlockNumber(n)
		vals, verr := o.api.GetValidators(&bn)
		l := blockLine{N: n, Hash: h.Hash(), Err: errText, Validators: vals}
		if verr != nil {
			l.Err += " | validators: " + verr.Error()
		}
		if n > 0 {
			s, serr := o.api.GetSignersFromBlock(&bn)
			if serr != nil {
				l.SignersErr = serr.Error()
			} else {
				l.Author, l.Committers = s.Author, s.Committers
			}
		}
		must(enc.Encode(&l))
	}
	emit(0, "")
	for next := uint64(1); next <= head; {
		end := next + uint64(batch) - 1
		if end > head {
			end = head
		}
		var headers []*types.Header
		var seals []bool
		for n := next; n <= end; n++ {
			headers = append(headers, o.chain.GetHeaderByNumber(n))
			seals = append(seals, true)
		}
		abort, results := o.sb.VerifyHeaders(o.chain, headers, seals)
		for n := next; n <= end; n++ {
			err := <-results
			text := ""
			if err != nil {
				text = err.Error()
				nerr++
			}
			emit(n, text)
		}
		close(abort)
		next = end + 1
	}
	must(enc.Encode(map[string]interface{}{"head": head, "errors": nerr}))
}

func chainSnaps(a []string) {
	o := openChain(a[0], a[1], a[2])
	for _, h := range a[3:] {
		n, err := strconv.ParseUint(h, 10, 64)
		must(err)
		bn := rpc.BlockNumber(n)
		snap, err := o.api.GetSnapshot(&bn)
		if err != nil {
			fmt.Printf("%d error: %v\n", n, err)
			continue
		}
		blob, err := json.Marshal(snap)
		must(err)
		fmt.Printf("%d %s\n", n, blob)
	}
}

func chainHeaders(a []string) {
	o := openChain(a[0], a[1], a[2])
	sc := bufio.NewScanner(os.Stdin)
	sc.Buffer(make([]byte, 1<<20), 1<<24)
	for sc.Scan() {
		line := strings.TrimSpace(sc.Text())
		if line == "" {
			continue
		}
		raw, err := hex.DecodeString(line)
		if err != nil {
			fmt.Println("error: bad hex")
			continue
		}
		var h types.Header
		if err := rlp.DecodeBytes(raw, &h); err != nil {
			fmt.Println("decode error: " + err.Error())
			continue
		}
		if err := o.sb.VerifyHeader(o.chain, &h, true); err != nil {
			fmt.Println("err: " + err.Error())
		} else {
			fmt.Println("ok")
		}
	}
}

func chainConfig(a []string) {
	o := openChain(a[0], a[1], a[2])
	c := o.cfg.Istanbul
	out := map[string]interface{}{
		"requestTimeout":         c.RequestTimeout,
		"blockPeriod":            c.BlockPeriod,
		"emptyBlockPeriod":       c.EmptyBlockPeriod,
		"proposerPolicy":         c.ProposerPolicy.Id,
		"epoch":                  c.Epoch,
		"ceil2Nby3Block":         c.Ceil2Nby3Block,
		"allowedFutureBlockTime": c.AllowedFutureBlockTime,
		"testQBFTBlock":          c.TestQBFTBlock,
		"beneficiaryMode":        c.BeneficiaryMode,
		"blockReward":            c.BlockReward,
		"miningBeneficiary":      c.MiningBeneficiary,
		"validatorContract":      c.ValidatorContract,
		"validators":             c.Validators,
		"validatorSelectionMode": c.ValidatorSelectionMode,
		"maxRequestTimeoutSeconds": c.MaxRequestTimeoutSeconds,
		"transitions":            len(c.Transitions),
		"address":                o.sb.Address(),
	}
	blob, err := json.Marshal(out)
	must(err)
	fmt.Println(string(blob))
}

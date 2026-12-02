package main

// blockgen <genesis.json> <out.rlp> <blocks> <period> <nodekeyfile>... 
// Builds a sealed QBFT chain of empty blocks (as production's: 3 commit seals of the validators, state
// root unchanged, `period` seconds apart) with the real Go istanbul engine and writes the blocks (no
// genesis) as an RLP stream for `geth import`. The first 4 nodekeys must be the validators of the genesis.
import (
	"bufio"
	"crypto/ecdsa"
	"encoding/json"
	"fmt"
	"io/ioutil"
	"math/big"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/ethereum/go-ethereum/common"
	istanbulBackend "github.com/ethereum/go-ethereum/consensus/istanbul/backend"
	qbftengine "github.com/ethereum/go-ethereum/consensus/istanbul/qbft/engine"
	"github.com/ethereum/go-ethereum/core"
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

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}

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
func (c *memChain) GetHeaderByNumber(number uint64) *types.Header  { return c.byNum[number] }
func (c *memChain) GetHeaderByHash(hash common.Hash) *types.Header { return c.byHash[hash] }
func (c *memChain) insert(h *types.Header) {
	c.byHash[h.Hash()] = h
	c.byNum[h.Number.Uint64()] = h
	c.head = h
}
func (c *memChain) prune(below uint64) {
	for n := below; n > 0 && n+6000 > below; n-- {
		if h := c.byNum[n]; h != nil {
			delete(c.byNum, n)
			delete(c.byHash, h.Hash())
		} else {
			break
		}
	}
}

func mkNode(key *ecdsa.PrivateKey, cc *params.ChainConfig) (*istanbulBackend.Backend, ethdb.Database) {
	tmp, err := ioutil.TempDir("", "blockgen-node")
	must(err)
	must(os.MkdirAll(filepath.Join(tmp, "geth"), 0700))
	must(crypto.SaveECDSA(filepath.Join(tmp, "geth", "nodekey"), key))
	stack, err := node.New(&node.Config{DataDir: tmp, Name: "geth"})
	must(err)
	cfg := ethconfig.Defaults
	db := rawdb.NewMemoryDatabase()
	eng := ethconfig.CreateConsensusEngine(stack, cc, &cfg, nil, false, db)
	os.RemoveAll(tmp)
	sb, ok := eng.(*istanbulBackend.Backend)
	if !ok {
		must(fmt.Errorf("not an istanbul engine"))
	}
	return sb, db
}

func main() {
	a := os.Args[1:]
	gjson, err := ioutil.ReadFile(a[0])
	must(err)
	var genesis core.Genesis
	must(json.Unmarshal(gjson, &genesis))
	out := a[1]
	n, _ := strconv.Atoi(a[2])
	period, _ := strconv.ParseUint(a[3], 10, 64)
	var keys []*ecdsa.PrivateKey
	for _, f := range a[4:] {
		b, err := ioutil.ReadFile(f)
		must(err)
		k, err := crypto.HexToECDSA(strings.TrimSpace(string(b)))
		must(err)
		keys = append(keys, k)
	}
	cc := genesis.Config
	gblock := genesis.ToBlock(rawdb.NewMemoryDatabase())
	chain := &memChain{cfg: cc, byHash: map[common.Hash]*types.Header{}, byNum: map[uint64]*types.Header{}}
	chain.insert(gblock.Header())
	fmt.Fprintf(os.Stderr, "genesis %s root %s\n", gblock.Hash().Hex(), gblock.Root().Hex())

	keyOf := map[common.Address]*ecdsa.PrivateKey{}
	idxOf := map[common.Address]int{}
	backends := make([]*istanbulBackend.Backend, len(keys))
	for i, k := range keys {
		ad := crypto.PubkeyToAddress(k.PublicKey)
		keyOf[ad] = k
		idxOf[ad] = i
		backends[i], _ = mkNode(k, cc)
	}
	sbV, _ := mkNode(keys[0], cc) // verifier: its snapshot cache is only touched by VerifyHeader
	apiV := sbV.APIs(chain)[0].Service.(*istanbulBackend.API)

	f, err := os.Create(out)
	must(err)
	w := bufio.NewWriterSize(f, 1<<20)
	start := time.Now()
	for i := 1; i <= n; i++ {
		head := chain.CurrentHeader()
		number := new(big.Int).Add(head.Number, big.NewInt(1))
		bn := rpc.BlockNumber(head.Number.Uint64())
		snap, err := apiV.GetSnapshot(&bn)
		must(err)
		vlist := snap.ValSet.List()
		proposer := vlist[i%len(vlist)].Address()
		pb := backends[idxOf[proposer]]
		header := &types.Header{ParentHash: head.Hash(), Number: number, GasLimit: head.GasLimit, GasUsed: 0}
		must(pb.Prepare(chain, header))
		header.Time = head.Time + period
		header.Root = head.Root
		header.TxHash, header.ReceiptHash, header.UncleHash = types.EmptyRootHash, types.EmptyRootHash, types.CalcUncleHash(nil)
		eng := pb.EngineForBlockNumber(number)
		sealed, err := eng.Seal(chain, types.NewBlockWithHeader(header), snap.ValSet)
		must(err)
		h2 := sealed.Header()
		// 3 commit seals of the 4 validators (rotating), as production blocks carry
		q := 2*snap.ValSet.F() + 1
		var seals [][]byte
		for j := 0; j < q; j++ {
			v := vlist[(i+j)%len(vlist)].Address()
			s, err := crypto.Sign(qbftengine.PrepareCommittedSeal(h2, 0), keyOf[v])
			must(err)
			seals = append(seals, s)
		}
		good := types.CopyHeader(h2)
		must(eng.CommitHeader(good, seals, big.NewInt(0)))
		must(sbV.VerifyHeader(chain, good, true))
		chain.insert(good)
		blk := types.NewBlockWithHeader(good)
		enc, err := rlp.EncodeToBytes(blk)
		must(err)
		_, err = w.Write(enc)
		must(err)
		if i%1024 == 0 {
			chain.prune(uint64(i) - 5000)
		}
		if i%50000 == 0 {
			fmt.Fprintf(os.Stderr, "%d blocks, %.0f blocks/s\n", i, float64(i)/time.Since(start).Seconds())
		}
	}
	must(w.Flush())
	must(f.Close())
	fmt.Fprintf(os.Stderr, "done: head %d %s time %d\n", chain.head.Number.Uint64(), chain.head.Hash().Hex(), chain.head.Time)
}

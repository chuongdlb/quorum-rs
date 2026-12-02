// Command ethashgen seals a short ethash chain with real proof of work (audit 4, B). GoQuorum's
// geth refuses to mine without clique/istanbul/raft ("Consensus not specified"), so the chain is
// made with Go's own code: core.GenerateChain builds each block (coinbase gets the ethash
// reward; one value transfer per block) and ethash.Seal in ModeNormal (full DAG) seals it. The
// genesis JSON is read from -genesis; blocks 1..N are written to -out as an RLP stream, like
// `geth export`.
//
// Usage: ethashgen -genesis G.json -key HEXKEYFILE -n N -dir WORK -out chain.rlp
package main

import (
	"crypto/ecdsa"
	"encoding/json"
	"flag"
	"log"
	"math/big"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus/ethash"
	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/rlp"
)

func main() {
	gf := flag.String("genesis", "", "genesis json")
	kf := flag.String("key", "", "file with the hex private key of the sender")
	n := flag.Int("n", 20, "blocks")
	dir := flag.String("dir", "", "work dir (ethash cache and DAG)")
	out := flag.String("out", "", "output RLP")
	withTxs := flag.Bool("txs", true, "one value transfer per block")
	flag.Parse()
	var g core.Genesis
	b, err := os.ReadFile(*gf)
	if err != nil {
		log.Fatal(err)
	}
	if err := json.Unmarshal(b, &g); err != nil {
		log.Fatal(err)
	}
	kb, err := os.ReadFile(*kf)
	if err != nil {
		log.Fatal(err)
	}
	var key *ecdsa.PrivateKey
	if key, err = crypto.HexToECDSA(strings.TrimPrefix(strings.TrimSpace(string(kb)), "0x")); err != nil {
		log.Fatal(err)
	}
	from := crypto.PubkeyToAddress(key.PublicKey)
	engine := ethash.New(ethash.Config{PowMode: ethash.ModeNormal, CacheDir: filepath.Join(*dir, "cache"), CachesInMem: 2,
		DatasetDir: filepath.Join(*dir, "dag"), DatasetsInMem: 1, DatasetsOnDisk: 1}, nil, false)
	db := rawdb.NewMemoryDatabase()
	parent := g.MustCommit(db)
	signer := types.NewEIP155Signer(g.Config.ChainID)
	f, err := os.Create(*out)
	if err != nil {
		log.Fatal(err)
	}
	defer f.Close()
	t0 := time.Now()
	for i := 0; i < *n; i++ {
		blocks, _ := core.GenerateChain(g.Config, parent, engine, db, 1, func(_ int, bg *core.BlockGen) {
			bg.SetCoinbase(common.HexToAddress("0x00000000000000000000000000000000000c0b5e"))
			if !*withTxs {
				return
			}
			tx, err := types.SignTx(types.NewTransaction(bg.TxNonce(from), common.HexToAddress("0x00000000000000000000000000000000000a0d17"),
				big.NewInt(int64(i+1)), 21000, big.NewInt(0), nil), signer, key)
			if err != nil {
				log.Fatal(err)
			}
			bg.AddTx(tx)
		})
		results := make(chan *types.Block, 1)
		if err := engine.Seal(nil, blocks[0], results, nil); err != nil {
			log.Fatal(err)
		}
		sealed := <-results
		// GenerateChain committed the state under the root, which sealing does not change
		if err := rlp.Encode(f, sealed); err != nil {
			log.Fatal(err)
		}
		log.Printf("block %d sealed nonce=%d hash=%s t=%s", sealed.NumberU64(), sealed.Nonce(), sealed.Hash().Hex(), time.Since(t0).Round(time.Second))
		parent = sealed
	}
}

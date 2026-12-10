// Command forkgen writes three clique block files that make a reorg when imported in order, for
// the replay probe (audit 2, blockchain insert/reorg):
//
//	a.rlp  blocks 1..30 of branch A (from genesis)
//	c.rlp  blocks 6..20 of branch C (forks after block 5; total 20 < 30: a side chain, never canonical)
//	b.rlp  blocks 11..40 of branch B (forks after block 10; 40 > 30: reorg away from A)
//
// Every block holds value transfers that differ per branch (different recipients and amounts), so
// the reorg changes balances, tx lookups and receipts. Blocks are sealed in turn by the single
// clique signer of the genesis. The same three files are imported by Go (`geth import a b c`
// order a, c, b) and by the Rust replay, and the databases are compared.
//
// Usage: forkgen -genesis genesis-clique1-w4.json -key nodekey-0 -out DIR
package main

import (
	"crypto/ecdsa"
	"encoding/json"
	"flag"
	"fmt"
	"log"
	"math/big"
	"os"
	"path/filepath"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus/clique"
	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/params"
	"github.com/ethereum/go-ethereum/rlp"
)

func main() {
	gpath := flag.String("genesis", "", "clique genesis JSON")
	keyf := flag.String("key", "", "signer key file")
	out := flag.String("out", "", "output directory")
	flag.Parse()
	signerKey, err := crypto.LoadECDSA(*keyf)
	if err != nil {
		log.Fatal(err)
	}
	gj, err := os.ReadFile(*gpath)
	if err != nil {
		log.Fatal(err)
	}
	var gspec core.Genesis
	if err := json.Unmarshal(gj, &gspec); err != nil {
		log.Fatal(err)
	}
	db := rawdb.NewMemoryDatabase()
	genesis := gspec.MustCommit(db)
	config := gspec.Config
	var senders []*senderT
	for i := 0; i < 4; i++ {
		k, _ := crypto.ToECDSA(crypto.Keccak256([]byte(fmt.Sprintf("quorum-rs-acceptance/sender-%d", i))))
		a := crypto.PubkeyToAddress(k.PublicKey)
		if _, ok := gspec.Alloc[a]; !ok {
			log.Fatalf("sender %d %s not funded in genesis", i, a.Hex())
		}
		senders = append(senders, &senderT{key: k, addr: a})
	}
	signer := types.LatestSigner(config)
	engine := clique.New(config.Clique, db)

	// generate a single long chain per branch from genesis so that each branch's state is built by
	// GenerateChain itself; branches share their common prefix byte for byte (same generator).
	gen := func(n int, forkAt int, tag byte) []*types.Block {
		bdb := rawdb.NewMemoryDatabase()
		gspec.MustCommit(bdb)
		blocks, _ := core.GenerateChain(config, genesis, engine, bdb, n, func(i int, b *core.BlockGen) {
			b.SetDifficulty(big.NewInt(2))
			t := byte(0)
			if i >= forkAt {
				t = tag
			}
			for j, s := range senders {
				to := common.Address{0xfe, t, byte(i), byte(j)}
				amount := big.NewInt(int64(1000*(int(t)+1) + i*10 + j))
				tx, err := types.SignTx(types.NewTransaction(b.TxNonce(s.addr), to, amount, params.TxGas, big.NewInt(0), nil), signer, s.key)
				if err != nil {
					log.Fatal(err)
				}
				b.AddTx(tx)
			}
		})
		// seal in order (parent hashes change once the seal is in extraData)
		for i, block := range blocks {
			h := block.Header()
			if i > 0 {
				h.ParentHash = blocks[i-1].Hash()
			}
			vanity := make([]byte, 32)
			if i >= forkAt {
				vanity[0] = tag
			}
			h.Extra = append(vanity, make([]byte, 65)...)
			h.Difficulty = big.NewInt(2)
			sig, err := crypto.Sign(clique.SealHash(h).Bytes(), signerKey)
			if err != nil {
				log.Fatal(err)
			}
			copy(h.Extra[32:], sig)
			blocks[i] = block.WithSeal(h)
		}
		return blocks
	}
	a := gen(30, 30, 0)
	c := gen(20, 5, 'C')
	b := gen(40, 10, 'B')
	for i := 0; i < 5; i++ {
		if a[i].Hash() != c[i].Hash() || a[i].Hash() != b[i].Hash() {
			log.Fatalf("common prefix differs at %d", i+1)
		}
	}
	if a[9].Hash() != b[9].Hash() || a[5].Hash() == c[5].Hash() || a[10].Hash() == b[10].Hash() {
		log.Fatal("fork points are not where intended")
	}
	write := func(name string, bl []*types.Block) {
		f, err := os.Create(filepath.Join(*out, name))
		if err != nil {
			log.Fatal(err)
		}
		defer f.Close()
		for _, x := range bl {
			if err := rlp.Encode(f, x); err != nil {
				log.Fatal(err)
			}
		}
		fmt.Printf("%s blocks %d..%d head %s\n", name, bl[0].NumberU64(), bl[len(bl)-1].NumberU64(), bl[len(bl)-1].Hash().Hex())
	}
	write("a.rlp", a)
	write("c.rlp", c[5:])
	write("b.rlp", b[10:])
}

type senderT struct {
	key  *ecdsa.PrivateKey
	addr common.Address
}

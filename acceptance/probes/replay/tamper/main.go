// Command tamper writes negative-control chains for the replay probe (rule 11: the replay must be
// able to fail). It reads an RLP block file of a single-signer clique chain, changes one
// consensus-checked header field of block N, re-seals block N with the signer's key so that the
// seal is valid, and writes blocks 1..N. A replay that validates the field rejects block N; a replay
// that skips the check accepts it.
//
// Usage: tamper -in chain.rlp -key nodekey-0 -block N -field root|receipts|bloom|gasused|txhash|signer -out bad.rlp
package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"math/big"
	"os"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus/clique"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/rlp"
)

func main() {
	in := flag.String("in", "", "input RLP block file")
	keyf := flag.String("key", "", "hex private key file of the clique signer")
	num := flag.Uint64("block", 0, "block number to tamper")
	field := flag.String("field", "", "root|receipts|bloom|gasused|txhash")
	out := flag.String("out", "", "output RLP block file (blocks 1..N)")
	flag.Parse()
	key, err := crypto.LoadECDSA(*keyf)
	if err != nil {
		log.Fatal(err)
	}
	f, err := os.Open(*in)
	if err != nil {
		log.Fatal(err)
	}
	defer f.Close()
	o, err := os.Create(*out)
	if err != nil {
		log.Fatal(err)
	}
	defer o.Close()
	s := rlp.NewStream(f, 0)
	for {
		var b types.Block
		if err := s.Decode(&b); err != nil {
			if errors.Is(err, io.EOF) {
				log.Fatalf("block %d not found", *num)
			}
			log.Fatal(err)
		}
		n := b.NumberU64()
		if n == 0 {
			continue
		}
		if n < *num {
			if err := rlp.Encode(o, &b); err != nil {
				log.Fatal(err)
			}
			continue
		}
		h := b.Header()
		switch *field {
		case "root":
			h.Root[31] ^= 1
		case "receipts":
			h.ReceiptHash[31] ^= 1
		case "bloom":
			h.Bloom[255] ^= 1
		case "gasused":
			h.GasUsed++
		case "txhash":
			h.TxHash[31] ^= 1
		case "signer":
			// no field change: only the seal, made with -key (a key that is not a signer)
		default:
			log.Fatalf("unknown field %q", *field)
		}
		sig, err := crypto.Sign(clique.SealHash(h).Bytes(), key)
		if err != nil {
			log.Fatal(err)
		}
		copy(h.Extra[len(h.Extra)-65:], sig)
		nb := types.NewBlockWithHeader(h).WithBody(b.Transactions(), b.Uncles())
		if err := rlp.Encode(o, nb); err != nil {
			log.Fatal(err)
		}
		signer := crypto.PubkeyToAddress(key.PublicKey)
		fmt.Printf("tampered block %d field %s hash %s signer %s txs %d difficulty %v\n", n, *field, nb.Hash().Hex(), signer.Hex(), len(nb.Transactions()), new(big.Int).Set(h.Difficulty))
		_ = common.Hash{}
		return
	}
}

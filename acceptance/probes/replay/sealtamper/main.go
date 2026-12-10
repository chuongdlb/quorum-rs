// Command sealtamper writes negative-control chains for the replay probe on Istanbul (IBFT/QBFT)
// chains (audit 2, R-3b). Committed seals are not part of the Istanbul header hash, so a block's
// seals can be changed without breaking the chain's hash links. Block N's committed seals are
// changed and blocks 1..N are written:
//
//	drop     keep only the first seal (none if there is one)
//	dup      replace the last seal with a copy of the first (one validator counted twice)
//	garbage  flip one byte of the last seal's signature
//	none     unchanged (control: must be accepted)
//
// A verifier that checks committed seals rejects block N, as Go does.
//
// Usage: sealtamper -in chain.rlp -block N -mode drop|dup|garbage|none -out bad.rlp
package main

import (
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"os"

	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/rlp"
)

func tamper(seals [][]byte, _ int, mode string) [][]byte {
	switch mode {
	case "drop":
		// keep a single seal: below any quorum rule for N >= 2 (Go checks validSeal <= F
		// for some configs and QuorumSize for others; one seal fails both when F >= 1)
		if len(seals) > 1 {
			return seals[:1]
		}
		return seals[:0]
	case "dup":
		out := append([][]byte{}, seals...)
		out[len(out)-1] = append([]byte{}, seals[0]...)
		return out
	case "garbage":
		out := append([][]byte{}, seals...)
		s := append([]byte{}, out[len(out)-1]...)
		s[10] ^= 0xff
		out[len(out)-1] = s
		return out
	case "none":
		return seals
	}
	log.Fatalf("unknown mode %q", mode)
	return nil
}

func main() {
	in := flag.String("in", "", "input RLP block file")
	num := flag.Uint64("block", 0, "block to tamper")
	mode := flag.String("mode", "", "drop|dup|garbage|none")
	out := flag.String("out", "", "output RLP block file (blocks 1..N)")
	flag.Parse()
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
		kind := ""
		var before, after int
		if qe, err := types.ExtractQBFTExtra(h); err == nil {
			kind = "qbft"
			before = len(qe.CommittedSeal)
			qe.CommittedSeal = tamper(qe.CommittedSeal, len(qe.Validators), *mode)
			after = len(qe.CommittedSeal)
			if h.Extra, err = rlp.EncodeToBytes(qe); err != nil {
				log.Fatal(err)
			}
		} else if ie, err := types.ExtractIstanbulExtra(h); err == nil {
			kind = "ibft"
			before = len(ie.CommittedSeal)
			ie.CommittedSeal = tamper(ie.CommittedSeal, len(ie.Validators), *mode)
			after = len(ie.CommittedSeal)
			enc, err := rlp.EncodeToBytes(ie)
			if err != nil {
				log.Fatal(err)
			}
			h.Extra = append(append([]byte{}, h.Extra[:types.IstanbulExtraVanity]...), enc...)
		} else {
			log.Fatal("block is neither QBFT nor IBFT")
		}
		nb := types.NewBlockWithHeader(h).WithBody(b.Transactions(), b.Uncles())
		if nb.Hash() != b.Hash() {
			log.Fatalf("hash changed: %s -> %s", b.Hash().Hex(), nb.Hash().Hex())
		}
		if err := rlp.Encode(o, nb); err != nil {
			log.Fatal(err)
		}
		fmt.Printf("%s block %d mode %s seals %d -> %d hash %s (unchanged)\n", kind, n, *mode, before, after, nb.Hash().Hex())
		return
	}
}

// Independent header check for the interop harness (CRITERIA §5). Reads JSONL of
// eth_getBlockByNumber(n, false) results on stdin and, with the Go oracle's own types and
// engine code, prints per block:
//
//	<number> <hash-ok> <author>
//
// hash-ok: the keccak of the header rebuilt from the JSON fields equals the "hash" field, so a
// node cannot report a hash its header does not have. author: the sealer recovered from the
// seal (clique: extra seal over SealHash; ibft/qbft: proposer seal, the right format chosen per
// header; raft: "raftid:<hex id>" from the minter's extra seal). Genesis prints "-".
package main

import (
	"bufio"
	"encoding/json"
	"fmt"
	"os"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus/clique"
	"github.com/ethereum/go-ethereum/consensus/istanbul"
	ibftengine "github.com/ethereum/go-ethereum/consensus/istanbul/ibft/engine"
	qbftengine "github.com/ethereum/go-ethereum/consensus/istanbul/qbft/engine"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/rlp"
)

type raftSeal struct {
	RaftId    []byte
	Signature []byte
}

func main() {
	engine := os.Args[1]
	cfg := istanbul.DefaultConfig
	ib := ibftengine.NewEngine(cfg, common.Address{}, nil)
	qb := qbftengine.NewEngine(cfg, common.Address{}, nil)
	sc := bufio.NewScanner(os.Stdin)
	sc.Buffer(make([]byte, 1<<20), 1<<26)
	for sc.Scan() {
		var h types.Header
		var meta struct {
			Hash   common.Hash `json:"hash"`
			Number string      `json:"number"`
		}
		line := sc.Bytes()
		if err := json.Unmarshal(line, &meta); err != nil {
			fmt.Printf("? false parse:%v\n", err)
			continue
		}
		if err := json.Unmarshal(line, &h); err != nil {
			fmt.Printf("%s false parse:%v\n", meta.Number, err)
			continue
		}
		ok := h.Hash() == meta.Hash
		author := "-"
		if h.Number.Sign() > 0 {
			var a common.Address
			var err error
			switch engine {
			case "clique":
				if len(h.Extra) < 65 {
					err = fmt.Errorf("short extra")
					break
				}
				var pub []byte
				pub, err = crypto.Ecrecover(clique.SealHash(&h).Bytes(), h.Extra[len(h.Extra)-65:])
				if err == nil {
					copy(a[:], crypto.Keccak256(pub[1:])[12:])
				}
			case "ibft", "qbft":
				if _, e := types.ExtractQBFTExtra(&h); e == nil {
					a, err = qb.Author(&h)
				} else {
					a, err = ib.Author(&h)
				}
			case "raft":
				var s raftSeal
				if len(h.Extra) < 32 {
					err = fmt.Errorf("short extra")
					break
				}
				// The minter signs the header hash before roots and extra are final and no
				// node verifies that signature (raft/minter.go), so the raft id carried in the
				// seal is the attribution; the harness maps ids to nodes.
				if err = rlp.DecodeBytes(h.Extra[32:], &s); err == nil {
					fmt.Printf("%d %v raftid:%s\n", h.Number.Uint64(), ok, string(s.RaftId))
					continue
				}
			}
			if err != nil {
				author = "error:" + err.Error()
			} else {
				author = a.Hex()
			}
		}
		fmt.Printf("%d %v %s\n", h.Number.Uint64(), ok, author)
	}
}

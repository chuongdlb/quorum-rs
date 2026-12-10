// Command txgen writes the transaction battery of the pool/miner probe (audit 3, B: tx pool
// rules and miner ordering). Every tx is signed by Go's own code with the interop sender keys
// (interop-inputs/keys.json, chainId 2026). Output: one JSON object per line,
// {"name": ..., "raw": "0x..", "hash": "0x.."}, in the order the probe sends them.
//
// Usage: txgen -keys keys.json -out battery.jsonl
package main

import (
	"encoding/json"
	"flag"
	"log"
	"math/big"
	"os"
	"strings"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/common/hexutil"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
)

type keyFile struct {
	ChainID int64 `json:"chainId"`
	Senders []struct {
		Address string `json:"address"`
		Key     string `json:"key"`
	} `json:"senders"`
}

func main() {
	kf := flag.String("keys", "", "keys.json")
	out := flag.String("out", "", "output jsonl")
	flag.Parse()
	var k keyFile
	b, err := os.ReadFile(*kf)
	if err != nil {
		log.Fatal(err)
	}
	if err := json.Unmarshal(b, &k); err != nil {
		log.Fatal(err)
	}
	f, err := os.Create(*out)
	if err != nil {
		log.Fatal(err)
	}
	defer f.Close()
	enc := json.NewEncoder(f)
	chain := big.NewInt(k.ChainID)
	eip155 := types.NewEIP155Signer(chain)
	sink := common.HexToAddress("0x00000000000000000000000000000000000a0d17")
	emit := func(name string, s int, signer types.Signer, tx *types.Transaction) {
		key, err := crypto.HexToECDSA(strings.TrimPrefix(k.Senders[s].Key, "0x"))
		if err != nil {
			log.Fatal(err)
		}
		st, err := types.SignTx(tx, signer, key)
		if err != nil {
			log.Fatal(err)
		}
		raw, err := st.MarshalBinary()
		if err != nil {
			log.Fatal(err)
		}
		if err := enc.Encode(map[string]string{"name": name, "raw": hexutil.Encode(raw), "hash": st.Hash().Hex()}); err != nil {
			log.Fatal(err)
		}
	}
	transfer := func(nonce uint64, value int64, gas uint64, price int64, data []byte) *types.Transaction {
		return types.NewTransaction(nonce, sink, big.NewInt(value), gas, big.NewInt(price), data)
	}
	// pool admission rules
	emit("s0-n0-valid", 0, eip155, transfer(0, 1, 21000, 0, nil))
	emit("s0-n0-duplicate", 0, eip155, transfer(0, 1, 21000, 0, nil))
	emit("s0-n0-replacement-same-price", 0, eip155, transfer(0, 2, 21000, 0, nil))
	emit("s1-n0-gasprice-1", 1, eip155, transfer(0, 1, 21000, 1, nil))
	emit("s1-n0-intrinsic-gas-too-low", 1, eip155, transfer(0, 1, 20999, 0, nil))
	emit("s1-n0-gas-above-block-limit", 1, eip155, transfer(0, 1, 50_000_001, 0, nil))
	emit("s1-n0-data-65KiB+1", 1, eip155, transfer(0, 0, 2_000_000, 0, make([]byte, 64*1024+1)))
	emit("s1-n0-data-60KiB", 1, eip155, transfer(0, 0, 2_000_000, 0, make([]byte, 60*1024)))
	emit("s2-n2-gap", 2, eip155, transfer(2, 1, 21000, 0, nil))
	emit("s2-n0", 2, eip155, transfer(0, 1, 21000, 0, nil))
	emit("s3-n0-insufficient-funds", 3, eip155, types.NewTransaction(0, sink, new(big.Int).Lsh(big.NewInt(1), 200), 21000, big.NewInt(0), nil))
	emit("s4-n0-unprotected", 4, types.HomesteadSigner{}, transfer(0, 1, 21000, 0, nil))
	emit("s4-n0-wrong-chainid", 4, types.NewEIP155Signer(big.NewInt(k.ChainID+1)), transfer(0, 1, 21000, 0, nil))
	emit("s3-n0-valid", 3, eip155, transfer(0, 1, 21000, 0, nil))
	// contract creation: init code returning the one-byte runtime 0x00
	create := types.NewContractCreation(0, big.NewInt(0), 100000, big.NewInt(0), common.FromHex("0x600160008160ff8253f3"))
	emit("s5-n0-create", 5, eip155, create)
	// ordering: interleaved senders, out-of-order nonces
	for n := uint64(0); n < 5; n++ {
		for s := 6; s < 10; s++ {
			if s == 7 && n == 0 {
				continue
			}
			emit("order-s"+string(rune('0'+s))+"-n"+string(rune('0'+n)), s, eip155, transfer(n, int64(n+1), 21000, 0, nil))
		}
	}
	emit("order-s7-n0-late", 7, eip155, transfer(0, 1, 21000, 0, nil))
	// a large tx that does not fit with everything else in one block (fills gas)
	emit("s9-n5-big-gas", 9, eip155, transfer(5, 1, 45_000_000, 0, nil))
	emit("s8-n5-after-big", 8, eip155, transfer(5, 1, 21000, 0, nil))
}

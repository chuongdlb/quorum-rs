// Command txgen2 writes the second battery of the pool/miner probe (audit 4, C): blocks that
// split under the gas limit, price ordering and replacement on a gas-price-enabled chain. Every
// tx is signed by Go's own code with the interop sender keys (keys.json, chainId 2026).
// Output: one JSON object per line, {"name": ..., "raw": "0x..", "hash": "0x.."}, in send order.
//
//   burn-*      sender 2, nonces 0-4: contract creations whose init code loops until out of
//               gas (JUMPDEST PUSH1 0 JUMP), 20M gas each, so each uses its whole gas limit
//               and only two fit in a 50M block;
//   price-*     senders 3-7, one 21000-gas transfer each at prices 3, 9, 1, 7, 5;
//   s0-*        sender 0, nonces 0-2 at prices 2, 10, 1 (nonce order beats price);
//   s1-*        sender 1: nonce 0 price 0; nonce 1 price 10, then a replacement at 10
//               (underpriced: needs a 10% bump), then one at 20 (accepted);
//   s8-*        sender 8: nonce 0 at price 4 with 30M gas burn (does not fit next to two burns).
//
// Usage: txgen2 -keys keys.json -out battery2.jsonl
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
	signer := types.NewEIP155Signer(big.NewInt(k.ChainID))
	sink := common.HexToAddress("0x00000000000000000000000000000000000a0d17")
	emit := func(name string, s int, tx *types.Transaction) {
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
	transfer := func(nonce uint64, price int64) *types.Transaction {
		return types.NewTransaction(nonce, sink, big.NewInt(1), 21000, big.NewInt(price), nil)
	}
	burn := func(nonce uint64, gas uint64, price int64) *types.Transaction {
		return types.NewContractCreation(nonce, big.NewInt(0), gas, big.NewInt(price), []byte{0x5b, 0x60, 0x00, 0x56})
	}
	for n := uint64(0); n < 5; n++ {
		emit("burn-s2-n"+string(rune('0'+n)), 2, burn(n, 20_000_000, 5))
	}
	for i, p := range []int64{3, 9, 1, 7, 5} {
		emit("price-s"+string(rune('3'+i))+"-p", 3+i, transfer(0, p))
	}
	for n, p := range []int64{2, 10, 1} {
		emit("s0-n"+string(rune('0'+n)), 0, transfer(uint64(n), p))
	}
	emit("s1-n0-price0", 1, transfer(0, 0))
	emit("s1-n1-price10", 1, transfer(1, 10))
	emit("s1-n1-replace-price10", 1, types.NewTransaction(1, sink, big.NewInt(2), 21000, big.NewInt(10), nil))
	emit("s1-n1-replace-price11", 1, types.NewTransaction(1, sink, big.NewInt(3), 21000, big.NewInt(11), nil))
	emit("s1-n1-replace-price20", 1, types.NewTransaction(1, sink, big.NewInt(4), 21000, big.NewInt(20), nil))
	emit("s8-n0-burn30M", 8, burn(0, 30_000_000, 4))
}

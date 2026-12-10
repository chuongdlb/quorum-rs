package main

import (
	"encoding/hex"
	"fmt"
	"os"

	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/rlp"
)

func main() {
	b, _ := hex.DecodeString(os.Args[2])
	if os.Args[1] == "txs" {
		var v types.Transactions
		if err := rlp.DecodeBytes(b, &v); err != nil {
			fmt.Println("err", err)
		} else {
			fmt.Println("ok", len(v), "elements")
		}
		return
	}
	var v []*types.ReceiptForStorage
	if err := rlp.DecodeBytes(b, &v); err != nil {
		fmt.Println("err", err)
	} else {
		fmt.Println("ok", len(v), "elements")
	}
}

package main

import (
	"fmt"
	"os"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/trie"
)

// prints "<leafkey hex> <value hex>" for every leaf of the (non-secure) trie at ROOT
func main() {
	db, err := rawdb.NewLevelDBDatabase(os.Args[1], 16, 16, "", true)
	if err != nil {
		panic(err)
	}
	t, err := trie.New(common.HexToHash(os.Args[2]), trie.NewDatabase(db))
	if err != nil {
		panic(err)
	}
	it := trie.NewIterator(t.NodeIterator(nil))
	for it.Next() {
		fmt.Printf("%x %x\n", it.Key, it.Value)
	}
	db.Close()
}

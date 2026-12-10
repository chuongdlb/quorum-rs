// rawdump DIR: every key/value of DIR/geth/chaindata with prefix "B" (bloombits) or "iB" (index metadata), hex, in key order
package main

import (
	"encoding/hex"
	"fmt"
	"os"

	"github.com/syndtr/goleveldb/leveldb"
	"github.com/syndtr/goleveldb/leveldb/opt"
	"github.com/syndtr/goleveldb/leveldb/util"
)

func main() {
	db, err := leveldb.OpenFile(os.Args[1]+"/geth/chaindata", &opt.Options{ReadOnly: true})
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	defer db.Close()
	for _, p := range []string{"B", "iB"} {
		it := db.NewIterator(util.BytesPrefix([]byte(p)), nil)
		for it.Next() {
			fmt.Printf("%s %s\n", hex.EncodeToString(it.Key()), hex.EncodeToString(it.Value()))
		}
		it.Release()
	}
}

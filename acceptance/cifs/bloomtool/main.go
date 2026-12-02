// bloomtool dump|drop|count DIR : inspects or removes the bloombits index of a geth datadir (DIR/geth/chaindata), offline.
//   dump  prints "section N head H bits B digest D" per stored section (sha256 over the bit keys and values in key order)
//         plus the iB metadata ("count", "shead"+section) so two datadirs can be diffed
//   drop  deletes every bloombits entry ("B"+bit+section+head) and the iB metadata (an un-indexed datadir)
//   count prints the number of stored sections (iBcount)
package main

import (
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"hash"
	"os"
	"sort"

	"github.com/syndtr/goleveldb/leveldb"
	"github.com/syndtr/goleveldb/leveldb/opt"
	"github.com/syndtr/goleveldb/leveldb/util"
)

func main() {
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "usage: bloomtool dump|drop|count DIR")
		os.Exit(2)
	}
	cmd, dir := os.Args[1], os.Args[2]+"/geth/chaindata"
	ro := cmd != "drop"
	db, err := leveldb.OpenFile(dir, &opt.Options{ReadOnly: ro, OpenFilesCacheCapacity: 64, BlockCacheCapacity: 16 << 20, WriteBuffer: 4 << 20})
	if err != nil {
		fmt.Fprintln(os.Stderr, "open:", err)
		os.Exit(1)
	}
	defer db.Close()
	switch cmd {
	case "count":
		v, err := db.Get([]byte("iBcount"), nil)
		if err != nil || len(v) != 8 {
			fmt.Println(0)
			return
		}
		fmt.Println(binary.BigEndian.Uint64(v))
	case "dump":
		type sec struct {
			h    hash.Hash
			head []byte
			n    int
		}
		secs := map[uint64]*sec{}
		it := db.NewIterator(util.BytesPrefix([]byte("B")), nil)
		for it.Next() {
			k := it.Key()
			if len(k) != 1+2+8+32 {
				continue
			}
			s := binary.BigEndian.Uint64(k[3:11])
			e := secs[s]
			if e == nil {
				e = &sec{h: sha256.New(), head: append([]byte{}, k[11:]...)}
				secs[s] = e
			}
			e.h.Write(k)
			e.h.Write(it.Value())
			e.n++
		}
		it.Release()
		var keys []uint64
		for s := range secs {
			keys = append(keys, s)
		}
		sort.Slice(keys, func(i, j int) bool { return keys[i] < keys[j] })
		for _, s := range keys {
			e := secs[s]
			fmt.Printf("section %d head %x bits %d digest %x\n", s, e.head, e.n, e.h.Sum(nil))
		}
		it = db.NewIterator(util.BytesPrefix([]byte("iB")), nil)
		for it.Next() {
			fmt.Printf("meta %q = %x\n", it.Key(), it.Value())
		}
		it.Release()
	case "drop":
		batch := new(leveldb.Batch)
		n := 0
		for _, pre := range []string{"B", "iB"} {
			it := db.NewIterator(util.BytesPrefix([]byte(pre)), nil)
			for it.Next() {
				k := it.Key()
				if pre == "B" && len(k) != 1+2+8+32 {
					continue
				}
				batch.Delete(append([]byte{}, k...))
				n++
				if batch.Len() >= 10000 {
					if err := db.Write(batch, nil); err != nil {
						panic(err)
					}
					batch.Reset()
				}
			}
			it.Release()
		}
		if err := db.Write(batch, nil); err != nil {
			panic(err)
		}
		fmt.Println("deleted", n, "keys")
	}
}

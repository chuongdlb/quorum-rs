// Command ldbtrie writes and reads tries stored in a real LevelDB directory with the Go
// trie.Database, for the Rust port's on-disk interop tests.
//
//	ldbtrie write <dir> <seed> <n> <secure 0|1>      build a (secure) trie of n leaves, commit it to the leveldb at <dir>; print "root digest"
//	ldbtrie read  <dir> <root-hex>                   open trie <root> from <dir>; print "count digest" of its leaves
//	ldbtrie preimage <dir> <hash-hex>                print the preimage stored under the hash (or "none")
package main

import (
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"os"
	"strconv"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/ethdb/leveldb"
	"github.com/ethereum/go-ethereum/trie"
	"golang.org/x/crypto/sha3"
)

func splitmix(x *uint64) uint64 {
	*x += 0x9e3779b97f4a7c15
	z := *x
	z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9
	z = (z ^ (z >> 27)) * 0x94d049bb133111eb
	return z ^ (z >> 31)
}

func bytesOf(s *uint64, n int) []byte {
	b := make([]byte, n)
	for i := 0; i < n; i += 8 {
		var w [8]byte
		binary.LittleEndian.PutUint64(w[:], splitmix(s))
		copy(b[i:], w[:])
	}
	return b
}

func item(seed, i uint64) (key, val []byte) {
	st := seed*1000003 + i
	x := splitmix(&st)
	klen := 32
	if x%3 == 0 {
		klen = 1 + int((x>>8)%12) // short keys create deep shared prefixes and embedded nodes
	}
	vlen := 1 + int((x>>20)%90)
	ks := seed*7919 + i
	return bytesOf(&ks, klen), bytesOf(&st, vlen)
}

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}

func writeKV(h interface{ Write([]byte) (int, error) }, k, v []byte) {
	var l [4]byte
	binary.BigEndian.PutUint32(l[:], uint32(len(k)))
	h.Write(l[:])
	h.Write(k)
	binary.BigEndian.PutUint32(l[:], uint32(len(v)))
	h.Write(l[:])
	h.Write(v)
}

func main() {
	n := func(i int) uint64 {
		v, err := strconv.ParseUint(os.Args[i], 10, 64)
		must(err)
		return v
	}
	db, err := leveldb.New(os.Args[2], 16, 16, "", false)
	must(err)
	defer db.Close()
	switch os.Args[1] {
	case "write":
		seed, cnt, secure := n(3), n(4), n(5) == 1
		tdb := trie.NewDatabaseWithConfig(db, &trie.Config{Cache: 16, Preimages: secure})
		var tr interface {
			Update(key, value []byte)
			NodeIterator(start []byte) trie.NodeIterator
			Commit(onleaf trie.LeafCallback) (common.Hash, error)
		}
		if secure {
			st, err := trie.NewSecure(common.Hash{}, tdb)
			must(err)
			tr = st
		} else {
			pt, err := trie.New(common.Hash{}, tdb)
			must(err)
			tr = pt
		}
		for i := uint64(0); i < cnt; i++ {
			k, v := item(seed, i)
			tr.Update(k, v)
		}
		h := sha3.NewLegacyKeccak256()
		it := trie.NewIterator(tr.NodeIterator(nil))
		for it.Next() {
			writeKV(h, it.Key, it.Value)
		}
		root, err := tr.Commit(nil)
		must(err)
		must(tdb.Commit(root, false, nil))
		fmt.Printf("%x %x\n", root, h.Sum(nil))
	case "read":
		rb, err := hex.DecodeString(os.Args[3])
		must(err)
		tdb := trie.NewDatabase(db)
		tr, err := trie.New(common.BytesToHash(rb), tdb)
		must(err)
		h := sha3.NewLegacyKeccak256()
		it := trie.NewIterator(tr.NodeIterator(nil))
		cnt := 0
		for it.Next() {
			writeKV(h, it.Key, it.Value)
			cnt++
		}
		must(it.Err)
		fmt.Printf("%d %x\n", cnt, h.Sum(nil))
	case "keys":
		it := db.NewIterator(nil, nil)
		for it.Next() {
			fmt.Printf("%x\n", it.Key())
		}
		it.Release()
	case "preimage":
		hb, _ := hex.DecodeString(os.Args[3])
		if p := rawdb.ReadPreimage(db, common.BytesToHash(hb)); p != nil {
			fmt.Printf("%x\n", p)
		} else {
			fmt.Println("none")
		}
	default:
		panic("unknown command")
	}
}

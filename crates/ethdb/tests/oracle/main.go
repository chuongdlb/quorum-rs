// Go oracle for the quorum-ethdb interop tests. It drives the real go-ethereum
// ethdb/leveldb (goleveldb) and rawdb freezer packages.
//
//	oracle write   <dir> <prefix> <n> <valsize> <delevery>   write n entries, print model digest
//	oracle digest  <dir> [compact]                           print "count digest" of the whole db
//	oracle mutate  <dir> <prefix> <n> <valsize> <delevery>   load db, add n entries, delete some, print model digest
//	oracle stats   <dir>                                     print leveldb.stats
package main

import (
	"fmt"
	"os"
	"sort"
	"strconv"

	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/ethdb"
	"github.com/ethereum/go-ethereum/ethdb/leveldb"
	"golang.org/x/crypto/sha3"
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}

// value is compressible but key dependent: 16 byte pseudo random block repeated.
func value(prefix string, i int, size int) []byte {
	seed := crypto.Keccak256([]byte(fmt.Sprintf("%s%d", prefix, i)))[:16]
	v := make([]byte, 0, size)
	for len(v) < size {
		v = append(v, seed...)
	}
	return v[:size]
}

func digestOf(model map[string][]byte) string {
	keys := make([]string, 0, len(model))
	for k := range model {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	h := sha3.NewLegacyKeccak256()
	for _, k := range keys {
		writeKV(h, []byte(k), model[k])
	}
	return fmt.Sprintf("%d %x", len(keys), h.Sum(nil))
}

type hasher interface{ Write([]byte) (int, error) }

func writeKV(h hasher, k, v []byte) {
	var l [4]byte
	l[0], l[1], l[2], l[3] = byte(len(k)>>24), byte(len(k)>>16), byte(len(k)>>8), byte(len(k))
	h.Write(l[:])
	h.Write(k)
	l[0], l[1], l[2], l[3] = byte(len(v)>>24), byte(len(v)>>16), byte(len(v)>>8), byte(len(v))
	h.Write(l[:])
	h.Write(v)
}

func digestDB(db ethdb.KeyValueStore) string {
	it := db.NewIterator(nil, nil)
	defer it.Release()
	h := sha3.NewLegacyKeccak256()
	n := 0
	for it.Next() {
		writeKV(h, it.Key(), it.Value())
		// every iterated key must also be found by point lookups (exercises bloom filters)
		got, err := db.Get(it.Key())
		must(err)
		if string(got) != string(it.Value()) {
			must(fmt.Errorf("Get(%q) differs from iterated value", it.Key()))
		}
		if ok, err := db.Has(append([]byte("absent-"), it.Key()...)); err != nil || ok {
			must(fmt.Errorf("absent key reported present (%v)", err))
		}
		n++
	}
	must(it.Error())
	return fmt.Sprintf("%d %x", n, h.Sum(nil))
}

func fill(db ethdb.KeyValueStore, model map[string][]byte, prefix string, n, size, delEvery int) {
	b := db.NewBatch()
	for i := 0; i < n; i++ {
		k := []byte(fmt.Sprintf("%s%08d", prefix, i))
		v := value(prefix, i, size)
		must(b.Put(k, v))
		model[string(k)] = v
		if b.ValueSize() > 100*1024 {
			must(b.Write())
			b.Reset()
		}
	}
	must(b.Write())
	b.Reset()
	if delEvery > 0 {
		for i := 0; i < n; i += delEvery {
			k := []byte(fmt.Sprintf("%s%08d", prefix, i))
			must(b.Delete(k))
			delete(model, string(k))
		}
		must(b.Write())
	}
}

func main() {
	if len(os.Args) < 3 {
		fmt.Fprintln(os.Stderr, "usage: oracle <cmd> <dir> ...")
		os.Exit(2)
	}
	cmd, dir := os.Args[1], os.Args[2]
	atoi := func(i int) int {
		v, err := strconv.Atoi(os.Args[i])
		must(err)
		return v
	}
	switch cmd {
	case "write", "mutate":
		db, err := leveldb.New(dir, 16, 16, "", false)
		must(err)
		model := map[string][]byte{}
		if cmd == "mutate" {
			it := db.NewIterator(nil, nil)
			for it.Next() {
				model[string(it.Key())] = append([]byte{}, it.Value()...)
			}
			must(it.Error())
			it.Release()
		}
		fill(db, model, os.Args[3], atoi(4), atoi(5), atoi(6))
		fmt.Println(digestOf(model))
		must(db.Close())
	case "digest":
		db, err := leveldb.New(dir, 16, 16, "", false)
		must(err)
		if len(os.Args) > 3 && os.Args[3] == "compact" {
			must(db.Compact(nil, nil))
		}
		fmt.Println(digestDB(db))
		must(db.Close())
	case "stats":
		db, err := leveldb.New(dir, 16, 16, "", false)
		must(err)
		s, err := db.Stat("leveldb.stats")
		must(err)
		fmt.Print(s)
		must(db.Close())
	default:
		fmt.Fprintln(os.Stderr, "unknown command", cmd)
		os.Exit(2)
	}
}

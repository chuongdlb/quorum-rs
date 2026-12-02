// Command bench is the Go side of the trie CPU / RSS comparison (see examples/bench.rs).
// usage: bench <n>
package main

import (
	"encoding/binary"
	"fmt"
	"os"
	"strconv"
	"time"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/ethdb/memorydb"
	"github.com/ethereum/go-ethereum/trie"
	"golang.org/x/crypto/sha3"
)

func key(i uint64) []byte {
	var b [8]byte
	binary.BigEndian.PutUint64(b[:], i)
	return crypto.Keccak256(b[:])
}

func value(i uint64) []byte {
	var b [8]byte
	binary.BigEndian.PutUint64(b[:], i)
	h := crypto.Keccak256(b[:], []byte("v"))
	v := make([]byte, 0, 72)
	for len(v) < 70 {
		v = append(v, h...)
	}
	return v[:70]
}

var t0 = time.Now()

func lap(what string) {
	if os.Getenv("BENCH_PHASES") != "" {
		fmt.Fprintf(os.Stderr, "%10s: %v\n", what, time.Since(t0))
	}
	t0 = time.Now()
}

func main() {
	n, _ := strconv.ParseUint(os.Args[1], 10, 64)
	disk := memorydb.New()
	db := trie.NewDatabase(disk)
	tr, _ := trie.New(common.Hash{}, db)
	for i := uint64(0); i < n; i++ {
		tr.Update(key(i), value(i))
	}
	lap("insert")
	root := tr.Hash()
	lap("hash")
	croot, _ := tr.Commit(nil)
	if root != croot {
		panic("root mismatch")
	}
	lap("commit")
	// Move everything to the "disk"
	if err := db.Commit(root, false, nil); err != nil {
		panic(err)
	}
	lap("dbcommit")
	// Reload the trie from disk and read random keys
	db2 := trie.NewDatabase(disk)
	tr2, err := trie.New(root, db2)
	if err != nil {
		panic(err)
	}
	sum := sha3.NewLegacyKeccak256()
	for i := uint64(0); i < n/4; i++ {
		k := (i * 2654435761) % n
		v := tr2.Get(key(k))
		sum.Write(v)
	}
	lap("reads")
	// Iterate all leaves
	it := trie.NewIterator(tr2.NodeIterator(nil))
	cnt := 0
	for it.Next() {
		sum.Write(it.Key[:4])
		cnt++
	}
	lap("iterate")
	// Proofs
	proofs := 0
	for i := uint64(0); i < n/50; i++ {
		p := memorydb.New()
		if err := tr2.Prove(key((i*7919)%n), 0, p); err != nil {
			panic(err)
		}
		proofs += p.Len()
	}
	lap("proofs")
	// Updates on top of the reloaded trie followed by commit
	for i := uint64(0); i < n/10; i++ {
		tr2.Update(key(i), value(i+n))
	}
	lap("update")
	root2, _ := tr2.Commit(nil)
	lap("commit2")
	fmt.Printf("%x %x %d %d %x\n", root, root2, cnt, proofs, sum.Sum(nil))
}

// Go side of the trie walk probe (audit 1), compiled into the Go checkout with -overlay.
// On a COPY of a Go chaindata: walks the state trie at ROOT and every storage trie it
// references with NodeIterator, and for every leaf builds Prove() and VerifyProof()s it,
// plus a proof of absence for a neighbouring key. Output lines:
//   N <trie> <path> <hash> <leaf> <leafkey> <sha256(blob)> <sha256(leafproof)>
//   P <trie> <key> <sha256(sorted proof nodes)> <n nodes> <verify value sha|nil|ERR>
//   A <trie> <key'> <sha256(sorted proof nodes)> <n nodes> <verify value sha|nil|ERR>
package main

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"fmt"
	"os"
	"sort"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/state"
	"github.com/ethereum/go-ethereum/ethdb/memorydb"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/ethereum/go-ethereum/trie"
)

func shaList(l [][]byte) string {
	h := sha256.New()
	for _, x := range l {
		fmt.Fprintf(h, "%x\n", x)
	}
	return fmt.Sprintf("%x", h.Sum(nil))
}

func proofOf(t *trie.Trie, root common.Hash, key []byte) (string, int, string) {
	db := memorydb.New()
	if err := t.Prove(key, 0, db); err != nil {
		return "ERR", 0, "ERR"
	}
	var nodes [][]byte
	it := db.NewIterator(nil, nil)
	for it.Next() {
		nodes = append(nodes, append(append([]byte{}, it.Key()...), it.Value()...))
	}
	it.Release()
	sort.Slice(nodes, func(i, j int) bool { return bytes.Compare(nodes[i], nodes[j]) < 0 })
	v, err := trie.VerifyProof(root, key, db)
	vs := "nil"
	if err != nil {
		vs = "ERR"
	} else if v != nil {
		vs = fmt.Sprintf("%x", sha256.Sum256(v))
	}
	return shaList(nodes), len(nodes), vs
}

func walk(w *bufio.Writer, tdb *trie.Database, root common.Hash, name string, storage map[common.Hash]bool) {
	t, err := trie.New(root, tdb)
	if err != nil {
		fmt.Fprintf(w, "E\t%s\t%v\n", name, err)
		return
	}
	var leaves [][]byte
	it := t.NodeIterator(nil)
	for it.Next(true) {
		if it.Leaf() {
			blob := it.LeafBlob()
			fmt.Fprintf(w, "N\t%s\t%x\t%x\ttrue\t%x\t%x\t%s\n", name, it.Path(), it.Hash(), it.LeafKey(), sha256.Sum256(blob), shaList(it.LeafProof()))
			leaves = append(leaves, append([]byte{}, it.LeafKey()...))
			if storage != nil {
				var acc state.Account
				if err := rlp.DecodeBytes(blob, &acc); err == nil && acc.Root != (common.Hash{}) {
					storage[acc.Root] = true
				}
			}
		} else {
			fmt.Fprintf(w, "N\t%s\t%x\t%x\tfalse\t-\t-\t-\n", name, it.Path(), it.Hash())
		}
	}
	if it.Error() != nil {
		fmt.Fprintf(w, "E\t%s\t%v\n", name, it.Error())
	}
	for _, k := range leaves {
		s, n, v := proofOf(t, root, k)
		fmt.Fprintf(w, "P\t%s\t%x\t%s\t%d\t%s\n", name, k, s, n, v)
		k2 := append([]byte{}, k...)
		k2[len(k2)-1] ^= 1
		s, n, v = proofOf(t, root, k2)
		fmt.Fprintf(w, "A\t%s\t%x\t%s\t%d\t%s\n", name, k2, s, n, v)
	}
}

func main() {
	db, err := rawdb.NewLevelDBDatabase(os.Args[1], 16, 16, "", true)
	if err != nil {
		panic(err)
	}
	root := common.HexToHash(os.Args[2])
	f, _ := os.Create(os.Args[3])
	w := bufio.NewWriterSize(f, 1<<20)
	tdb := trie.NewDatabase(db)
	storage := map[common.Hash]bool{}
	walk(w, tdb, root, "state", storage)
	var roots []common.Hash
	for r := range storage {
		roots = append(roots, r)
	}
	sort.Slice(roots, func(i, j int) bool { return bytes.Compare(roots[i][:], roots[j][:]) < 0 })
	for _, r := range roots {
		walk(w, tdb, r, r.Hex(), nil)
	}
	w.Flush()
	f.Close()
	db.Close()
}

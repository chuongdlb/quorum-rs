// Go oracle for the quorum-ethdb interop tests. It drives the real go-ethereum
// ethdb/leveldb (goleveldb) and rawdb freezer packages.
//
//	oracle write   <dir> <prefix> <n> <valsize> <delevery>   write n entries, print model digest
//	oracle digest  <dir> [compact]                           print "count digest" of the whole db
//	oracle mutate  <dir> <prefix> <n> <valsize> <delevery>   load db, add n entries, delete some, print model digest
//	oracle stats   <dir>                                     print leveldb.stats
//	oracle ftable-write <dir> <name> <nocompress> <maxfile> <n> <seed> [truncate [again]]
//	oracle ftable-read  <dir> <name> <nocompress> <maxfile> <n> <seed>
//	oracle ftable-repair <dir> <name> <nocompress> <maxfile>  open (and repair) a table, print "items digest" or "error: <text>"
//	oracle hold   <dir> <secs>                               open the leveldb at <dir>, print "ready", keep it open for <secs>
//	oracle fhold  <dir> <secs>                               same for a freezer (rawdb.NewDatabaseWithFreezer on <dir>)
//	oracle freezer-write <dir> <n> <seed>                    full 5-table freezer through rawdb
//	oracle freezer-read  <dir> <n> <seed>                    verifies items, prints table sizes
//	oracle freeze-prepare <dir> <n>                          chaindata with n canonical blocks plus side chains
//	oracle inspect        <dir>                              rawdb.InspectDatabase of <dir>/chaindata + <dir>/ancient
//	oracle freeze-run     <dir> <threshold>                  runs the Go freezer migration on <dir>/chaindata, <dir>/ancient
package main

import (
	"fmt"
	"math/big"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"time"

	"oracle/freezertable"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/ethdb"
	"github.com/ethereum/go-ethereum/ethdb/leveldb"
	"github.com/ethereum/go-ethereum/ethdb/memorydb"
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

// blob is the deterministic test item shared with the Rust tests: size, content type
// (compressible / random / zeros) are derived from keccak(kind/i/seed).
func blob(kind string, i, seed int) []byte {
	h := crypto.Keccak256([]byte(fmt.Sprintf("%s/%d/%d", kind, i, seed)))
	if kind == "hashes" {
		return h
	}
	size := 1 + int(h[0])%200 + int(h[1])%3*400
	out := make([]byte, 0, size+32)
	switch h[2] % 3 {
	case 0:
		for len(out) < size {
			out = append(out, h[:8]...)
		}
	case 1:
		cur := h
		for len(out) < size {
			cur = crypto.Keccak256(cur)
			out = append(out, cur...)
		}
	default:
		out = make([]byte, size)
	}
	return out[:size]
}

func mkHeader(parent common.Hash, number uint64, extra string) *types.Header {
	return &types.Header{
		ParentHash: parent,
		Number:     new(big.Int).SetUint64(number),
		Difficulty: big.NewInt(1),
		GasLimit:   8000000,
		Time:       1000 + number,
		Extra:      []byte(extra),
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
	case "bench-write", "bench-read":
		// workloads for the CPU / RSS comparison: no model map, no hashing of results
		db, err := leveldb.New(dir, 512, 512, "", false)
		must(err)
		n := atoi(3)
		if cmd == "bench-write" {
			b := db.NewBatch()
			for i := 0; i < n; i++ {
				must(b.Put([]byte(fmt.Sprintf("k%08d", i)), value("k", i, 100)))
				if b.ValueSize() > 100*1024 {
					must(b.Write())
					b.Reset()
				}
			}
			must(b.Write())
		} else {
			it := db.NewIterator(nil, nil)
			cnt := 0
			for it.Next() {
				got, err := db.Get(it.Key())
				must(err)
				if len(got) != len(it.Value()) {
					must(fmt.Errorf("mismatch"))
				}
				if ok, err := db.Has(append([]byte("absent-"), it.Key()...)); err != nil || ok {
					must(fmt.Errorf("absent key present"))
				}
				cnt++
			}
			it.Release()
			fmt.Println(cnt)
		}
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
	case "ftable-write", "ftable-read":
		name := os.Args[3]
		noComp := os.Args[4] == "1"
		maxFile := uint32(atoi(5))
		n, seed := atoi(6), atoi(7)
		t, err := freezertable.NewCustom(dir, name, maxFile, noComp)
		must(err)
		if cmd == "ftable-write" {
			start := int(t.Items())
			for i := start; i < n; i++ {
				must(t.Append(uint64(i), blob(name, i, seed)))
			}
			if len(os.Args) > 8 && os.Args[8] != "" {
				to := uint64(atoi(8))
				must(t.Truncate(to))
				for i := int(to); i < n; i++ {
					must(t.Append(uint64(i), blob(name, i, seed+1)))
				}
			}
			must(t.Sync())
			fmt.Println(t.Items(), t.HeadBytes())
		} else {
			h := sha3.NewLegacyKeccak256()
			for i := 0; i < n; i++ {
				got, err := t.Retrieve(uint64(i))
				must(err)
				writeKV(h, []byte(fmt.Sprint(i)), got)
			}
			fmt.Printf("%d %x\n", t.Items(), h.Sum(nil))
		}
		must(t.Close())
	case "ftable-repair":
		noComp := os.Args[4] == "1"
		t, err := freezertable.NewCustom(dir, os.Args[3], uint32(atoi(5)), noComp)
		if err != nil {
			fmt.Println("error:", err)
			return
		}
		h := sha3.NewLegacyKeccak256()
		for i := uint64(0); i < t.Items(); i++ {
			got, err := t.Retrieve(i)
			if err != nil {
				fmt.Printf("%d retrieve error: %v\n", t.Items(), err)
				return
			}
			writeKV(h, []byte(fmt.Sprint(i)), got)
		}
		fmt.Printf("%d %x\n", t.Items(), h.Sum(nil))
		must(t.Close())
	case "hold":
		db, err := leveldb.New(dir, 16, 16, "", false)
		if err != nil {
			fmt.Println("error:", err)
			os.Exit(3)
		}
		fmt.Println("ready")
		time.Sleep(time.Duration(atoi(3)) * time.Second)
		must(db.Close())
	case "fhold":
		db, err := rawdb.NewDatabaseWithFreezer(memorydb.New(), dir, "", false)
		if err != nil {
			fmt.Println("error:", err)
			os.Exit(3)
		}
		fmt.Println("ready")
		time.Sleep(time.Duration(atoi(3)) * time.Second)
		must(db.Close())
	case "freezer-write", "freezer-read":
		n, seed := atoi(3), atoi(4)
		readonly := cmd == "freezer-read"
		db, err := rawdb.NewDatabaseWithFreezer(memorydb.New(), dir, "", readonly)
		must(err)
		if !readonly {
			for i := 0; i < n; i++ {
				must(db.AppendAncient(uint64(i), blob("hashes", i, seed), blob("headers", i, seed), blob("bodies", i, seed), blob("receipts", i, seed), blob("diffs", i, seed)))
			}
			must(db.Sync())
		}
		h := sha3.NewLegacyKeccak256()
		for _, kind := range []string{"hashes", "headers", "bodies", "receipts", "diffs"} {
			for i := 0; i < n; i++ {
				got, err := db.Ancient(kind, uint64(i))
				must(err)
				if string(got) != string(blob(kind, i, seed)) {
					must(fmt.Errorf("%s item %d differs", kind, i))
				}
				writeKV(h, []byte(kind), got)
			}
		}
		frozen, err := db.Ancients()
		must(err)
		fmt.Printf("%d %x", frozen, h.Sum(nil))
		for _, kind := range []string{"hashes", "headers", "bodies", "receipts", "diffs"} {
			size, err := db.AncientSize(kind)
			must(err)
			fmt.Printf(" %s=%d", kind, size)
		}
		fmt.Println()
		must(db.Close())
	case "freeze-prepare":
		n := atoi(3)
		db, err := rawdb.NewLevelDBDatabase(filepath.Join(dir, "chaindata"), 16, 16, "", false)
		must(err)
		var canon []common.Hash
		write := func(h *types.Header) common.Hash {
			b := types.NewBlockWithHeader(h)
			rawdb.WriteBlock(db, b)
			rawdb.WriteReceipts(db, b.Hash(), h.Number.Uint64(), nil)
			rawdb.WriteTd(db, b.Hash(), h.Number.Uint64(), new(big.Int).SetUint64(h.Number.Uint64()+1))
			return b.Hash()
		}
		for i := 0; i < n; i++ {
			var parent common.Hash
			if i > 0 {
				parent = canon[i-1]
			}
			hash := write(mkHeader(parent, uint64(i), "canon"))
			rawdb.WriteCanonicalHash(db, hash, uint64(i))
			canon = append(canon, hash)
			// side chains: a 1 block fork every 7th block, a 3 block deep fork every 11th
			if i > 0 && i%7 == 0 {
				write(mkHeader(canon[i-1], uint64(i), "side-a"))
			}
			if i > 2 && i%11 == 0 {
				p := write(mkHeader(canon[i-1], uint64(i), "side-b"))
				for d := 1; d <= 3; d++ {
					p = write(mkHeader(p, uint64(i+d), "side-b"))
				}
			}
		}
		rawdb.WriteHeadBlockHash(db, canon[n-1])
		rawdb.WriteHeadHeaderHash(db, canon[n-1])
		rawdb.WriteHeadFastBlockHash(db, canon[n-1])
		must(db.Close())
	case "inspect":
		db, err := rawdb.NewLevelDBDatabaseWithFreezer(filepath.Join(dir, "chaindata"), 16, 16, filepath.Join(dir, "ancient"), "", true)
		must(err)
		must(rawdb.InspectDatabase(db, nil, nil))
		must(db.Close())
	case "freeze-run":
		threshold := uint64(atoi(3))
		db, err := rawdb.NewLevelDBDatabaseWithFreezer(filepath.Join(dir, "chaindata"), 16, 16, filepath.Join(dir, "ancient"), "", false)
		must(err)
		must(db.(interface{ Freeze(uint64) error }).Freeze(threshold))
		must(db.Close())
	default:
		fmt.Fprintln(os.Stderr, "unknown command", cmd)
		os.Exit(2)
	}
}

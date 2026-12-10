// Command oracle executes a script of trie operations against the Go trie package (GoQuorum
// 24.4.1 / go-ethereum 1.10.3) and prints one result line per operation. The Rust differential
// test replays the same script against quorum-trie and compares the output byte for byte.
//
// Script grammar: one operation per line, arguments separated by single spaces, byte strings
// are hex encoded, "-" is the empty byte string.
package main

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"os"
	"sort"
	"strconv"
	"strings"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/ethdb"
	"github.com/ethereum/go-ethereum/ethdb/memorydb"
	"github.com/ethereum/go-ethereum/trie"
	"golang.org/x/crypto/sha3"
)

// kvTrie is the common surface of trie.Trie and trie.SecureTrie.
type kvTrie interface {
	TryGet(key []byte) ([]byte, error)
	TryGetNode(path []byte) ([]byte, int, error)
	TryUpdate(key, value []byte) error
	TryDelete(key []byte) error
	Hash() common.Hash
	Commit(onleaf trie.LeafCallback) (common.Hash, error)
	NodeIterator(start []byte) trie.NodeIterator
	Prove(key []byte, fromLevel uint, proofDb ethdb.KeyValueWriter) error
}

type env struct {
	secure bool
	disk   *memorydb.Database
	db     *trie.Database
	tr     kvTrie
	last   common.Hash   // last committed root
	snaps  []common.Hash // roots saved by "snap"
	t2     *trie.Trie    // second, independent trie in the same database (storage trie stand-in)
	last2  common.Hash
}

func hx(b []byte) string {
	if len(b) == 0 {
		return "-"
	}
	return hex.EncodeToString(b)
}

func unhx(s string) []byte {
	if s == "-" {
		return []byte{}
	}
	b, err := hex.DecodeString(s)
	if err != nil {
		panic(err)
	}
	return b
}

// digest hashes length-prefixed parts.
type digest struct{ h interface {
	Write([]byte) (int, error)
	Sum([]byte) []byte
} }

func newDigest() *digest { return &digest{sha3.NewLegacyKeccak256()} }
func (d *digest) add(parts ...[]byte) {
	for _, p := range parts {
		var l [4]byte
		binary.BigEndian.PutUint32(l[:], uint32(len(p)))
		d.h.Write(l[:])
		d.h.Write(p)
	}
}
func (d *digest) sum() string { return hex.EncodeToString(d.h.Sum(nil)) }

func diskDigest(db ethdb.Iteratee) string {
	d := newDigest()
	it := db.NewIterator(nil, nil)
	n := 0
	for it.Next() {
		d.add(it.Key(), it.Value())
		n++
	}
	it.Release()
	return fmt.Sprintf("%d:%s", n, d.sum())
}

type sponge struct{ d *digest }

func (s *sponge) Put(key, value []byte) error { s.d.add(key, value); return nil }
func (s *sponge) Delete(key []byte) error     { panic("delete") }

func (e *env) open(root common.Hash) {
	var err error
	if e.secure {
		e.tr, err = trie.NewSecure(root, e.db)
	} else {
		e.tr, err = trie.New(root, e.db)
	}
	if err != nil {
		panic(err)
	}
}

func errStr(err error) string {
	if err == nil {
		return "ok"
	}
	return "err=" + err.Error()
}

type leaf struct{ k, v []byte }

// leaves returns all key/value pairs of the current trie in iteration order.
func (e *env) leaves() []leaf {
	var out []leaf
	it := trie.NewIterator(e.tr.NodeIterator(nil))
	for it.Next() {
		out = append(out, leaf{common.CopyBytes(it.Key), common.CopyBytes(it.Value)})
	}
	return out
}

func increse(key []byte) []byte {
	key = common.CopyBytes(key)
	for i := len(key) - 1; i >= 0; i-- {
		key[i]++
		if key[i] != 0x0 {
			break
		}
	}
	return key
}

func decrese(key []byte) []byte {
	key = common.CopyBytes(key)
	for i := len(key) - 1; i >= 0; i-- {
		key[i]--
		if key[i] != 0xff {
			break
		}
	}
	return key
}

func main() {
	var e *env
	sc := bufio.NewScanner(os.Stdin)
	sc.Buffer(make([]byte, 1<<20), 1<<26)
	out := bufio.NewWriter(os.Stdout)
	defer out.Flush()
	for sc.Scan() {
		f := strings.Fields(sc.Text())
		if len(f) == 0 {
			continue
		}
		res := run(&e, f)
		fmt.Fprintln(out, res)
	}
}

func run(pe **env, f []string) (res string) {
	defer func() {
		if r := recover(); r != nil {
			_ = r
			res = "panic"
		}
	}()
	op := f[0]
	if op == "new" {
		// new <trie|secure> <cacheMB> <preimages 0|1>
		cache, _ := strconv.Atoi(f[2])
		e := &env{secure: f[1] == "secure", disk: memorydb.New()}
		e.db = trie.NewDatabaseWithConfig(e.disk, &trie.Config{Cache: cache, Preimages: f[3] == "1"})
		e.open(common.Hash{})
		*pe = e
		return "ok"
	}
	e := *pe
	switch op {
	case "update":
		return errStr(e.tr.TryUpdate(unhx(f[1]), unhx(f[2])))
	case "delete":
		return errStr(e.tr.TryDelete(unhx(f[1])))
	case "get":
		v, err := e.tr.TryGet(unhx(f[1]))
		if err != nil {
			return errStr(err)
		}
		if v == nil {
			return "nil"
		}
		return hx(v)
	case "hash":
		return e.tr.Hash().Hex()
	case "commit":
		h, err := e.tr.Commit(nil)
		if err != nil {
			return errStr(err)
		}
		e.last = h
		return h.Hex()
	case "commitcb":
		d := newDigest()
		n := 0
		h, err := e.tr.Commit(func(paths [][]byte, hexpath []byte, l []byte, parent common.Hash) error {
			d.add(l, parent[:])
			for _, p := range paths {
				d.add(p)
			}
			d.add(hexpath)
			n++
			return nil
		})
		if err != nil {
			return errStr(err)
		}
		e.last = h
		return fmt.Sprintf("%s %d %s", h.Hex(), n, d.sum())
	case "reset":
		h, err := e.tr.Commit(nil)
		if err != nil {
			return errStr(err)
		}
		e.last = h
		e.open(h)
		return h.Hex()
	case "dbcommit":
		if err := e.db.Commit(e.last, false, nil); err != nil {
			return errStr(err)
		}
		a, b := e.db.Size()
		return fmt.Sprintf("%s nodes=%d size=%.0f/%.0f", diskDigest(e.disk), len(e.db.Nodes()), a, b)
	case "dbcommitcb":
		d := newDigest()
		err := e.db.Commit(e.last, false, func(h common.Hash) { d.add(h[:]) })
		if err != nil {
			return errStr(err)
		}
		a, b := e.db.Size()
		return fmt.Sprintf("%s cb=%s nodes=%d size=%.0f/%.0f", diskDigest(e.disk), d.sum(), len(e.db.Nodes()), a, b)
	case "cap":
		lim, _ := strconv.ParseFloat(f[1], 64)
		if err := e.db.Cap(common.StorageSize(lim)); err != nil {
			return errStr(err)
		}
		a, b := e.db.Size()
		return fmt.Sprintf("%s nodes=%d size=%.0f/%.0f", diskDigest(e.disk), len(e.db.Nodes()), a, b)
	case "t2update":
		if e.t2 == nil {
			e.t2, _ = trie.New(common.Hash{}, e.db)
		}
		return errStr(e.t2.TryUpdate(unhx(f[1]), unhx(f[2])))
	case "t2commit":
		h, err := e.t2.Commit(nil)
		if err != nil {
			return errStr(err)
		}
		e.last2 = h
		return h.Hex()
	case "xref":
		// external reference from the account-like trie root to the second trie root
		e.db.Reference(e.last2, e.last)
		a, b := e.db.Size()
		return fmt.Sprintf("nodes=%d size=%.0f/%.0f", len(e.db.Nodes()), a, b)
	case "ref":
		e.db.Reference(e.last, common.Hash{})
		a, b := e.db.Size()
		return fmt.Sprintf("nodes=%d size=%.0f/%.0f", len(e.db.Nodes()), a, b)
	case "deref":
		e.db.Dereference(e.last)
		a, b := e.db.Size()
		return fmt.Sprintf("nodes=%d size=%.0f/%.0f", len(e.db.Nodes()), a, b)
	case "nodes":
		hs := e.db.Nodes()
		sort.Slice(hs, func(i, j int) bool { return bytes.Compare(hs[i][:], hs[j][:]) < 0 })
		d := newDigest()
		for _, h := range hs {
			d.add(h[:])
		}
		return fmt.Sprintf("%d %s", len(hs), d.sum())
	case "dbnode":
		h := common.BytesToHash(unhx(f[1]))
		b, err := e.db.Node(h)
		if err != nil {
			return errStr(err)
		}
		return hx(b)
	case "iter":
		d := newDigest()
		n := 0
		it := trie.NewIterator(e.tr.NodeIterator(unhx(f[1])))
		for it.Next() {
			d.add(it.Key, it.Value)
			n++
		}
		return fmt.Sprintf("%d %s %v", n, d.sum(), it.Err)
	case "nodeiter":
		d := newDigest()
		n := 0
		it := e.tr.NodeIterator(unhx(f[1]))
		for i := 0; it.Next(i%3 != 0); i++ {
			d.add(it.Path(), it.Hash().Bytes(), it.Parent().Bytes())
			if it.Leaf() {
				d.add(it.LeafKey(), it.LeafBlob())
				for _, p := range it.LeafProof() {
					d.add(p)
				}
			}
			n++
		}
		return fmt.Sprintf("%d %s %v", n, d.sum(), it.Error())
	case "getnode":
		b, n, err := e.tr.TryGetNode(unhx(f[1]))
		if err != nil {
			return fmt.Sprintf("err=%v n=%d", err, n)
		}
		return fmt.Sprintf("%s n=%d", hx(b), n)
	case "getkey":
		st := e.tr.(*trie.SecureTrie)
		k := st.GetKey(crypto.Keccak256(unhx(f[1])))
		if k == nil {
			return "nil"
		}
		return hx(k)
	case "prove":
		proof := memorydb.New()
		key := unhx(f[1])
		if err := e.tr.Prove(key, 0, proof); err != nil {
			return errStr(err)
		}
		// VerifyProof keys are the hashed ones for secure tries.
		vkey := key
		if e.secure {
			vkey = crypto.Keccak256(key)
		}
		val, err := trie.VerifyProof(e.tr.Hash(), vkey, proof)
		vs := hx(val)
		if val == nil {
			vs = "nil"
		}
		return fmt.Sprintf("%s v=%s %s", diskDigest(proof), vs, errStr(err))
	case "rangeproof":
		// rangeproof <start> <end> <mode>; plain tries only
		ls := e.leaves()
		if len(ls) == 0 {
			return "empty"
		}
		s, _ := strconv.Atoi(f[1])
		en, _ := strconv.Atoi(f[2])
		s %= len(ls)
		en = s + 1 + en%(len(ls)-s)
		mode := f[3]
		var keys, vals [][]byte
		for _, l := range ls[s:en] {
			keys = append(keys, l.k)
			vals = append(vals, l.v)
		}
		proof := memorydb.New()
		first, last := keys[0], keys[len(keys)-1]
		switch mode {
		case "nonex":
			first, last = decrese(first), increse(last)
		case "fullnil":
			keys, vals = nil, nil
			for _, l := range ls {
				keys = append(keys, l.k)
				vals = append(vals, l.v)
			}
			first, last = keys[0], keys[len(keys)-1]
		}
		var pdb ethdb.KeyValueReader = proof
		if mode == "fullnil" {
			pdb = nil
		} else {
			e.tr.Prove(first, 0, proof)
			e.tr.Prove(last, 0, proof)
		}
		switch mode {
		case "badval":
			vals[len(vals)/2] = append([]byte{0xee}, vals[len(vals)/2]...)
		case "badkey":
			keys[len(keys)/2] = append(common.CopyBytes(keys[len(keys)/2]), 0x01)
		case "gap":
			if len(keys) > 2 {
				m := len(keys) / 2
				keys = append(keys[:m:m], keys[m+1:]...)
				vals = append(vals[:m:m], vals[m+1:]...)
			}
		case "nilval":
			vals[len(vals)/2] = nil
		}
		more, err := trie.VerifyRangeProof(e.tr.Hash(), first, last, keys, vals, pdb)
		if err != nil {
			return "err=" + err.Error()
		}
		return fmt.Sprintf("more=%v", more)
	case "stack":
		// Builds a stack trie of the current leaves (32 byte keys only).
		ls := e.leaves()
		sp := &sponge{newDigest()}
		st := trie.NewStackTrie(sp)
		half := len(ls) / 2
		for i, l := range ls {
			if i == half {
				blob, err := st.MarshalBinary()
				if err != nil {
					return errStr(err)
				}
				d := newDigest()
				d.add(blob)
				ns, err := trie.NewFromBinary(blob, sp)
				if err != nil {
					return errStr(err)
				}
				st = ns
				_ = d
			}
			if err := st.TryUpdate(l.k, l.v); err != nil {
				return errStr(err)
			}
		}
		root, err := st.Commit()
		if err != nil {
			return errStr(err)
		}
		return fmt.Sprintf("%s %s", root.Hex(), sp.d.sum())
	case "stackser":
		// MarshalBinary digests after each insert.
		ls := e.leaves()
		st := trie.NewStackTrie(nil)
		d := newDigest()
		for _, l := range ls {
			st.TryUpdate(l.k, l.v)
			blob, err := st.MarshalBinary()
			if err != nil {
				return errStr(err)
			}
			d.add(blob)
		}
		return fmt.Sprintf("%s %s", st.Hash().Hex(), d.sum())
	case "snap":
		e.snaps = append(e.snaps, e.last)
		return fmt.Sprintf("snap%d", len(e.snaps)-1)
	case "diff", "union":
		i, _ := strconv.Atoi(f[1])
		j, _ := strconv.Atoi(f[2])
		ta, err := trie.New(e.snaps[i], e.db)
		if err != nil {
			return errStr(err)
		}
		tb, err := trie.New(e.snaps[j], e.db)
		if err != nil {
			return errStr(err)
		}
		var it trie.NodeIterator
		if op == "diff" {
			it, _ = trie.NewDifferenceIterator(ta.NodeIterator(nil), tb.NodeIterator(nil))
		} else {
			it, _ = trie.NewUnionIterator([]trie.NodeIterator{ta.NodeIterator(nil), tb.NodeIterator(nil)})
		}
		d := newDigest()
		n := 0
		li := trie.NewIterator(it)
		for li.Next() {
			d.add(li.Key, li.Value)
			n++
		}
		return fmt.Sprintf("%d %s", n, d.sum())
	case "sync":
		// sync <count> <bypath 0|1>: full sync of the last committed root from e.db into a fresh
		// database, returning the digest of the request order and of the destination database.
		count, _ := strconv.Atoi(f[1])
		bypath := f[2] == "1"
		dst := memorydb.New()
		sched := trie.NewSync(e.last, dst, nil, nil)
		d := newDigest()
		rounds := 0
		for sched.Pending() > 0 {
			nodes, paths, codes := sched.Missing(count)
			var results []trie.SyncResult
			for i, h := range nodes {
				d.add(h[:])
				for _, p := range paths[i] {
					d.add(p)
				}
				var data []byte
				var err error
				if bypath {
					data, _, err = e.tr.(interface {
						TryGetNode([]byte) ([]byte, int, error)
					}).TryGetNode(paths[i][0])
				} else {
					data, err = e.db.Node(h)
				}
				if err != nil {
					return errStr(err)
				}
				results = append(results, trie.SyncResult{Hash: h, Data: data})
			}
			for _, h := range codes {
				d.add(h[:])
				data, err := e.db.Node(h)
				if err != nil {
					return errStr(err)
				}
				results = append(results, trie.SyncResult{Hash: h, Data: data})
			}
			for _, r := range results {
				if err := sched.Process(r); err != nil {
					return errStr(err)
				}
			}
			b := dst.NewBatch()
			if err := sched.Commit(b); err != nil {
				return errStr(err)
			}
			b.Write()
			rounds++
		}
		return fmt.Sprintf("%d %s %s", rounds, d.sum(), diskDigest(dst))
	}
	panic("unknown op " + op)
}

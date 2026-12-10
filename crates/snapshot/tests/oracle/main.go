// Command snaporacle drives the Go snapshot, pruner bloom and holiman bloomfilter code of the
// GoQuorum source tree for the Rust port's differential and on-disk interop tests.
//
//	snaporacle bloom-write <file> <m> <k> <u64 csv> <probe u64 csv>   write a gzip bloom file; print "m k n bits"
//	snaporacle bloom-read  <file> <probe u64 csv>                     read a gzip bloom file; print "m k n bits"
//	snaporacle bloom-bin   <file> <probe u64 csv>                     read a gzip bloom file; print the hex of its binary form
//	snaporacle state-write <file> <size-mb> <key hex csv>             write a statebloom file the pruner way
//	snaporacle state-read  <file> <key hex csv>                       read it with pruner.NewStateBloomFromDisk; print bits
//	snaporacle build  <dir> <seed> <accounts> <layers> <capto>        make a state + snapshot (journalled) in a leveldb dir; print a manifest
//	snaporacle verify <dir> <head hex> <roots csv>                    load the journalled snapshot of <dir>; print a manifest
//	snaporacle stack  <script>                                        run a layer-stack script on a memory db; print a trace
package main

import (
	"bufio"
	"bytes"
	"compress/gzip"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"io/ioutil"
	"math/big"
	"os"
	"strconv"
	"strings"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/state/pruner"
	"github.com/ethereum/go-ethereum/core/state/snapshot"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/ethdb"
	"github.com/ethereum/go-ethereum/ethdb/leveldb"
	"github.com/ethereum/go-ethereum/ethdb/memorydb"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/ethereum/go-ethereum/trie"
	bloomfilter "github.com/holiman/bloomfilter/v2"
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}

// u64Hasher is a bloomfilter hasher returning a fixed 64 bit value.
type u64Hasher uint64

func (f u64Hasher) Write(p []byte) (n int, err error) { panic("not implemented") }
func (f u64Hasher) Sum(b []byte) []byte               { panic("not implemented") }
func (f u64Hasher) Reset()                            { panic("not implemented") }
func (f u64Hasher) BlockSize() int                    { panic("not implemented") }
func (f u64Hasher) Size() int                         { return 8 }
func (f u64Hasher) Sum64() uint64                     { return uint64(f) }

// stateBloomHasher is the pruner's hasher (unexported there).
type stateBloomHasher []byte

func (f stateBloomHasher) Write(p []byte) (n int, err error) { panic("not implemented") }
func (f stateBloomHasher) Sum(b []byte) []byte               { panic("not implemented") }
func (f stateBloomHasher) Reset()                            { panic("not implemented") }
func (f stateBloomHasher) BlockSize() int                    { return 0 }
func (f stateBloomHasher) Size() int                         { return 8 }
func (f stateBloomHasher) Sum64() uint64                     { return binary.BigEndian.Uint64(f) }

func parseU64s(csv string) []uint64 {
	var out []uint64
	if csv == "" || csv == "-" {
		return out
	}
	for _, s := range strings.Split(csv, ",") {
		v, err := strconv.ParseUint(s, 10, 64)
		must(err)
		out = append(out, v)
	}
	return out
}

func bits(f *bloomfilter.Filter, probes []uint64) string {
	var sb strings.Builder
	for _, p := range probes {
		if f.Contains(u64Hasher(p)) {
			sb.WriteByte('1')
		} else {
			sb.WriteByte('0')
		}
	}
	return sb.String()
}

func hexs(s string) []byte {
	b, err := hex.DecodeString(s)
	must(err)
	return b
}

// hexOrNil decodes hex, mapping the empty string to a nil slice: the state database signals a
// deleted slot with nil, which the snapshot layers treat differently from an empty slice.
func hexOrNil(s string) []byte {
	if s == "" {
		return nil
	}
	return hexs(s)
}

func hexList(csv string) [][]byte {
	var out [][]byte
	if csv == "" || csv == "-" {
		return out
	}
	for _, s := range strings.Split(csv, ",") {
		out = append(out, hexs(s))
	}
	return out
}

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: snaporacle <command> ...")
		os.Exit(2)
	}
	a := os.Args[2:]
	switch os.Args[1] {
	case "bloom-write":
		m, _ := strconv.ParseUint(a[1], 10, 64)
		k, _ := strconv.ParseUint(a[2], 10, 64)
		f, err := bloomfilter.New(m, k)
		must(err)
		for _, v := range parseU64s(a[3]) {
			f.Add(u64Hasher(v))
		}
		_, err = f.WriteFile(a[0])
		must(err)
		fmt.Println(f.M(), f.K(), f.N(), bits(f, parseU64s(a[4])))
	case "bloom-read":
		f, _, err := bloomfilter.ReadFile(a[0])
		must(err)
		fmt.Println(f.M(), f.K(), f.N(), bits(f, parseU64s(a[1])))
	case "bloom-bin":
		// The gzip file holds the binary form: print it
		fh, err := os.Open(a[0])
		must(err)
		zr, err := gzip.NewReader(fh)
		must(err)
		raw, err := ioutil.ReadAll(zr)
		must(err)
		fmt.Println(hex.EncodeToString(raw))
	case "state-write":
		size, _ := strconv.ParseUint(a[1], 10, 64)
		f, err := bloomfilter.New(size*1024*1024*8, 4)
		must(err)
		for _, k := range hexList(a[2]) {
			f.Add(stateBloomHasher(k))
		}
		_, err = f.WriteFile(a[0])
		must(err)
		fmt.Println(f.M(), f.K(), f.N())
	case "state-read":
		sb, err := pruner.NewStateBloomFromDisk(a[0])
		must(err)
		var out strings.Builder
		for _, k := range hexList(a[1]) {
			ok, err := sb.Contain(k)
			must(err)
			if ok {
				out.WriteByte('1')
			} else {
				out.WriteByte('0')
			}
		}
		fmt.Println(out.String())
	case "build":
		build(a)
	case "verify":
		verify(a)
	case "stack":
		stack(a)
	default:
		fmt.Fprintln(os.Stderr, "unknown command")
		os.Exit(2)
	}
}

// ---------------------------------------------------------------------------------------------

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

var emptyRoot = common.HexToHash("56e81f171bcc55a6ff8345e692c0f86e5b48e01b996cadc001622fb5e363b421")
var emptyCode = crypto.Keccak256(nil)

// manifest prints, for every root that is a known layer, its account / slot counts and a digest
// over everything an iteration of the layer yields.
func manifest(snaps *snapshot.Tree, roots []common.Hash) {
	for _, root := range roots {
		if snaps.Snapshot(root) == nil {
			fmt.Printf("layer %x none\n", root)
			continue
		}
		accounts, slots, digest, err := digestLayer(snaps, root)
		if err != nil {
			fmt.Printf("layer %x error %v\n", root, err)
			continue
		}
		fmt.Printf("layer %x accounts=%d slots=%d digest=%s\n", root, accounts, slots, digest)
	}
}

func digestLayer(snaps *snapshot.Tree, root common.Hash) (int, int, string, error) {
	h := sha256.New()
	dump := os.Getenv("SNAP_DUMP") != ""
	put := func(k common.Hash, v []byte) {
		if dump {
			fmt.Fprintf(os.Stderr, "  %x %x\n", k, v)
		}
		h.Write(k[:])
		var l [4]byte
		binary.BigEndian.PutUint32(l[:], uint32(len(v)))
		h.Write(l[:])
		h.Write(v)
	}
	accounts, slots := 0, 0
	it, err := snaps.AccountIterator(root, common.Hash{})
	if err != nil {
		return 0, 0, "", err
	}
	defer it.Release()
	for it.Next() {
		hash := it.Hash()
		put(hash, it.Account())
		accounts++
		sit, err := snaps.StorageIterator(root, hash, common.Hash{})
		if err != nil {
			return 0, 0, "", err
		}
		for sit.Next() {
			put(sit.Hash(), sit.Slot())
			slots++
		}
		if err := sit.Error(); err != nil {
			sit.Release()
			return 0, 0, "", err
		}
		sit.Release()
	}
	if err := it.Error(); err != nil {
		return 0, 0, "", err
	}
	return accounts, slots, hex.EncodeToString(h.Sum(nil)), nil
}

func parseRoots(csv string) []common.Hash {
	var out []common.Hash
	for _, s := range strings.Split(csv, ",") {
		if s != "" {
			out = append(out, common.BytesToHash(hexs(s)))
		}
	}
	return out
}

func openLdb(dir string) ethdb.Database {
	ldb, err := leveldb.New(dir, 16, 16, "", false)
	must(err)
	return rawdb.NewDatabase(ldb)
}

func randHash(s *uint64) common.Hash { return common.BytesToHash(bytesOf(s, 32)) }

func slim(s *uint64) []byte {
	root := emptyRoot
	if splitmix(s)%3 == 0 {
		root = randHash(s)
	}
	bal := new(big.Int).SetUint64(splitmix(s) >> 20)
	return snapshot.SlimAccountRLP(splitmix(s)>>40, bal, root, nil)
}

func build(a []string) {
	dir := a[0]
	seed, _ := strconv.ParseUint(a[1], 10, 64)
	naccts, _ := strconv.Atoi(a[2])
	nlayers, _ := strconv.Atoi(a[3])
	capto, _ := strconv.Atoi(a[4])

	db := openLdb(dir)
	triedb := trie.NewDatabase(db)
	s := seed*0x1234567 + 1

	// The base state: accounts, a third of them with a few storage slots
	accTrie, err := trie.NewSecure(common.Hash{}, triedb)
	must(err)
	var known []common.Hash
	for i := 0; i < naccts; i++ {
		key := bytesOf(&s, 32)
		root := emptyRoot
		if splitmix(&s)%3 == 0 {
			st, err := trie.NewSecure(common.Hash{}, triedb)
			must(err)
			for j := 0; j < 1+int(splitmix(&s)%6); j++ {
				st.Update(bytesOf(&s, 32), bytesOf(&s, 1+int(splitmix(&s)%32)))
			}
			root, err = st.Commit(nil)
			must(err)
		}
		acc := snapshot.Account{Nonce: splitmix(&s) >> 40, Balance: new(big.Int).SetUint64(splitmix(&s) >> 20), Root: root[:], CodeHash: emptyCode}
		val, err := rlp.EncodeToBytes(acc)
		must(err)
		accTrie.Update(key, val)
		known = append(known, crypto.Keccak256Hash(key))
	}
	base, err := accTrie.Commit(nil)
	must(err)
	must(triedb.Commit(base, false, nil))

	snaps, err := snapshot.New(db, triedb, 16, base, false, true, false)
	must(err)

	// Stack some diff layers on top
	roots := []common.Hash{base}
	parent := base
	for l := 0; l < nlayers; l++ {
		root := randHash(&s)
		destructs := map[common.Hash]struct{}{}
		accounts := map[common.Hash][]byte{}
		storage := map[common.Hash]map[common.Hash][]byte{}
		for i := 0; i < 1+int(splitmix(&s)%6); i++ {
			target := known[int(splitmix(&s)%uint64(len(known)))]
			switch splitmix(&s) % 4 {
			case 0:
				destructs[target] = struct{}{}
				if splitmix(&s)%2 == 0 {
					accounts[target] = slim(&s) // recreated in the same layer
				}
			case 1:
				accounts[target] = slim(&s)
				st := map[common.Hash][]byte{}
				for j := 0; j < 1+int(splitmix(&s)%4); j++ {
					var v []byte
					if splitmix(&s)%4 != 0 {
						v = bytesOf(&s, 1+int(splitmix(&s)%32))
					}
					st[randHash(&s)] = v
				}
				storage[target] = st
			default:
				nh := randHash(&s)
				accounts[nh] = slim(&s)
				known = append(known, nh)
			}
		}
		must(snaps.Update(root, parent, destructs, accounts, storage))
		roots = append(roots, root)
		parent = root
	}
	if nlayers > 0 {
		must(snaps.Cap(parent, capto))
	}
	if _, err := snaps.Journal(parent); err != nil {
		must(err)
	}
	fmt.Printf("head %x\n", parent)
	var rs []string
	for _, r := range roots {
		rs = append(rs, hex.EncodeToString(r[:]))
	}
	fmt.Printf("roots %s\n", strings.Join(rs, ","))
	manifest(snaps, roots)
	must(db.Close())
}

func verify(a []string) {
	db := openLdb(a[0])
	triedb := trie.NewDatabase(db)
	head := common.BytesToHash(hexs(a[1]))
	// Optional fourth argument "rebuild": regenerate the snapshot when it cannot be loaded, as
	// core.NewBlockChain does.
	// "recover" additionally sets the recovery flag (the chain was rewound below the snapshot).
	rebuild := len(a) > 3 && (a[3] == "rebuild" || a[3] == "recover")
	recover := len(a) > 3 && a[3] == "recover"
	snaps, err := snapshot.New(db, triedb, 16, head, false, rebuild, recover)
	must(err)
	manifest(snaps, parseRoots(a[2]))
	must(db.Close())
}

func kvList(csv string) [][2][]byte {
	var out [][2][]byte
	if csv == "" || csv == "-" {
		return out
	}
	for _, e := range strings.Split(csv, ",") {
		parts := strings.SplitN(e, "=", 2)
		out = append(out, [2][]byte{[]byte(parts[0]), hexOrNil(parts[1])})
	}
	return out
}

func stack(a []string) {
	f, err := os.Open(a[0])
	must(err)
	defer f.Close()

	db := memorydb.New()
	triedb := trie.NewDatabase(db)
	snaps, err := snapshot.New(db, triedb, 1, emptyRoot, false, true, false)
	must(err)

	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 1<<20), 1<<26)
	for sc.Scan() {
		fields := strings.Fields(sc.Text())
		if len(fields) == 0 {
			continue
		}
		switch fields[0] {
		case "u": // u <root> <parent> <destructs> <accounts hash=rlp> <storage acct:slot=val>
			destructs := map[common.Hash]struct{}{}
			for _, h := range hexList(fields[3]) {
				destructs[common.BytesToHash(h)] = struct{}{}
			}
			accounts := map[common.Hash][]byte{}
			for _, kv := range kvList(fields[4]) {
				accounts[common.BytesToHash(hexs(string(kv[0])))] = kv[1]
			}
			storage := map[common.Hash]map[common.Hash][]byte{}
			if fields[5] != "-" {
				for _, e := range strings.Split(fields[5], ",") {
					ak := strings.SplitN(e, ":", 2)
					sv := strings.SplitN(ak[1], "=", 2)
					ah := common.BytesToHash(hexs(ak[0]))
					if storage[ah] == nil {
						storage[ah] = map[common.Hash][]byte{}
					}
					storage[ah][common.BytesToHash(hexs(sv[0]))] = hexOrNil(sv[1])
				}
			}
			err := snaps.Update(common.BytesToHash(hexs(fields[1])), common.BytesToHash(hexs(fields[2])), destructs, accounts, storage)
			fmt.Println("u", status(err))
		case "c": // c <root> <layers>
			n, _ := strconv.Atoi(fields[2])
			fmt.Println("c", status(snaps.Cap(common.BytesToHash(hexs(fields[1])), n)))
		case "r": // r <root>: journal then reload from the database
			root := common.BytesToHash(hexs(fields[1]))
			_, err := snaps.Journal(root)
			if err != nil {
				fmt.Println("r", status(err))
				break
			}
			ns, err := snapshot.New(db, triedb, 1, root, false, false, false)
			if err != nil {
				fmt.Println("r", status(err))
				break
			}
			snaps = ns
			fmt.Println("r ok")
		case "d": // d <roots csv>
			manifest(snaps, parseRoots(fields[1]))
		}
	}
	must(sc.Err())
	_ = bytes.MinRead
}

func status(err error) string {
	if err != nil {
		return "err"
	}
	return "ok"
}

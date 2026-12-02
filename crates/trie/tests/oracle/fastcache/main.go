// Command fastcache exercises github.com/VictoriaMetrics/fastcache (the Go clean trie node
// cache) for the Rust port's differential and journal-format tests.
//
//	fastcache xxh <hex>                          xxhash64 of the bytes
//	fastcache fill <seed> <n> <maxbytes> [dir <conc>]   build a cache with the deterministic
//	                                             workload, print its digest, optionally save it
//	fastcache read <seed> <n> <maxbytes> <dir>   load a saved cache (maxbytes 0 = LoadFromFile)
//	                                             and print the digest of the workload keys
package main

import (
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"os"
	"strconv"

	"github.com/VictoriaMetrics/fastcache"
	"github.com/cespare/xxhash/v2"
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

// item i of the workload: key and value derived from (seed, i).
func item(seed, i uint64) (key, val []byte) {
	st := seed*1000003 + i
	x := splitmix(&st)
	klen := 32
	if x%4 == 0 {
		klen = 1 + int((x>>8)%40)
	}
	vlen := int((x >> 20) % 300)
	switch (x >> 40) % 50 {
	case 0:
		vlen = 0
	case 1:
		vlen = 5000
	}
	ks := seed*7919 + i
	return bytesOf(&ks, klen), bytesOf(&st, vlen)
}

func fill(seed, n uint64, maxBytes int) *fastcache.Cache {
	c := fastcache.New(maxBytes)
	for i := uint64(0); i < n; i++ {
		k, v := item(seed, i)
		c.Set(k, v)
		if i%7 == 6 && i >= 3 {
			dk, _ := item(seed, i-3)
			c.Del(dk)
		}
	}
	return c
}

func digest(c *fastcache.Cache, seed, n uint64) string {
	h := sha3.NewLegacyKeccak256()
	for i := uint64(0); i < n; i++ {
		k, _ := item(seed, i)
		v, ok := c.HasGet(nil, k)
		var hdr [5]byte
		if ok {
			hdr[0] = 1
		}
		binary.BigEndian.PutUint32(hdr[1:], uint32(len(v)))
		h.Write(hdr[:])
		h.Write(v)
		if ok != c.Has(k) {
			panic("Has/HasGet mismatch")
		}
	}
	return hex.EncodeToString(h.Sum(nil))
}

func must(s string) uint64 {
	v, err := strconv.ParseUint(s, 10, 64)
	if err != nil {
		panic(err)
	}
	return v
}

func main() {
	switch os.Args[1] {
	case "xxh":
		b, _ := hex.DecodeString(os.Args[2])
		fmt.Printf("%016x\n", xxhash.Sum64(b))
	case "fill":
		seed, n, mb := must(os.Args[2]), must(os.Args[3]), int(must(os.Args[4]))
		c := fill(seed, n, mb)
		fmt.Println(digest(c, seed, n))
		if len(os.Args) > 5 {
			if err := c.SaveToFileConcurrent(os.Args[5], int(must(os.Args[6]))); err != nil {
				fmt.Println("save error:", err)
				os.Exit(1)
			}
		}
	case "read":
		seed, n, mb := must(os.Args[2]), must(os.Args[3]), int(must(os.Args[4]))
		var c *fastcache.Cache
		var err error
		if mb == 0 {
			c, err = fastcache.LoadFromFile(os.Args[5])
		} else {
			c, err = fastcache.LoadFromFile(os.Args[5])
			if err == nil {
				// mimic the maxBytes check through the public OrNew path
				c = fastcache.LoadFromFileOrNew(os.Args[5], mb)
			}
		}
		if err != nil {
			fmt.Println("err:", err)
			return
		}
		fmt.Println(digest(c, seed, n))
	default:
		panic("unknown command")
	}
}

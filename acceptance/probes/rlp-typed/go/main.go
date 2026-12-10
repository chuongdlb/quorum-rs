// RLP typed-decoder probe (audit 1), Go side, compiled into the Go checkout with -overlay.
//   gen CHAINDATA OUT   : builds a corpus "kind<TAB>hex" from real Go-written data (headers,
//                         bodies, blocks, txs in RLP and binary form, consensus and storage
//                         receipts) plus deterministic mutations of each item
//   dec CORPUS OUT      : decodes every line with Go's typed decoder and prints
//                         "<line> ok <sha256(reencoding)> <hash>"  or  "<line> err <text>"
package main

import (
	"bufio"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"math/rand"
	"os"
	"strings"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/rlp"
)

func mutate(r *rand.Rand, b []byte) [][]byte {
	var out [][]byte
	cp := func() []byte { return append([]byte{}, b...) }
	for i := 0; i < 6; i++ { // bit flips
		x := cp()
		p := r.Intn(len(x))
		x[p] ^= 1 << uint(r.Intn(8))
		out = append(out, x)
	}
	for i := 0; i < 4; i++ { // truncations
		out = append(out, cp()[:r.Intn(len(b))])
	}
	out = append(out, append(cp(), 0x00))           // trailing byte
	out = append(out, append(cp(), 0x80))           // trailing empty string
	for i := 0; i < 4; i++ {                        // byte set to an RLP prefix boundary value
		x := cp()
		vals := []byte{0x00, 0x7f, 0x80, 0x81, 0xb7, 0xb8, 0xbf, 0xc0, 0xf7, 0xf8, 0xff}
		x[r.Intn(len(x))] = vals[r.Intn(len(vals))]
		out = append(out, x)
	}
	for i := 0; i < 2; i++ { // inserted byte
		x := cp()
		p := r.Intn(len(x) + 1)
		x = append(x[:p], append([]byte{byte(r.Intn(256))}, x[p:]...)...)
		out = append(out, x)
	}
	return out
}

func gen(dir, out string) {
	db, err := rawdb.NewLevelDBDatabase(dir, 16, 16, "", true)
	if err != nil {
		panic(err)
	}
	f, _ := os.Create(out)
	w := bufio.NewWriter(f)
	r := rand.New(rand.NewSource(20261202))
	emit := func(kind string, b []byte, mut bool) {
		fmt.Fprintf(w, "%s\t%x\n", kind, b)
		if mut && len(b) > 0 {
			for _, m := range mutate(r, b) {
				fmt.Fprintf(w, "%s\t%x\n", kind, m)
			}
		}
	}
	head := rawdb.ReadHeaderNumber(db, rawdb.ReadHeadBlockHash(db))
	genesis := rawdb.ReadCanonicalHash(db, 0)
	config := rawdb.ReadChainConfig(db, genesis)
	ntx, nrc := 0, 0
	for n := uint64(0); n <= *head; n++ {
		h := rawdb.ReadCanonicalHash(db, n)
		mut := n%7 == 0
		emit("header", rawdb.ReadHeaderRLP(db, h, n), mut)
		emit("body", rawdb.ReadBodyRLP(db, h, n), mut && n%14 == 0)
		blk := rawdb.ReadBlock(db, h, n)
		bb, _ := rlp.EncodeToBytes(blk)
		emit("block", bb, mut && n%21 == 0)
		for _, tx := range blk.Transactions() {
			ntx++
			m := ntx%5 == 0
			tb, _ := rlp.EncodeToBytes(tx)
			emit("tx", tb, m)
			bin, _ := tx.MarshalBinary()
			emit("txbin", bin, m)
		}
		for _, rc := range rawdb.ReadReceipts(db, h, n, config) {
			nrc++
			m := nrc%5 == 0
			cb, _ := rlp.EncodeToBytes(rc)
			emit("receipt", cb, m)
			sb, _ := rlp.EncodeToBytes((*types.ReceiptForStorage)(rc))
			emit("rstore", sb, m)
		}
	}
	w.Flush()
	f.Close()
	db.Close()
}

func sha(b []byte) string { s := sha256.Sum256(b); return hex.EncodeToString(s[:]) }

func dec(corpus, out string) {
	in, _ := os.Open(corpus)
	sc := bufio.NewScanner(in)
	sc.Buffer(make([]byte, 1<<20), 1<<26)
	f, _ := os.Create(out)
	w := bufio.NewWriter(f)
	line := 0
	for sc.Scan() {
		line++
		p := strings.SplitN(sc.Text(), "\t", 2)
		b, _ := hex.DecodeString(p[1])
		var re []byte
		var hash common.Hash
		var err error
		switch p[0] {
		case "header":
			var h types.Header
			if err = rlp.DecodeBytes(b, &h); err == nil {
				re, _ = rlp.EncodeToBytes(&h)
				hash = h.Hash()
			}
		case "body":
			var x types.Body
			if err = rlp.DecodeBytes(b, &x); err == nil {
				re, _ = rlp.EncodeToBytes(&x)
			}
		case "block":
			var x types.Block
			if err = rlp.DecodeBytes(b, &x); err == nil {
				re, _ = rlp.EncodeToBytes(&x)
				hash = x.Hash()
			}
		case "tx":
			var x types.Transaction
			if err = rlp.DecodeBytes(b, &x); err == nil {
				re, _ = rlp.EncodeToBytes(&x)
				hash = x.Hash()
			}
		case "txbin":
			var x types.Transaction
			if err = x.UnmarshalBinary(b); err == nil {
				re, _ = x.MarshalBinary()
				hash = x.Hash()
			}
		case "receipt":
			var x types.Receipt
			if err = rlp.DecodeBytes(b, &x); err == nil {
				re, _ = rlp.EncodeToBytes(&x)
			}
		case "rstore":
			var x types.ReceiptForStorage
			if err = rlp.DecodeBytes(b, &x); err == nil {
				re, _ = rlp.EncodeToBytes(&x)
			}
		}
		if err != nil {
			fmt.Fprintf(w, "%d\t%s\terr\t%s\n", line, p[0], err)
		} else {
			fmt.Fprintf(w, "%d\t%s\tok\t%s\t%x\n", line, p[0], sha(re), hash)
		}
	}
	w.Flush()
	f.Close()
}

func main() {
	switch os.Args[1] {
	case "gen":
		gen(os.Args[2], os.Args[3])
	case "dec":
		dec(os.Args[2], os.Args[3])
	}
}

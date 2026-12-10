// Go side of the rawdb sweep (audit 1). Compiled into the Go checkout with -overlay (the
// checkout is not modified): opens a COPY of a Go chaindata (+ ancient) and writes
//
//	K <class> <keyhex> <sha256(value)> <view>   for every key of the key-value store
//	M head <n> <hash> frozen <n>
//	C <number> <hash> <kind> <view>             for every canonical block (freezer included)
//
// The view of a typed class is Go's own decoding of the value (JSON of the typed object);
// raw classes get "-". The Rust side prints the same format; the two files must be equal.
package main

import (
	"bufio"
	"bytes"
	"crypto/sha256"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"math/big"
	"os"
	"strconv"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/state/snapshot"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/rlp"
)

func j(v interface{}) string {
	b, err := json.Marshal(v)
	if err != nil {
		return "ERR:" + err.Error()
	}
	return string(b)
}

func hasP(k []byte, p string) bool { return bytes.HasPrefix(k, []byte(p)) }

// Classify mirrors core/rawdb/database.go InspectDatabase plus the Quorum prefixes of
// core/rawdb/database_quorum.go. Order matters ("Pb"/"PSTP"/"PSR2PMDR" before "P").
func classify(k []byte) string {
	n := len(k)
	switch {
	case hasP(k, "h") && n == 41:
		return "header"
	case hasP(k, "h") && n == 42 && k[41] == 't':
		return "td"
	case hasP(k, "h") && n == 10 && k[9] == 'n':
		return "canon"
	case hasP(k, "H") && n == 33:
		return "hnum"
	case hasP(k, "b") && n == 41:
		return "body"
	case hasP(k, "r") && n == 41:
		return "receipts"
	case hasP(k, "l") && n == 33:
		return "txlookup"
	case hasP(k, "c") && n == 33:
		return "code"
	case hasP(k, "a") && n == 33:
		return "snapacct"
	case hasP(k, "o") && n == 65:
		return "snapslot"
	case hasP(k, "secure-key-") && n == 43:
		return "preimage"
	case hasP(k, "ethereum-config-") && n == 48:
		return "config"
	case hasP(k, "PSTP") && n == 36:
		return "psroot"
	case hasP(k, "PSR2PMDR") && n == 40:
		return "extraroot"
	case hasP(k, "Pb") && n == 10:
		return "pbloom"
	case hasP(k, "P") && n == 33:
		return "proot"
	case hasP(k, "B") && n == 43:
		return "bloombits"
	case hasP(k, "iB"):
		return "bloomidx"
	case hasP(k, "clique-") && n == 39:
		return "clique"
	case n == 32:
		return "trienode"
	}
	return "named:" + strconv.Quote(string(k))
}

func main() {
	dir, anc, out := os.Args[1], os.Args[2], os.Args[3]
	db, err := rawdb.NewLevelDBDatabaseWithFreezer(dir, 128, 128, anc, "", true)
	if err != nil {
		panic(err)
	}
	f, err := os.Create(out)
	if err != nil {
		panic(err)
	}
	w := bufio.NewWriterSize(f, 1<<20)
	genesis := rawdb.ReadCanonicalHash(db, 0)
	config := rawdb.ReadChainConfig(db, genesis)
	it := db.NewIterator(nil, nil)
	for it.Next() {
		k, v := it.Key(), it.Value()
		cls := classify(k)
		sum := sha256.Sum256(v)
		view := "-"
		switch cls {
		case "header":
			h := new(types.Header)
			if err := rlp.DecodeBytes(v, h); err != nil {
				view = "ERR"
			} else {
				view = j(h)
			}
		case "td":
			td := new(big.Int)
			if err := rlp.DecodeBytes(v, td); err != nil {
				view = "ERR"
			} else {
				view = td.String()
			}
		case "canon", "proot", "psroot", "extraroot":
			view = common.BytesToHash(v).Hex()
		case "hnum":
			if len(v) == 8 {
				view = strconv.FormatUint(binary.BigEndian.Uint64(v), 10)
			} else {
				view = "ERR"
			}
		case "body":
			b := new(types.Body)
			if err := rlp.DecodeBytes(v, b); err != nil {
				view = "ERR"
			} else {
				view = j(b.Transactions) + "|" + j(b.Uncles)
			}
		case "receipts":
			num := binary.BigEndian.Uint64(k[1:9])
			view = j(rawdb.ReadRawReceipts(db, common.BytesToHash(k[9:]), num))
		case "txlookup":
			if e := rawdb.ReadTxLookupEntry(db, common.BytesToHash(k[1:])); e != nil {
				view = strconv.FormatUint(*e, 10)
			} else {
				view = "ERR"
			}
		case "snapacct":
			a, err := snapshot.FullAccount(v)
			if err != nil {
				view = "ERR"
			} else {
				view = j(a)
			}
		case "trienode":
			view = strconv.FormatBool(bytes.Equal(crypto.Keccak256(v), k))
		case "config":
			view = j(rawdb.ReadChainConfig(db, common.BytesToHash(k[16:])))
		}
		fmt.Fprintf(w, "K\t%s\t%x\t%x\t%s\n", cls, k, sum, view)
	}
	it.Release()
	head := rawdb.ReadHeadBlockHash(db)
	hn := rawdb.ReadHeaderNumber(db, head)
	frozen, _ := db.Ancients()
	fmt.Fprintf(w, "M\thead\t%d\t%s\tfrozen\t%d\n", *hn, head.Hex(), frozen)
	for n := uint64(0); n <= *hn; n++ {
		h := rawdb.ReadCanonicalHash(db, n)
		hdr := rawdb.ReadHeader(db, h, n)
		fmt.Fprintf(w, "C\t%d\t%s\theader\t%s\n", n, h.Hex(), j(hdr))
		body := rawdb.ReadBody(db, h, n)
		if body == nil {
			fmt.Fprintf(w, "C\t%d\t%s\tbody\tnil\n", n, h.Hex())
		} else {
			fmt.Fprintf(w, "C\t%d\t%s\tbody\t%s|%s\n", n, h.Hex(), j(body.Transactions), j(body.Uncles))
		}
		fmt.Fprintf(w, "C\t%d\t%s\ttd\t%v\n", n, h.Hex(), rawdb.ReadTd(db, h, n))
		fmt.Fprintf(w, "C\t%d\t%s\treceipts\t%s\n", n, h.Hex(), j(rawdb.ReadReceipts(db, h, n, config)))
		if body != nil {
			for _, tx := range body.Transactions {
				_, bh, bn, idx := rawdb.ReadTransaction(db, tx.Hash())
				fmt.Fprintf(w, "C\t%d\t%s\ttxloc\t%s\t%s\t%d\t%d\n", n, h.Hex(), tx.Hash().Hex(), bh.Hex(), bn, idx)
			}
		}
	}
	w.Flush()
	f.Close()
	db.Close()
}

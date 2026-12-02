// Audit 1 W-1 scope check: lists whose LAST element lacks its last field, per type.
// Prints "kind<TAB>hex<TAB>go-result" lines.
package main

import (
	"fmt"
	"math/big"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/params"
	"github.com/ethereum/go-ethereum/rlp"
)

func hdr(n int, list bool) []byte {
	base := byte(0x80)
	if list {
		base = 0xc0
	}
	if n < 56 {
		return []byte{base + byte(n)}
	}
	var l []byte
	for x := n; x > 0; x >>= 8 {
		l = append([]byte{byte(x)}, l...)
	}
	return append([]byte{base + 55 + byte(len(l))}, l...)
}

// dropLast removes the last element of the RLP list b (b must be a list).
func dropLast(b []byte) []byte {
	content, _, _ := rlp.SplitList(b)
	var items [][]byte
	for len(content) > 0 {
		_, c, rest, _ := rlp.Split(content)
		items = append(items, content[:len(content)-len(rest)])
		_ = c
		content = rest
	}
	var p []byte
	for _, it := range items[:len(items)-1] {
		p = append(p, it...)
	}
	return append(hdr(len(p), true), p...)
}

func list(xs ...[]byte) []byte {
	var p []byte
	for _, x := range xs {
		p = append(p, x...)
	}
	return append(hdr(len(p), true), p...)
}

func try(kind string, b []byte, v interface{}) {
	err := rlp.DecodeBytes(b, v)
	res := "ok"
	if err != nil {
		res = "err " + err.Error()
	}
	fmt.Printf("%s\t%x\t%s\n", kind, b, res)
}

func main() {
	key, _ := crypto.HexToECDSA("b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291")
	signer := types.NewEIP2930Signer(big.NewInt(1))
	to := common.HexToAddress("0x1111111111111111111111111111111111111111")
	al := types.AccessList{{Address: to, StorageKeys: []common.Hash{{1}}}}
	tx1, _ := types.SignNewTx(key, signer, &types.AccessListTx{ChainID: big.NewInt(1), Nonce: 1, GasPrice: big.NewInt(1), Gas: 30000, To: &to, Value: big.NewInt(1), AccessList: al})
	tx0, _ := types.SignNewTx(key, types.HomesteadSigner{}, &types.LegacyTx{Nonce: 0, GasPrice: big.NewInt(1), Gas: 21000, To: &to, Value: big.NewInt(1)})
	l0, _ := rlp.EncodeToBytes(tx0)
	l1, _ := rlp.EncodeToBytes(tx1) // typed tx as RLP string
	bin1, _ := tx1.MarshalBinary()
	inner := dropLast(bin1[1:])
	badTyped, _ := rlp.EncodeToBytes(append([]byte{1}, inner...))
	try("txs", list(l0, l1), new(types.Transactions))
	try("txs", list(l0, badTyped), new(types.Transactions))
	h := &types.Header{Number: big.NewInt(1), Difficulty: big.NewInt(1), Extra: []byte{1}}
	hb, _ := rlp.EncodeToBytes(h)
	try("headers", list(hb, hb), new([]*types.Header))
	try("headers", list(hb, dropLast(hb)), new([]*types.Header))
	lg := &types.Log{Address: to, Topics: []common.Hash{{2}}, Data: []byte{3}}
	lb, _ := rlp.EncodeToBytes(lg)
	try("logs", list(lb, lb), new([]*types.Log))
	try("logs", list(lb, dropLast(lb)), new([]*types.Log))
	tb, _ := rlp.EncodeToBytes(al[0])
	try("accesslist", list(tb, tb), new(types.AccessList))
	try("accesslist", list(tb, dropLast(tb)), new(types.AccessList))
	_ = params.MainnetChainConfig
}

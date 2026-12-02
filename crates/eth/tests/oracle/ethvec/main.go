// ethvec prints the RLP encoding of every eth/65 and eth/66 message of GoQuorum's
// eth/protocols/eth for fixed fixtures, one "name hex" line per message. With the argument
// "decode" it reads "name hex" lines from stdin, decodes each with the Go type and prints the
// re-encoding ("name hex" or "name ERR text").
package main

import (
	"bufio"
	"encoding/hex"
	"fmt"
	"math/big"
	"os"
	"strings"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/forkid"
	"github.com/ethereum/go-ethereum/core/types"
	eth "github.com/ethereum/go-ethereum/eth/protocols/eth"
	"github.com/ethereum/go-ethereum/rlp"
	snap "github.com/ethereum/go-ethereum/eth/protocols/snap"
)

func hash(n uint64) common.Hash { return common.BigToHash(new(big.Int).SetUint64(n)) }

func fixtures() (map[string]interface{}, []string) {
	var names []string
	m := map[string]interface{}{}
	add := func(name string, v interface{}) {
		m[name] = v
		names = append(names, name)
	}
	hdr := func(n uint64) *types.Header {
		return &types.Header{
			ParentHash: hash(n), UncleHash: types.EmptyUncleHash, Coinbase: common.BytesToAddress([]byte{byte(n), 1}),
			Root: hash(n + 100), TxHash: hash(n + 200), ReceiptHash: hash(n + 300), Bloom: types.BytesToBloom([]byte{1, 2, 3, byte(n)}),
			Difficulty: big.NewInt(2222 + int64(n)), Number: big.NewInt(3333 + int64(n)), GasLimit: 4444, GasUsed: 5555, Time: 6666,
			Extra: []byte{0x77, 0x88, byte(n)}, MixDigest: hash(n + 400), Nonce: types.EncodeNonce(n + 1),
		}
	}
	var txs []*types.Transaction
	var txRlps []rlp.RawValue
	for _, h := range []string{
		"f867088504a817c8088302e2489435353535353535353535353535353535353535358202008025a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c12a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c10",
		"f867098504a817c809830334509435353535353535353535353535353535353535358202d98025a052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afba052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afb",
	} {
		b := common.FromHex(h)
		var tx *types.Transaction
		if err := rlp.DecodeBytes(b, &tx); err != nil {
			panic(err)
		}
		txs = append(txs, tx)
		txRlps = append(txRlps, b)
	}
	// typed (EIP-2930) and contract creation transactions
	addr2 := common.BytesToAddress([]byte{0xaa, 0xbb})
	atx := types.NewTx(&types.AccessListTx{ChainID: big.NewInt(2026), Nonce: 7, GasPrice: big.NewInt(1000), Gas: 50000, To: &addr2, Value: big.NewInt(5), Data: []byte{1, 2, 3},
		AccessList: types.AccessList{{Address: addr2, StorageKeys: []common.Hash{hash(1), hash(2)}}, {Address: common.BytesToAddress([]byte{9})}}, V: big.NewInt(1), R: big.NewInt(0x1234), S: big.NewInt(0x5678)})
	create := types.NewTx(&types.LegacyTx{Nonce: 8, GasPrice: big.NewInt(1), Gas: 100000, Value: big.NewInt(0), Data: []byte{0x60, 0x00}, V: big.NewInt(37), R: big.NewInt(3), S: big.NewInt(4)})
	for _, tx := range []*types.Transaction{atx, create} {
		b, err := rlp.EncodeToBytes(tx)
		if err != nil {
			panic(err)
		}
		txs = append(txs, tx)
		txRlps = append(txRlps, b)
	}
	headers := []*types.Header{hdr(1), hdr(2), hdr(3)}
	body := &eth.BlockBody{Transactions: txs, Uncles: []*types.Header{hdr(9)}}
	bodyRlp, _ := rlp.EncodeToBytes(body)
	hashes := []common.Hash{hash(0xdeadc0de), hash(0xfeedbeef), hash(7)}
	receipts := []*types.Receipt{
		{Status: types.ReceiptStatusFailed, CumulativeGasUsed: 1, Bloom: types.BytesToBloom([]byte{9, 8, 7}), Logs: []*types.Log{{Address: common.BytesToAddress([]byte{0x11}), Topics: []common.Hash{hash(0xdead), hash(0xbeef)}, Data: []byte{1, 0, 0xff}}}, TxHash: hashes[0], ContractAddress: common.BytesToAddress([]byte{1, 0x11, 0x11}), GasUsed: 111111},
		{Status: types.ReceiptStatusSuccessful, CumulativeGasUsed: 21000, Logs: []*types.Log{}, GasUsed: 21000},
		{PostState: hash(0xaabbcc).Bytes(), CumulativeGasUsed: 5, Logs: []*types.Log{}},
		{Type: types.AccessListTxType, Status: types.ReceiptStatusSuccessful, CumulativeGasUsed: 77, Bloom: types.BytesToBloom([]byte{5}), Logs: []*types.Log{{Address: common.BytesToAddress([]byte{0x22}), Topics: []common.Hash{hash(3)}, Data: []byte{}}}, GasUsed: 77},
	}
	receiptsRlp, _ := rlp.EncodeToBytes(receipts)
	block := types.NewBlockWithHeader(hdr(5)).WithBody(txs, []*types.Header{hdr(6)})
	fid := forkid.ID{Hash: [4]byte{0xde, 0xad, 0xbe, 0xef}, Next: 12345}

	// eth/65 (raw) and eth/66 (request id) variants
	both := func(name string, v65 interface{}, v66 interface{}) {
		add(name+"/65", v65)
		add(name+"/66", v66)
	}
	add("Status", &eth.StatusPacket{ProtocolVersion: 66, NetworkID: 1337, TD: new(big.Int).Lsh(big.NewInt(1), 70), Head: hash(1), Genesis: hash(2), ForkID: fid})
	add("NewBlockHashes", &eth.NewBlockHashesPacket{{Hash: hash(1), Number: 1}, {Hash: hash(2), Number: 1 << 40}})
	add("Transactions", (*eth.TransactionsPacket)(&txs))
	add("NewBlock", &eth.NewBlockPacket{Block: block, TD: big.NewInt(0xabcdef)})
	add("NewPooledTransactionHashes", (*eth.NewPooledTransactionHashesPacket)(&hashes))
	both("GetBlockHeaders/hash", &eth.GetBlockHeadersPacket{Origin: eth.HashOrNumber{Hash: hashes[0]}, Amount: 5, Skip: 6, Reverse: true},
		&eth.GetBlockHeadersPacket66{RequestId: 1111, GetBlockHeadersPacket: &eth.GetBlockHeadersPacket{Origin: eth.HashOrNumber{Hash: hashes[0]}, Amount: 5, Skip: 6, Reverse: true}})
	both("GetBlockHeaders/number", &eth.GetBlockHeadersPacket{Origin: eth.HashOrNumber{Number: 1 << 33}, Amount: 1024, Skip: 0},
		&eth.GetBlockHeadersPacket66{RequestId: 1 << 40, GetBlockHeadersPacket: &eth.GetBlockHeadersPacket{Origin: eth.HashOrNumber{Number: 1 << 33}, Amount: 1024, Skip: 0}})
	hp := eth.BlockHeadersPacket(headers)
	both("BlockHeaders", &hp, &eth.BlockHeadersPacket66{RequestId: 1111, BlockHeadersPacket: hp})
	gbb := eth.GetBlockBodiesPacket(hashes)
	both("GetBlockBodies", &gbb, &eth.GetBlockBodiesPacket66{RequestId: 1111, GetBlockBodiesPacket: gbb})
	bb := eth.BlockBodiesPacket([]*eth.BlockBody{body, {}})
	both("BlockBodies", &bb, &eth.BlockBodiesPacket66{RequestId: 1111, BlockBodiesPacket: bb})
	bbr := eth.BlockBodiesRLPPacket([]rlp.RawValue{bodyRlp})
	both("BlockBodiesRLP", &bbr, &eth.BlockBodiesRLPPacket66{RequestId: 1111, BlockBodiesRLPPacket: bbr})
	gnd := eth.GetNodeDataPacket(hashes)
	both("GetNodeData", &gnd, &eth.GetNodeDataPacket66{RequestId: 1111, GetNodeDataPacket: gnd})
	nd := eth.NodeDataPacket([][]byte{{0xde, 0xad}, {}, make([]byte, 100)})
	both("NodeData", &nd, &eth.NodeDataPacket66{RequestId: 1111, NodeDataPacket: nd})
	gr := eth.GetReceiptsPacket(hashes)
	both("GetReceipts", &gr, &eth.GetReceiptsPacket66{RequestId: 1111, GetReceiptsPacket: gr})
	rp := eth.ReceiptsPacket([][]*types.Receipt{receipts, {}})
	both("Receipts", &rp, &eth.ReceiptsPacket66{RequestId: 1111, ReceiptsPacket: rp})
	rrp := eth.ReceiptsRLPPacket([]rlp.RawValue{receiptsRlp})
	both("ReceiptsRLP", &rrp, &eth.ReceiptsRLPPacket66{RequestId: 1111, ReceiptsRLPPacket: rrp})
	gpt := eth.GetPooledTransactionsPacket(hashes)
	both("GetPooledTransactions", &gpt, &eth.GetPooledTransactionsPacket66{RequestId: 1111, GetPooledTransactionsPacket: gpt})
	pt := eth.PooledTransactionsPacket(txs)
	both("PooledTransactions", &pt, &eth.PooledTransactionsPacket66{RequestId: 1111, PooledTransactionsPacket: pt})
	ptr := eth.PooledTransactionsRLPPacket(txRlps)
	both("PooledTransactionsRLP", &ptr, &eth.PooledTransactionsRLPPacket66{RequestId: 1111, PooledTransactionsRLPPacket: ptr})
	_ = receiptsRlp
	// snap/1 messages
	add("snap/GetAccountRange", &snap.GetAccountRangePacket{ID: 1 << 40, Root: hash(1), Origin: hash(2), Limit: hash(3), Bytes: 2 << 20})
	body1 := rlp.RawValue(common.FromHex("c3010203"))
	body2 := rlp.RawValue(common.FromHex("80"))
	add("snap/AccountRange", &snap.AccountRangePacket{ID: 7, Accounts: []*snap.AccountData{{Hash: hash(1), Body: body1}, {Hash: hash(2), Body: body2}}, Proof: [][]byte{{1, 2, 3}, {}, make([]byte, 40)}})
	add("snap/AccountRange/empty", &snap.AccountRangePacket{ID: 8})
	add("snap/GetStorageRanges", &snap.GetStorageRangesPacket{ID: 9, Root: hash(1), Accounts: []common.Hash{hash(2), hash(3)}, Origin: hash(4).Bytes(), Limit: []byte{0xff, 0xee}, Bytes: 1000})
	add("snap/GetStorageRanges/empty", &snap.GetStorageRangesPacket{ID: 10, Root: hash(1)})
	add("snap/StorageRanges", &snap.StorageRangesPacket{ID: 11, Slots: [][]*snap.StorageData{{{Hash: hash(1), Body: []byte{1}}, {Hash: hash(2), Body: []byte{2, 3}}}, {}, {{Hash: hash(9), Body: nil}}}, Proof: [][]byte{{9, 9}, {8}}})
	add("snap/GetByteCodes", &snap.GetByteCodesPacket{ID: 12, Hashes: []common.Hash{hash(1), hash(2)}, Bytes: 5000})
	add("snap/ByteCodes", &snap.ByteCodesPacket{ID: 13, Codes: [][]byte{{0x60, 0x00}, {}, make([]byte, 300)}})
	add("snap/GetTrieNodes", &snap.GetTrieNodesPacket{ID: 14, Root: hash(5), Paths: []snap.TrieNodePathSet{{{1, 2}}, {{3}, {4, 5}, {}}}, Bytes: 4096})
	add("snap/TrieNodes", &snap.TrieNodesPacket{ID: 15, Nodes: [][]byte{{1}, {}, make([]byte, 70)}})
	return m, names
}

// decoders maps a message name to a fresh value to decode into.
func decoder(name string) interface{} {
	n := strings.TrimSuffix(strings.TrimSuffix(name, "/65"), "/66")
	is66 := strings.HasSuffix(name, "/66")
	if strings.HasPrefix(n, "snap/") {
		switch strings.Split(n, "/")[1] {
		case "GetAccountRange":
			return new(snap.GetAccountRangePacket)
		case "AccountRange":
			return new(snap.AccountRangePacket)
		case "GetStorageRanges":
			return new(snap.GetStorageRangesPacket)
		case "StorageRanges":
			return new(snap.StorageRangesPacket)
		case "GetByteCodes":
			return new(snap.GetByteCodesPacket)
		case "ByteCodes":
			return new(snap.ByteCodesPacket)
		case "GetTrieNodes":
			return new(snap.GetTrieNodesPacket)
		case "TrieNodes":
			return new(snap.TrieNodesPacket)
		}
		return nil
	}
	n = strings.Split(n, "/")[0]
	switch n {
	case "Status":
		return new(eth.StatusPacket)
	case "NewBlockHashes":
		return new(eth.NewBlockHashesPacket)
	case "Transactions":
		return new(eth.TransactionsPacket)
	case "NewBlock":
		return new(eth.NewBlockPacket)
	case "NewPooledTransactionHashes":
		return new(eth.NewPooledTransactionHashesPacket)
	case "GetBlockHeaders":
		if is66 {
			return new(eth.GetBlockHeadersPacket66)
		}
		return new(eth.GetBlockHeadersPacket)
	case "BlockHeaders":
		if is66 {
			return new(eth.BlockHeadersPacket66)
		}
		return new(eth.BlockHeadersPacket)
	case "GetBlockBodies":
		if is66 {
			return new(eth.GetBlockBodiesPacket66)
		}
		return new(eth.GetBlockBodiesPacket)
	case "BlockBodies":
		if is66 {
			return new(eth.BlockBodiesPacket66)
		}
		return new(eth.BlockBodiesPacket)
	case "BlockBodiesRLP":
		if is66 {
			return new(eth.BlockBodiesRLPPacket66)
		}
		return new(eth.BlockBodiesRLPPacket)
	case "GetNodeData":
		if is66 {
			return new(eth.GetNodeDataPacket66)
		}
		return new(eth.GetNodeDataPacket)
	case "NodeData":
		if is66 {
			return new(eth.NodeDataPacket66)
		}
		return new(eth.NodeDataPacket)
	case "GetReceipts":
		if is66 {
			return new(eth.GetReceiptsPacket66)
		}
		return new(eth.GetReceiptsPacket)
	case "Receipts":
		if is66 {
			return new(eth.ReceiptsPacket66)
		}
		return new(eth.ReceiptsPacket)
	case "ReceiptsRLP":
		if is66 {
			return new(eth.ReceiptsRLPPacket66)
		}
		return new(eth.ReceiptsRLPPacket)
	case "GetPooledTransactions":
		if is66 {
			return new(eth.GetPooledTransactionsPacket66)
		}
		return new(eth.GetPooledTransactionsPacket)
	case "PooledTransactions":
		if is66 {
			return new(eth.PooledTransactionsPacket66)
		}
		return new(eth.PooledTransactionsPacket)
	case "PooledTransactionsRLP":
		if is66 {
			return new(eth.PooledTransactionsRLPPacket66)
		}
		return new(eth.PooledTransactionsRLPPacket)
	}
	return nil
}

// srcHash is the hash of the oracle source (main.go, go.mod, go.sum), set by the build in
// go_vectors.rs (`-ldflags -X main.srcHash=...`); "ethvec version" prints it so that the test can
// refuse a binary that was built from other source.
var srcHash = "unknown"

func main() {
	if len(os.Args) > 1 && os.Args[1] == "version" {
		fmt.Println(srcHash)
		return
	}
	if len(os.Args) > 1 && os.Args[1] == "decode" {
		sc := bufio.NewScanner(os.Stdin)
		sc.Buffer(make([]byte, 1<<20), 1<<26)
		for sc.Scan() {
			f := strings.Fields(sc.Text())
			if len(f) != 2 {
				continue
			}
			raw, err := hex.DecodeString(f[1])
			if err != nil {
				fmt.Printf("%s ERR %v\n", f[0], err)
				continue
			}
			v := decoder(f[0])
			if v == nil {
				fmt.Printf("%s ERR unknown\n", f[0])
				continue
			}
			if err := rlp.DecodeBytes(raw, v); err != nil {
				fmt.Printf("%s ERR %v\n", f[0], err)
				continue
			}
			out, err := rlp.EncodeToBytes(v)
			if err != nil {
				fmt.Printf("%s ERR %v\n", f[0], err)
				continue
			}
			fmt.Printf("%s %x\n", f[0], out)
		}
		return
	}
	m, names := fixtures()
	for _, n := range names {
		b, err := rlp.EncodeToBytes(m[n])
		if err != nil {
			panic(fmt.Sprintf("%s: %v", n, err))
		}
		fmt.Printf("%s %x\n", n, b)
	}
}

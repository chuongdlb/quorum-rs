package main

// tailgen MODE genesis.json head.json out.rlp N key1 key2 key3 key4
// Extends the sealed QBFT chain whose head is head.json (block 2,000,000 of the blockgen chain) by N blocks that carry
// transactions, executed with the real Go state machine (core.GenerateChain with a no-reward engine), then sealed with
// 3 commit seals of the 4 validators. The output is an RLP block stream for `geth import`.
//   state: block 1 deploys a contract whose every call writes 150 new storage slots (3M gas, ~300 KB of trie nodes in archive
//          mode), then one call per block, 10 s apart
//   logs : block 1 deploys 2 event emitters (LOG2: topic0 0xbeef, topic1 = calldata word 0, data = that word); every 29th block
//          carries 3 emit calls (alternating contracts, topic1 = running id % 7), all other blocks are empty, 60 s apart
import (
	"bufio"
	"crypto/ecdsa"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io/ioutil"
	"math/big"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/common/hexutil"
	"github.com/ethereum/go-ethereum/consensus"
	"github.com/ethereum/go-ethereum/consensus/ethash"
	istanbulBackend "github.com/ethereum/go-ethereum/consensus/istanbul/backend"
	qbftengine "github.com/ethereum/go-ethereum/consensus/istanbul/qbft/engine"
	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/state"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/eth/ethconfig"
	"github.com/ethereum/go-ethereum/node"
	"github.com/ethereum/go-ethereum/params"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/ethereum/go-ethereum/trie"
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, "error:", err)
		os.Exit(1)
	}
}

type fakeBFT struct{ consensus.Engine }

func (f fakeBFT) CalcDifficulty(chain consensus.ChainHeaderReader, time uint64, parent *types.Header) *big.Int {
	return big.NewInt(1)
}
func (f fakeBFT) Finalize(chain consensus.ChainHeaderReader, header *types.Header, st *state.StateDB, txs []*types.Transaction, uncles []*types.Header) {
	header.Root = st.IntermediateRoot(chain.Config().IsEIP158(header.Number))
	header.UncleHash = types.CalcUncleHash(nil)
	header.MixDigest = types.IstanbulDigest
	header.Nonce = types.BlockNonce{}
}
func (f fakeBFT) FinalizeAndAssemble(chain consensus.ChainHeaderReader, header *types.Header, st *state.StateDB, txs []*types.Transaction, uncles []*types.Header, receipts []*types.Receipt) (*types.Block, error) {
	f.Finalize(chain, header, st, txs, uncles)
	return types.NewBlock(header, txs, nil, receipts, new(trie.Trie)), nil
}

func mkEngine(key *ecdsa.PrivateKey, cc *params.ChainConfig) *istanbulBackend.Backend {
	tmp, err := ioutil.TempDir("", "tailgen-node")
	must(err)
	must(os.MkdirAll(filepath.Join(tmp, "geth"), 0700))
	must(crypto.SaveECDSA(filepath.Join(tmp, "geth", "nodekey"), key))
	stack, err := node.New(&node.Config{DataDir: tmp, Name: "geth"})
	must(err)
	cfg := ethconfig.Defaults
	eng := ethconfig.CreateConsensusEngine(stack, cc, &cfg, nil, false, rawdb.NewMemoryDatabase())
	os.RemoveAll(tmp)
	return eng.(*istanbulBackend.Backend)
}

// runtime / init code, see the opcode listing in the README of acceptance/cifs
var fillerRuntime = common.FromHex("6000546000" + "5b" + "80" + "6096" + "14" + "601b" + "57" + "81" + "81" + "01" + "6001" + "01" + "80" + "55" + "6001" + "01" + "6005" + "56" + "5b" + "01" + "6000" + "55" + "00")
var emitRuntime = common.FromHex("60003560005260003561beef60206000a200")

func initCode(rt []byte) []byte {
	pre := common.FromHex("60" + fmt.Sprintf("%02x", len(rt)) + "80" + "600b" + "6000" + "39" + "6000" + "f3")
	return append(pre, rt...)
}

func main() {
	a := os.Args[1:]
	mode := a[0]
	gjson, err := ioutil.ReadFile(a[1])
	must(err)
	var genesis core.Genesis
	must(json.Unmarshal(gjson, &genesis))
	hjson, err := ioutil.ReadFile(a[2])
	must(err)
	var hraw map[string]interface{}
	must(json.Unmarshal(hjson, &hraw))
	hd := map[string]string{}
	for k, v := range hraw {
		if str, ok := v.(string); ok {
			hd[k] = str
		}
	}
	n, _ := strconv.Atoi(a[4])
	var keys []*ecdsa.PrivateKey
	for _, f := range a[5:] {
		b, err := ioutil.ReadFile(f)
		must(err)
		k, err := crypto.HexToECDSA(strings.TrimSpace(string(b)))
		must(err)
		keys = append(keys, k)
	}
	cc := genesis.Config
	h := &types.Header{
		ParentHash: common.HexToHash(hd["parentHash"]), UncleHash: common.HexToHash(hd["sha3Uncles"]), Coinbase: common.HexToAddress(hd["miner"]),
		Root: common.HexToHash(hd["stateRoot"]), TxHash: common.HexToHash(hd["transactionsRoot"]), ReceiptHash: common.HexToHash(hd["receiptsRoot"]),
		Bloom: types.BytesToBloom(common.FromHex(hd["logsBloom"])), Difficulty: new(big.Int).SetUint64(hexutil.MustDecodeUint64(hd["difficulty"])),
		Number: new(big.Int).SetUint64(hexutil.MustDecodeUint64(hd["number"])), GasLimit: hexutil.MustDecodeUint64(hd["gasLimit"]),
		GasUsed: hexutil.MustDecodeUint64(hd["gasUsed"]), Time: hexutil.MustDecodeUint64(hd["timestamp"]), Extra: common.FromHex(hd["extraData"]),
		MixDigest: common.HexToHash(hd["mixHash"]),
	}
	copy(h.Nonce[:], common.FromHex(hd["nonce"]))
	if h.Hash().Hex() != hd["hash"] {
		must(fmt.Errorf("rebuilt head hash %s != %s", h.Hash().Hex(), hd["hash"]))
	}
	parent := types.NewBlockWithHeader(h)
	var pe types.QBFTExtra
	must(rlp.DecodeBytes(h.Extra, &pe))
	vals := pe.Validators
	extra, err := rlp.EncodeToBytes(&types.QBFTExtra{VanityData: pe.VanityData, Validators: vals, CommittedSeal: [][]byte{}})
	must(err)

	db := rawdb.NewMemoryDatabase()
	genesis.MustCommit(db)
	keyOf := map[common.Address]*ecdsa.PrivateKey{}
	backs := map[common.Address]*istanbulBackend.Backend{}
	for _, k := range keys {
		ad := crypto.PubkeyToAddress(k.PublicKey)
		keyOf[ad] = k
		backs[ad] = mkEngine(k, cc)
	}
	sender := keys[0]
	from := crypto.PubkeyToAddress(sender.PublicKey)
	signer := types.NewEIP155Signer(cc.ChainID)
	nonce := uint64(0)
	var contracts []common.Address
	id := uint64(0)
	mk := func(to *common.Address, gas uint64, data []byte) *types.Transaction {
		tx := types.NewTransaction(nonce, common.Address{}, big.NewInt(0), gas, big.NewInt(0), data)
		if to != nil {
			tx = types.NewTransaction(nonce, *to, big.NewInt(0), gas, big.NewInt(0), data)
		} else {
			tx = types.NewContractCreation(nonce, big.NewInt(0), gas, big.NewInt(0), data)
		}
		nonce++
		s, err := types.SignTx(tx, signer, sender)
		must(err)
		return s
	}
	f, err := os.Create(a[3])
	must(err)
	w := bufio.NewWriterSize(f, 1<<20)
	eng := fakeBFT{ethash.NewFaker()}
	done := 0
	const chunk = 200
	for done < n {
		c := chunk
		if n-done < c {
			c = n - done
		}
		base := done
		blocks, _ := core.GenerateChain(cc, parent, eng, db, c, func(i int, b *core.BlockGen) {
			num := base + i + 1 // 1-based index within the tail
			bn := b.Number().Uint64()
			prop := vals[int(bn)%len(vals)]
			b.SetCoinbase(prop)
			b.SetExtra(extra)
			empty := true
			switch mode {
			case "state":
				if num == 1 {
					b.AddTx(mk(nil, 400000, initCode(fillerRuntime)))
					contracts = append(contracts, crypto.CreateAddress(from, nonce-1))
				} else {
					b.AddTx(mk(&contracts[0], 3900000, nil))
				}
				empty = false
			case "bulk":
				// one transaction of 62,000 non-zero bytes per block (txnSizeLimit is 64 KB): ~62 KB of block body, 10 s apart
				data := make([]byte, 62000)
				for k := range data {
					data[k] = byte(1 + (k*7+num*13)%255)
				}
				b.AddTx(mk(&common.Address{19: 0xbe, 18: 0xef}, 4300000, data))
				empty = false
			case "logs":
				if num == 1 {
					for k := 0; k < 2; k++ {
						b.AddTx(mk(nil, 200000, initCode(emitRuntime)))
						contracts = append(contracts, crypto.CreateAddress(from, nonce-1))
					}
					empty = false
				} else if num%29 == 0 {
					for k := 0; k < 3; k++ {
						data := common.LeftPadBytes(new(big.Int).SetUint64(id%7).Bytes(), 32)
						id++
						b.AddTx(mk(&contracts[int(id)%2], 100000, data))
					}
					empty = false
				}
			}
			if empty {
				b.OffsetTime(50) // 60 s after the parent (empty block period)
			}
		})
		// seal: 3 commit seals, the hash must not change
		for _, blk := range blocks {
			hd := blk.Header()
			bn := hd.Number.Uint64()
			vl := vals
			be := backs[vl[int(bn)%len(vl)]]
			if be == nil {
				be = backs[crypto.PubkeyToAddress(keys[0].PublicKey)]
			}
			e := be.EngineForBlockNumber(hd.Number)
			var seals [][]byte
			for j := 0; j < 3; j++ {
				v := vl[(int(bn)+j)%len(vl)]
				s, err := crypto.Sign(qbftengine.PrepareCommittedSeal(hd, 0), keyOf[v])
				must(err)
				seals = append(seals, s)
			}
			good := types.CopyHeader(hd)
			must(e.CommitHeader(good, seals, big.NewInt(0)))
			sealed := blk.WithSeal(good)
			if sealed.Hash() != blk.Hash() {
				must(fmt.Errorf("block %d hash changed by sealing: %s -> %s", bn, blk.Hash().Hex(), sealed.Hash().Hex()))
			}
			enc, err := rlp.EncodeToBytes(sealed)
			must(err)
			_, err = w.Write(enc)
			must(err)
			parent = sealed
		}
		done += c
		if done%2000 == 0 || done == n {
			fmt.Fprintf(os.Stderr, "%d blocks, head %d\n", done, parent.NumberU64())
		}
	}
	must(w.Flush())
	must(f.Close())
	fmt.Fprintf(os.Stderr, "contracts %v from %s head %d %s time %d\n", contracts, from.Hex(), parent.NumberU64(), parent.Hash().Hex(), parent.Time())
	_ = hex.EncodeToString
}

package main

// istanbuloracle net-server
//
// Hosts real GoQuorum validators (istanbul Backend + core.BlockChain + a miner loop that
// builds, seals and imports blocks like the Go miner worker does) inside one process, as one
// part of a mixed Go/Rust validator network. All traffic between nodes goes through the
// driver (the Rust test): the p2p wire messages the Go backend sends to a peer
// (eth.Peer.SendConsensus / SendQBFTConsensus over a p2p MsgPipe) are written to stdout, and
// messages for a Go node are delivered to Backend.HandleMsg.
//
// stdin lines (JSON):
//   {"cmd":"init","genesis":<genesis json>,"keys":[hex...]}                 -> {"ev":"ready"}
//   {"cmd":"op","id":N,"node":I,"op":"msg","from":addr,"code":C,"payload":hex}
//        -> {"ev":"reply","id":N,"handled":bool,"err":"..."}
//   {"cmd":"op","id":N,"node":I,"op":"propose"|"discard","addr":addr,"auth":bool}
//   {"cmd":"op","id":N,"node":I,"op":"snapshot","number":H} -> {"ev":"reply","id":N,"json":...}
//   {"cmd":"op","id":N,"node":I,"op":"stop"}                -> the node stops (a crashed validator)
//   {"cmd":"op","id":N,"node":I,"op":"head"}                -> {"ev":"reply","number":..,"hash":..}
//   {"cmd":"op","id":N,"node":I,"op":"insert","payload":hex rlp block}   (block propagation)
//   {"cmd":"op","id":N,"node":I,"op":"block","number":H}    -> {"ev":"reply","rlp":hex,"author":addr}
// stdout events:
//   {"ev":"msg","from":addr,"to":addr,"code":C,"payload":hex}   (wire message to a peer)
//   {"ev":"head","node":I,"number":N,"hash":h,"author":addr,"qbft":bool}   (block imported)

import (
	"bufio"
	"bytes"
	"context"
	"crypto/ecdsa"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io/ioutil"
	"math/big"
	"os"
	"sync"
	"time"

	ethereum "github.com/ethereum/go-ethereum"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus"
	istanbulcommon "github.com/ethereum/go-ethereum/consensus/istanbul/common"
	istanbulBackend "github.com/ethereum/go-ethereum/consensus/istanbul/backend"
	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/core/vm"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/eth/ethconfig"
	"github.com/ethereum/go-ethereum/log"
	"github.com/ethereum/go-ethereum/node"
	"github.com/ethereum/go-ethereum/p2p"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/ethereum/go-ethereum/trie"
	"github.com/ethereum/go-ethereum/rpc"
)

// chainCaller is the bind.ContractCaller of the validator contract binding: what Go gets from
// ethclient over the node's own RPC (`eth_call` at a block), served from the chain directly.
type chainCaller struct{ chain *core.BlockChain }

func (c *chainCaller) header(bn *big.Int) (*types.Header, error) {
	var h *types.Header
	if bn == nil {
		h = c.chain.CurrentHeader()
	} else {
		h = c.chain.GetHeaderByNumber(bn.Uint64())
	}
	if h == nil {
		return nil, fmt.Errorf("header not found")
	}
	return h, nil
}

func (c *chainCaller) CodeAt(ctx context.Context, contract common.Address, bn *big.Int) ([]byte, error) {
	h, err := c.header(bn)
	if err != nil {
		return nil, err
	}
	st, _, err := c.chain.StateAt(h.Root)
	if err != nil {
		return nil, err
	}
	return st.GetCode(contract), nil
}

func (c *chainCaller) CallContract(ctx context.Context, call ethereum.CallMsg, bn *big.Int) ([]byte, error) {
	h, err := c.header(bn)
	if err != nil {
		return nil, err
	}
	st, _, err := c.chain.StateAt(h.Root)
	if err != nil {
		return nil, err
	}
	blockCtx := core.NewEVMBlockContext(h, c.chain, nil)
	txCtx := vm.TxContext{Origin: call.From, GasPrice: new(big.Int)}
	evm := vm.NewEVM(blockCtx, txCtx, st, st, c.chain.Config(), vm.Config{})
	ret, _, err := evm.StaticCall(vm.AccountRef(call.From), *call.To, call.Data, 50000000)
	return ret, err
}

type netReq struct {
	Cmd     string   `json:"cmd"`
	ID      int      `json:"id"`
	Genesis json.RawMessage `json:"genesis"`
	Keys    []string `json:"keys"`
	NoMine  bool     `json:"nomine"`
	Time    uint64   `json:"time"`
	Empty   bool     `json:"empty"`
	Node    int      `json:"node"`
	Op      string   `json:"op"`
	From    string   `json:"from"`
	Code    uint64   `json:"code"`
	Payload string   `json:"payload"`
	Addr    string   `json:"addr"`
	Auth    bool     `json:"auth"`
	Number  uint64   `json:"number"`
	Txs     int      `json:"txs"`
}

type netOut struct {
	mu  sync.Mutex
	enc *json.Encoder
}

func (o *netOut) emit(v interface{}) {
	o.mu.Lock()
	defer o.mu.Unlock()
	must(o.enc.Encode(v))
}

type netNode struct {
	idx   int
	key   *ecdsa.PrivateKey
	addr  common.Address
	sb    *istanbulBackend.Backend
	api   *istanbulBackend.API
	chain *core.BlockChain
	out   *netOut

	insMu    sync.Mutex
	headCh   chan struct{}
	quit     chan struct{}
	stopOnce sync.Once
	pipesMu  sync.Mutex
	pipes    map[common.Address]*p2p.MsgPipeRW
}

type netPeer struct {
	rw *p2p.MsgPipeRW
}

func (p *netPeer) Send(msgcode uint64, data interface{}) error { return p2p.Send(p.rw, msgcode, data) }

// the bodies of eth.Peer.SendConsensus and eth.Peer.SendQBFTConsensus
func (p *netPeer) SendConsensus(msgcode uint64, data interface{}) error {
	return p2p.Send(p.rw, msgcode, data)
}
func (p *netPeer) SendQBFTConsensus(msgcode uint64, payload []byte) error {
	return p2p.SendWithNoEncoding(p.rw, msgcode, payload)
}

func (n *netNode) peerFor(to common.Address) *netPeer {
	n.pipesMu.Lock()
	defer n.pipesMu.Unlock()
	if rw, ok := n.pipes[to]; ok {
		return &netPeer{rw}
	}
	a, b := p2p.MsgPipe()
	n.pipes[to] = a
	go func() {
		for {
			msg, err := b.ReadMsg()
			if err != nil {
				return
			}
			payload, _ := ioutil.ReadAll(msg.Payload)
			n.out.emit(map[string]interface{}{"ev": "msg", "from": n.addr.Hex(), "to": to.Hex(), "code": msg.Code, "payload": hex.EncodeToString(payload)})
		}
	}()
	return &netPeer{a}
}

func (n *netNode) Enqueue(id string, block *types.Block) { go n.insert(block) }

func (n *netNode) FindPeers(targets map[common.Address]bool) map[common.Address]consensus.Peer {
	ps := make(map[common.Address]consensus.Peer)
	for a := range targets {
		ps[a] = n.peerFor(a)
	}
	return ps
}

func (n *netNode) insert(block *types.Block) {
	n.insMu.Lock()
	defer n.insMu.Unlock()
	select {
	case <-n.quit:
		return
	default:
	}
	before := n.chain.CurrentBlock().NumberU64()
	if _, err := n.chain.InsertChain(types.Blocks{block}); err != nil {
		n.out.emit(map[string]interface{}{"ev": "err", "node": n.idx, "what": "insert", "number": block.NumberU64(), "err": err.Error()})
		return
	}
	cur := n.chain.CurrentBlock()
	if cur.NumberU64() == before {
		return
	}
	// Refresh the snapshot cache for the new head before announcing it: the first call
	// applies the new header on top of the cached snapshot, the second hits the cache and
	// applies the validator-contract transition at this block, so the consensus core and
	// every miner see the same validator set for the next block.
	if bn := rpc.BlockNumber(cur.NumberU64()); bn >= 0 {
		_, _ = n.api.GetSnapshot(&bn)
		_, _ = n.api.GetSnapshot(&bn)
	}
	n.sb.NewChainHead()
	author, _ := n.sb.Author(cur.Header())
	n.out.emit(map[string]interface{}{"ev": "head", "node": n.idx, "number": cur.NumberU64(), "hash": cur.Hash().Hex(), "author": author.Hex(), "qbft": n.sb.IsQBFTConsensusAt(cur.Number())})
	select {
	case n.headCh <- struct{}{}:
	default:
	}
}

func (n *netNode) stop() {
	n.stopOnce.Do(func() {
		close(n.quit)
		n.sb.Stop()
	})
}

// mine is the miner worker: for every new head build the next block, seal it and import it.
func (n *netNode) mine() {
	var stopSeal chan struct{}
	for {
		parent := n.chain.CurrentBlock()
		header := &types.Header{
			ParentHash: parent.Hash(),
			Number:     new(big.Int).Add(parent.Number(), common.Big1),
			GasLimit:   core.CalcGasLimit(parent, parent.GasLimit(), parent.GasLimit(), parent.GasLimit()),
			Difficulty: istanbulcommon.DefaultDifficulty,
		}
		header.Time = parent.Time() + 1
		if err := n.sb.Prepare(n.chain, header); err == nil {
			st, _, err := n.chain.StateAt(parent.Root())
			if err == nil {
				if block, err := n.sb.FinalizeAndAssemble(n.chain, header, st, nil, nil, nil); err == nil {
					stopSeal = make(chan struct{})
					results := make(chan *types.Block, 1)
					if err := n.sb.Seal(n.chain, block, results, stopSeal); err == nil {
						go func(stop chan struct{}) {
							select {
							case b := <-results:
								if b != nil {
									n.insert(b)
								}
							case <-stop:
							}
						}(stopSeal)
					}
				}
			}
		}
		select {
		case <-n.headCh:
			if stopSeal != nil {
				close(stopSeal)
			}
		case <-n.quit:
			return
		}
	}
}

func netServer(a []string) {
	log.Root().SetHandler(log.DiscardHandler())
	in := bufio.NewReaderSize(os.Stdin, 1<<24)
	out := &netOut{enc: json.NewEncoder(os.Stdout)}
	var nodes []*netNode
	for {
		line, err := in.ReadBytes('\n')
		if err != nil {
			for _, n := range nodes {
				n.stop()
			}
			return
		}
		var req netReq
		must(json.Unmarshal(line, &req))
		switch req.Cmd {
		case "init":
			for _, k := range req.Keys {
				raw, err := hex.DecodeString(k)
				must(err)
				key, err := crypto.ToECDSA(raw)
				must(err)
				var genesis core.Genesis
				must(json.Unmarshal(req.Genesis, &genesis))
				tmp, err := ioutil.TempDir("", "istanbul-net-node")
				must(err)
				must(os.MkdirAll(tmp+"/geth", 0700))
				must(crypto.SaveECDSA(tmp+"/geth/nodekey", key))
				stack, err := node.New(&node.Config{DataDir: tmp, Name: "geth"})
				must(err)
				cfg := ethconfig.Defaults
				caller := &chainCaller{}
				cfg.Istanbul.Client = caller
				db := rawdb.NewMemoryDatabase()
				eng := ethconfig.CreateConsensusEngine(stack, genesis.Config, &cfg, nil, false, db)
				os.RemoveAll(tmp) // the node key is read; nothing else lives in the scratch directory
				sb := eng.(*istanbulBackend.Backend)
				genesis.MustCommit(db)
				chain, err := core.NewBlockChain(db, nil, genesis.Config, sb, vm.Config{}, nil, nil, nil)
				must(err)
				caller.chain = chain
				n := &netNode{
					idx: len(nodes), key: key, addr: crypto.PubkeyToAddress(key.PublicKey), sb: sb, chain: chain, out: out,
					headCh: make(chan struct{}, 1), quit: make(chan struct{}), pipes: map[common.Address]*p2p.MsgPipeRW{},
				}
				n.api = sb.APIs(chain)[0].Service.(*istanbulBackend.API)
				sb.SetBroadcaster(n)
				must(sb.Start(chain, chain.CurrentBlock, rawdb.HasBadBlock))
				nodes = append(nodes, n)
			}
			if !req.NoMine {
				for _, n := range nodes {
					go n.mine()
				}
			}
			out.emit(map[string]interface{}{"ev": "ready"})
		case "op":
			n := nodes[req.Node]
			reply := map[string]interface{}{"ev": "reply", "id": req.ID}
			switch req.Op {
			case "msg":
				p, err := hex.DecodeString(req.Payload)
				must(err)
				go func(req netReq, p []byte) {
					r := map[string]interface{}{"ev": "reply", "id": req.ID}
					handled, err := n.sb.HandleMsg(common.HexToAddress(req.From), p2p.Msg{Code: req.Code, Size: uint32(len(p)), Payload: bytes.NewReader(p)})
					r["handled"] = handled
					if err != nil {
						r["err"] = err.Error()
					}
					out.emit(r)
				}(req, p)
				continue
			case "propose":
				n.api.Propose(common.HexToAddress(req.Addr), req.Auth)
			case "discard":
				n.api.Discard(common.HexToAddress(req.Addr))
			case "snapshot":
				bn := rpc.BlockNumber(req.Number)
				snap, err := n.api.GetSnapshot(&bn)
				if err != nil {
					reply["err"] = err.Error()
				} else {
					blob, _ := json.Marshal(snap)
					reply["json"] = string(blob)
				}
			case "stop":
				n.stop()
			case "head":
				cur := n.chain.CurrentBlock()
				reply["number"] = cur.NumberU64()
				reply["hash"] = cur.Hash().Hex()
			case "verify":
				// VerifyHeader and Verify (VerifyBlockProposal) of an unsealed child of block
				// req.Number whose time is req.Time: the decisions depend on the clock
				parent := n.chain.GetBlockByNumber(req.Number)
				header := &types.Header{
					ParentHash: parent.Hash(), Number: new(big.Int).Add(parent.Number(), common.Big1), GasLimit: parent.GasLimit(),
					Difficulty: istanbulcommon.DefaultDifficulty, Time: parent.Time() + 1,
				}
				must(n.sb.Prepare(n.chain, header))
				header.Time = req.Time
				reply["now"] = time.Now().UnixNano()
				if err := n.sb.VerifyHeader(n.chain, header, false); err != nil {
					reply["header_err"] = err.Error()
				}
				st, _, err := n.chain.StateAt(parent.Root())
				must(err)
				_ = st
				var txs []*types.Transaction
				for i := 0; i < req.Txs; i++ {
					txs = append(txs, types.NewTransaction(uint64(i), common.Address{1}, big.NewInt(0), 21000, big.NewInt(0), nil))
				}
				block := types.NewBlock(header, txs, nil, nil, new(trie.Trie))
				d, err := n.sb.Verify(block)
				reply["proposal_ns"] = int64(d)
				if err != nil {
					reply["proposal_err"] = err.Error()
				}
			case "insert":
				raw, err := hex.DecodeString(req.Payload)
				must(err)
				var b types.Block
				must(rlp.DecodeBytes(raw, &b))
				n.insert(&b)
			case "block":
				b := n.chain.GetBlockByNumber(req.Number)
				if b == nil {
					reply["err"] = "no such block"
				} else {
					blob, _ := rlp.EncodeToBytes(b)
					reply["rlp"] = hex.EncodeToString(blob)
					author, _ := n.sb.Author(b.Header())
					reply["author"] = author.Hex()
				}
			default:
				reply["err"] = fmt.Sprintf("unknown op %s", req.Op)
			}
			out.emit(reply)
		}
	}
}

var _ = time.Second

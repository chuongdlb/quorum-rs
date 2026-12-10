package main

// istanbuloracle core-server: a line protocol (JSON) that drives the unmodified Go IBFT or
// QBFT core of a set of validators, synchronously, one event at a time (see overlay/). The
// Rust test runs its own cores in lockstep and compares every output and the core state.

import (
	"bufio"
	"crypto/ecdsa"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/big"
	"os"
	"runtime/debug"
	"time"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus"
	"github.com/ethereum/go-ethereum/consensus/istanbul"
	ibftcore "github.com/ethereum/go-ethereum/consensus/istanbul/ibft/core"
	qbftcore "github.com/ethereum/go-ethereum/consensus/istanbul/qbft/core"
	"github.com/ethereum/go-ethereum/consensus/istanbul/validator"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/event"
	"github.com/ethereum/go-ethereum/log"
	"github.com/ethereum/go-ethereum/rlp"
)

type oracleCore interface {
	Start()
	Message(code uint64, payload []byte)
	Request(p istanbul.Proposal)
	Timeout()
	FinalCommitted()
	State() map[string]interface{}
}

type outEvent struct {
	T       string   `json:"t"`
	Code    uint64   `json:"code"`
	Payload string   `json:"payload,omitempty"`
	Hash    string   `json:"hash,omitempty"`
	Seals   []string `json:"seals,omitempty"`
	Round   string   `json:"round,omitempty"`
}

type lockBackend struct {
	key       *ecdsa.PrivateKey
	addr      common.Address
	mux       *event.TypeMux
	vals      []common.Address
	policy    *istanbul.ProposerPolicy
	chain     []*types.Block
	proposers []common.Address
	out       []outEvent
	qbft      bool
}

func (b *lockBackend) Address() common.Address { return b.addr }
func (b *lockBackend) Validators(proposal istanbul.Proposal) istanbul.ValidatorSet {
	return validator.NewSet(b.vals, b.policy)
}
func (b *lockBackend) EventMux() *event.TypeMux { return b.mux }
func (b *lockBackend) Broadcast(valSet istanbul.ValidatorSet, code uint64, payload []byte) error {
	b.out = append(b.out, outEvent{T: "b", Code: code, Payload: hex.EncodeToString(payload)})
	return nil
}
func (b *lockBackend) Gossip(valSet istanbul.ValidatorSet, code uint64, payload []byte) error {
	b.out = append(b.out, outEvent{T: "g", Code: code, Payload: hex.EncodeToString(payload)})
	return nil
}
func (b *lockBackend) Commit(proposal istanbul.Proposal, seals [][]byte, round *big.Int) error {
	e := outEvent{T: "c", Hash: proposal.Hash().Hex(), Round: round.String()}
	for _, s := range seals {
		e.Seals = append(e.Seals, hex.EncodeToString(s))
	}
	b.out = append(b.out, e)
	return nil
}
func (b *lockBackend) Verify(p istanbul.Proposal) (time.Duration, error) {
	if blk, ok := p.(*types.Block); ok {
		if blk.Root()[0] == 0xBD {
			return 0, fmt.Errorf("bad proposal")
		}
		if blk.Root()[0] == 0xFB { // a future block: the core re-treats it after the duration (never in this test)
			return time.Hour, consensus.ErrFutureBlock
		}
	}
	return 0, nil
}
func (b *lockBackend) Sign(data []byte) ([]byte, error) {
	return crypto.Sign(crypto.Keccak256(data), b.key)
}
func (b *lockBackend) SignWithoutHashing(data []byte) ([]byte, error) {
	return crypto.Sign(data, b.key)
}
func (b *lockBackend) CheckSignature(data []byte, address common.Address, sig []byte) error {
	signer, err := istanbul.GetSignatureAddress(data, sig)
	if err != nil {
		return err
	}
	if signer != address {
		return fmt.Errorf("invalid signature")
	}
	return nil
}
func (b *lockBackend) LastProposal() (istanbul.Proposal, common.Address) {
	i := len(b.chain) - 1
	return b.chain[i], b.proposers[i]
}
func (b *lockBackend) HasPropsal(hash common.Hash, number *big.Int) bool {
	for _, blk := range b.chain {
		if blk.Hash() == hash && blk.Number().Cmp(number) == 0 {
			return true
		}
	}
	return false
}
func (b *lockBackend) GetProposer(number uint64) common.Address {
	if number < uint64(len(b.proposers)) {
		return b.proposers[number]
	}
	return common.Address{}
}
func (b *lockBackend) ParentValidators(proposal istanbul.Proposal) istanbul.ValidatorSet {
	return validator.NewSet(b.vals, b.policy)
}
func (b *lockBackend) HasBadProposal(hash common.Hash) bool { return hash[31] < 6 }
func (b *lockBackend) Close() error                        { return nil }
func (b *lockBackend) IsQBFTConsensusAt(*big.Int) bool     { return b.qbft }
func (b *lockBackend) StartQBFTConsensus() error           { return nil }

type lockNode struct {
	b *lockBackend
	c oracleCore
}

type serverReq struct {
	Cmd             string   `json:"cmd"`
	Kind            string   `json:"kind"`
	Keys            []string `json:"keys"`
	RequestTimeout  uint64   `json:"request_timeout"`
	MaxRequestTO    uint64   `json:"max_request_timeout"`
	Policy          uint64   `json:"policy"`
	Ceil2Nby3       *uint64  `json:"ceil2nby3"`
	Genesis         string   `json:"genesis"`
	Node            int      `json:"node"`
	Op              string   `json:"op"`
	Code            uint64   `json:"code"`
	Payload         string   `json:"payload"`
	Block           string   `json:"block"`
	Proposer        string   `json:"proposer"`
}

type serverResp struct {
	Out   []outEvent             `json:"out"`
	State map[string]interface{} `json:"state"`
	Panic string                 `json:"panic,omitempty"`
	Err   string                 `json:"err,omitempty"`
}

func decodeBlock(h string) *types.Block {
	raw, err := hex.DecodeString(h)
	must(err)
	var blk types.Block
	must(rlp.DecodeBytes(raw, &blk))
	return &blk
}

func coreServer(a []string) {
	log.Root().SetHandler(log.DiscardHandler())
	in := bufio.NewReaderSize(os.Stdin, 1<<24)
	enc := json.NewEncoder(os.Stdout)
	var nodes []*lockNode
	for {
		line, err := in.ReadBytes('\n')
		if err != nil {
			return
		}
		var req serverReq
		must(json.Unmarshal(line, &req))
		switch req.Cmd {
		case "init":
			nodes = nil
			var addrs []common.Address
			var keys []*ecdsa.PrivateKey
			for _, k := range req.Keys {
				raw, err := hex.DecodeString(k)
				must(err)
				key, err := crypto.ToECDSA(raw)
				must(err)
				keys = append(keys, key)
				addrs = append(addrs, crypto.PubkeyToAddress(key.PublicKey))
			}
			genesis := decodeBlock(req.Genesis)
			var resps []serverResp
			for i, key := range keys {
				policy := istanbul.NewProposerPolicy(istanbul.ProposerPolicyId(req.Policy))
				be := &lockBackend{
					key: key, addr: addrs[i], mux: new(event.TypeMux), vals: addrs, policy: policy,
					chain: []*types.Block{genesis}, proposers: []common.Address{{}}, qbft: req.Kind == "qbft",
				}
				cfg := &istanbul.Config{
					RequestTimeout: req.RequestTimeout, BlockPeriod: 1, Epoch: 30000,
					ProposerPolicy: policy, MaxRequestTimeoutSeconds: req.MaxRequestTO,
				}
				if req.Ceil2Nby3 != nil {
					cfg.Ceil2Nby3Block = new(big.Int).SetUint64(*req.Ceil2Nby3)
				}
				n := &lockNode{b: be}
				if req.Kind == "qbft" {
					n.c = qbftcore.NewOracle(qbftcore.New(be, cfg))
				} else {
					n.c = ibftcore.NewOracle(ibftcore.New(be, cfg))
				}
				nodes = append(nodes, n)
				resps = append(resps, run(n, func() { n.c.Start() }))
			}
			must(enc.Encode(resps))
		case "op":
			n := nodes[req.Node]
			resp := run(n, func() {
				switch req.Op {
				case "msg":
					p, err := hex.DecodeString(req.Payload)
					must(err)
					n.c.Message(req.Code, p)
				case "request":
					n.c.Request(decodeBlock(req.Block))
				case "timeout":
					n.c.Timeout()
				case "advance":
					blk := decodeBlock(req.Block)
					last := n.b.chain[len(n.b.chain)-1]
					if blk.NumberU64() != last.NumberU64()+1 {
						panic(fmt.Sprintf("advance: block %d after %d", blk.NumberU64(), last.NumberU64()))
					}
					n.b.chain = append(n.b.chain, blk)
					n.b.proposers = append(n.b.proposers, common.HexToAddress(req.Proposer))
					n.c.FinalCommitted()
				default:
					panic("unknown op " + req.Op)
				}
			})
			must(enc.Encode(resp))
		default:
			must(fmt.Errorf("unknown cmd %q", req.Cmd))
		}
	}
}

func run(n *lockNode, f func()) (resp serverResp) {
	n.b.out = nil
	defer func() {
		if r := recover(); r != nil {
			resp.Panic = fmt.Sprint(r)
			if os.Getenv("ORACLE_TRACE") != "" {
				fmt.Fprintln(os.Stderr, string(debug.Stack()))
			}
		}
		resp.Out = n.b.out
		if resp.Out == nil {
			resp.Out = []outEvent{}
		}
		func() {
			defer func() { recover() }()
			resp.State = n.c.State()
		}()
	}()
	f()
	return
}

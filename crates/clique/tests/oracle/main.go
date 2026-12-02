// cliqueoracle drives the real GoQuorum clique engine so the Rust port can be compared with it.
//
//	cliqueoracle gen <seed> <signers> <accounts> <steps> <epoch> <period>
//	    builds a random clique chain with the Go engine, one JSON document on stdout:
//	    every attempted header (RLP), the verification error Go reported, the voting
//	    snapshot JSON after each accepted header, and the `clique-<hash>` database entries.
//	cliqueoracle chain <chaindata> <ancient> <height>...
//	    opens a Go chaindata directory (writable: use a copy) with the clique engine and prints
//	    the voting snapshot JSON (Go json.Marshal) at the requested heights.
package main

import (
	"bytes"
	"crypto/ecdsa"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/big"
	"math/rand"
	"os"
	"sort"
	"strconv"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus/clique"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/ethdb"
	"github.com/ethereum/go-ethereum/params"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/ethereum/go-ethereum/rpc"
)

// memChain is a header-only ChainHeaderReader.
type memChain struct {
	cfg    *params.ChainConfig
	byHash map[common.Hash]*types.Header
	byNum  map[uint64]*types.Header
	head   *types.Header
}

func (c *memChain) Config() *params.ChainConfig  { return c.cfg }
func (c *memChain) CurrentHeader() *types.Header { return c.head }
func (c *memChain) GetHeader(hash common.Hash, number uint64) *types.Header {
	if h := c.byHash[hash]; h != nil && h.Number.Uint64() == number {
		return h
	}
	return nil
}
func (c *memChain) GetHeaderByNumber(number uint64) *types.Header { return c.byNum[number] }
func (c *memChain) GetHeaderByHash(hash common.Hash) *types.Header { return c.byHash[hash] }
func (c *memChain) insert(h *types.Header) {
	c.byHash[h.Hash()] = h
	c.byNum[h.Number.Uint64()] = h
	c.head = h
}

// diskChain is a ChainHeaderReader over a Go chaindata (the freezer included).
type diskChain struct {
	cfg *params.ChainConfig
	db  ethdb.Database
}

func (c *diskChain) Config() *params.ChainConfig { return c.cfg }
func (c *diskChain) CurrentHeader() *types.Header {
	return c.GetHeaderByHash(rawdb.ReadHeadHeaderHash(c.db))
}
func (c *diskChain) GetHeader(hash common.Hash, number uint64) *types.Header {
	return rawdb.ReadHeader(c.db, hash, number)
}
func (c *diskChain) GetHeaderByNumber(number uint64) *types.Header {
	hash := rawdb.ReadCanonicalHash(c.db, number)
	if hash == (common.Hash{}) {
		return nil
	}
	return rawdb.ReadHeader(c.db, hash, number)
}
func (c *diskChain) GetHeaderByHash(hash common.Hash) *types.Header {
	n := rawdb.ReadHeaderNumber(c.db, hash)
	if n == nil {
		return nil
	}
	return rawdb.ReadHeader(c.db, hash, *n)
}

type step struct {
	Header   string `json:"header"`
	Err      string `json:"err"`
	Snap     string `json:"snap"`
	SealHash string `json:"sealhash"`
	Author   string `json:"author"`
	AuthErr  string `json:"autherr"`
}

type genOut struct {
	Epoch   uint64            `json:"epoch"`
	Period  uint64            `json:"period"`
	Genesis string            `json:"genesis"`
	Steps   []step            `json:"steps"`
	DB      map[string]string `json:"db"`
	// API results (json.Marshal text, or "error: ..." / "marshal error: ...")
	Status      string `json:"status"`
	StatusRange string `json:"status_range"`
	Signers     string `json:"signers"`
	Proposals   string `json:"proposals"`
	Addrs       []string `json:"addrs"` // the first three accounts
}

func apiJSON(v interface{}, err error) string {
	if err != nil {
		return "error: " + err.Error()
	}
	blob, merr := json.Marshal(v)
	if merr != nil {
		return "marshal error: " + merr.Error()
	}
	return string(blob)
}

func keyFor(seed int64, i int) *ecdsa.PrivateKey {
	var b [16]byte
	binary.BigEndian.PutUint64(b[:], uint64(seed))
	binary.BigEndian.PutUint64(b[8:], uint64(i)+1)
	k, err := crypto.ToECDSA(crypto.Keccak256(b[:]))
	if err != nil {
		panic(err)
	}
	return k
}

func sortedSigners(m map[common.Address]struct{}) []common.Address {
	out := make([]common.Address, 0, len(m))
	for a := range m {
		out = append(out, a)
	}
	sort.Slice(out, func(i, j int) bool { return bytes.Compare(out[i][:], out[j][:]) < 0 })
	return out
}

func errStr(err error) string {
	if err == nil {
		return ""
	}
	return err.Error()
}

func gen(args []string) {
	seed, _ := strconv.ParseInt(args[0], 10, 64)
	nsigners, _ := strconv.Atoi(args[1])
	naccounts, _ := strconv.Atoi(args[2])
	steps, _ := strconv.Atoi(args[3])
	epoch, _ := strconv.ParseUint(args[4], 10, 64)
	period, _ := strconv.ParseUint(args[5], 10, 64)
	rng := rand.New(rand.NewSource(seed))

	keys := make([]*ecdsa.PrivateKey, naccounts)
	addrs := make([]common.Address, naccounts)
	byAddr := map[common.Address]*ecdsa.PrivateKey{}
	for i := range keys {
		keys[i] = keyFor(seed, i)
		addrs[i] = crypto.PubkeyToAddress(keys[i].PublicKey)
		byAddr[addrs[i]] = keys[i]
	}
	initial := append([]common.Address(nil), addrs[:nsigners]...)
	sort.Slice(initial, func(i, j int) bool { return bytes.Compare(initial[i][:], initial[j][:]) < 0 })

	genesis := &types.Header{
		Number:     big.NewInt(0),
		Time:       1_600_000_000,
		Difficulty: big.NewInt(131072),
		GasLimit:   4712388,
		UncleHash:  types.CalcUncleHash(nil),
		Extra:      make([]byte, 32+20*len(initial)+65),
	}
	for i, a := range initial {
		copy(genesis.Extra[32+20*i:], a[:])
	}
	cfg := *params.TestChainConfig
	cc := &params.CliqueConfig{Period: period, Epoch: epoch}
	cfg.Clique = cc
	chain := &memChain{cfg: &cfg, byHash: map[common.Hash]*types.Header{}, byNum: map[uint64]*types.Header{}}
	chain.insert(genesis)

	db := rawdb.NewMemoryDatabase()
	engine := clique.New(cc, db)
	api := engine.APIs(chain)[0].Service.(*clique.API)
	ep := epoch
	if ep == 0 {
		ep = 30000
	}

	out := genOut{Epoch: epoch, Period: period, DB: map[string]string{}}
	genesisRLP, _ := rlp.EncodeToBytes(genesis)
	out.Genesis = hex.EncodeToString(genesisRLP)

	for n := 0; n < steps; n++ {
		parent := chain.head
		number := parent.Number.Uint64() + 1
		snap, err := api.GetSnapshotAtHash(parent.Hash())
		if err != nil {
			panic(err)
		}
		signers := sortedSigners(snap.Signers)
		limit := uint64(len(signers)/2 + 1)

		// signer choice: mostly a valid one, sometimes anyone
		var signer common.Address
		var valid []common.Address
		for _, s := range signers {
			recent := false
			for seen, r := range snap.Recents {
				if r == s && !(number >= limit && seen == number-limit) {
					recent = true
				}
			}
			if !recent {
				valid = append(valid, s)
			}
		}
		if len(valid) > 0 && rng.Intn(100) < 90 {
			signer = valid[rng.Intn(len(valid))]
		} else {
			signer = addrs[rng.Intn(naccounts)]
		}

		h := &types.Header{
			ParentHash: parent.Hash(),
			Number:     new(big.Int).SetUint64(number),
			Time:       parent.Time + period + uint64(rng.Intn(3)),
			GasLimit:   4712388,
			GasUsed:    uint64(rng.Intn(1000)),
			UncleHash:  types.CalcUncleHash(nil),
		}
		if rng.Intn(100) == 0 {
			h.Time = parent.Time // may violate the period
		}
		if rng.Intn(100) < 2 {
			h.UncleHash = common.Hash{1}
		}
		if rng.Intn(100) < 1 {
			h.MixDigest = common.Hash{2}
		}
		// vote
		switch r := rng.Intn(100); {
		case r < 35:
			h.Coinbase = addrs[rng.Intn(naccounts)]
			if rng.Intn(2) == 0 {
				copy(h.Nonce[:], bytes.Repeat([]byte{0xff}, 8))
			}
		case r < 38:
			h.Coinbase = addrs[rng.Intn(naccounts)]
			h.Nonce = types.BlockNonce{0, 0, 0, 0, 0, 0, 0, 1} // invalid nonce
		}
		// difficulty by turn
		offset := 0
		for offset < len(signers) && signers[offset] != signer {
			offset++
		}
		inturn := len(signers) > 0 && number%uint64(len(signers)) == uint64(offset)
		if inturn {
			h.Difficulty = big.NewInt(2)
		} else {
			h.Difficulty = big.NewInt(1)
		}
		if rng.Intn(100) < 3 {
			h.Difficulty = big.NewInt(int64(rng.Intn(4)))
		}
		// extra
		h.Extra = make([]byte, 32, 32+20*len(signers)+65)
		binary.BigEndian.PutUint64(h.Extra, number)
		if number%ep == 0 {
			h.Coinbase = common.Address{}
			h.Nonce = types.BlockNonce{}
			list := signers
			if rng.Intn(100) < 4 && len(list) > 0 {
				list = list[1:] // wrong checkpoint list
			}
			for _, s := range list {
				h.Extra = append(h.Extra, s[:]...)
			}
		}
		h.Extra = append(h.Extra, make([]byte, 65)...)
		sig, err := crypto.Sign(clique.SealHash(h).Bytes(), byAddr[signer])
		if err != nil {
			panic(err)
		}
		copy(h.Extra[len(h.Extra)-65:], sig)

		raw, _ := rlp.EncodeToBytes(h)
		st := step{Header: hex.EncodeToString(raw), SealHash: clique.SealHash(h).Hex()}
		verr := engine.VerifyHeader(chain, h, true)
		st.Err = errStr(verr)
		author, aerr := engine.Author(h)
		st.AuthErr = errStr(aerr)
		if aerr == nil {
			st.Author = author.Hex()
		}
		if verr == nil {
			chain.insert(h)
			s, err := api.GetSnapshotAtHash(h.Hash())
			if err != nil {
				panic(err)
			}
			blob, _ := json.Marshal(s)
			st.Snap = string(blob)
		}
		out.Steps = append(out.Steps, st)
	}
	it := db.NewIterator([]byte("clique-"), nil)
	for it.Next() {
		out.DB[hex.EncodeToString(it.Key())] = hex.EncodeToString(it.Value())
	}
	it.Release()
	// API results at the final head
	st, err := api.Status(nil, nil)
	out.Status = apiJSON(st, err)
	from, to := rpc.BlockNumber(1), rpc.BlockNumber(chain.head.Number.Uint64()/2)
	st, err = api.Status(&from, &to)
	out.StatusRange = apiJSON(st, err)
	sg, err := api.GetSigners(nil)
	out.Signers = apiJSON(sg, err)
	api.Propose(addrs[0], true)
	api.Propose(addrs[1], false)
	api.Propose(addrs[2], true)
	api.Discard(addrs[2])
	out.Proposals = apiJSON(api.Proposals(), nil)
	for _, a := range addrs[:3] {
		out.Addrs = append(out.Addrs, a.Hex())
	}
	blob, _ := json.Marshal(out)
	os.Stdout.Write(blob)
}

func chainCmd(args []string) {
	db, err := rawdb.NewLevelDBDatabaseWithFreezer(args[0], 64, 64, args[1], "", false)
	if err != nil {
		fmt.Fprintln(os.Stderr, "open:", err)
		os.Exit(1)
	}
	defer db.Close()
	genesisHash := rawdb.ReadCanonicalHash(db, 0)
	cfg := rawdb.ReadChainConfig(db, genesisHash)
	if cfg == nil || cfg.Clique == nil {
		fmt.Fprintln(os.Stderr, "no clique config in the database")
		os.Exit(1)
	}
	chain := &diskChain{cfg: cfg, db: db}
	engine := clique.New(cfg.Clique, db)
	api := engine.APIs(chain)[0].Service.(*clique.API)
	res := map[string]string{}
	for _, a := range args[2:] {
		n, _ := strconv.ParseInt(a, 10, 64)
		bn := rpc.BlockNumber(n)
		snap, err := api.GetSnapshot(&bn)
		if err != nil {
			res[a] = "error: " + err.Error()
			continue
		}
		blob, _ := json.Marshal(snap)
		res[a] = string(blob)
	}
	blob, _ := json.Marshal(res)
	os.Stdout.Write(blob)
}

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: cliqueoracle gen|chain ...")
		os.Exit(2)
	}
	switch os.Args[1] {
	case "gen":
		gen(os.Args[2:])
	case "chain":
		chainCmd(os.Args[2:])
	default:
		fmt.Fprintln(os.Stderr, "unknown command")
		os.Exit(2)
	}
}

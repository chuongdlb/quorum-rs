// istanbuloracle drives the real GoQuorum istanbul packages so the Rust port can be compared
// with them.
//
//	istanbuloracle msgs <seed> <count>
//	    one JSON document with, for every message type of ibft and qbft, valid encodings and
//	    the signing payloads Go computes.
//	istanbuloracle redecode <kind> <hex>
//	    decodes the bytes with the Go decoder of the given message kind and prints the re-encoded
//	    bytes and the signing payload, or "error: <text>".
package main

import (
	"encoding/hex"
	"encoding/json"
	"fmt"
	"math/big"
	"math/rand"
	"os"
	"strconv"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus/istanbul"
	ibfttypes "github.com/ethereum/go-ethereum/consensus/istanbul/ibft/types"
	qbfttypes "github.com/ethereum/go-ethereum/consensus/istanbul/qbft/types"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/ethereum/go-ethereum/trie"
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func hx(b []byte) string { return hex.EncodeToString(b) }

type vec struct {
	Kind    string `json:"kind"`
	RLP     string `json:"rlp"`
	Signing string `json:"signing,omitempty"`
}

func randBytes(r *rand.Rand, n int) []byte {
	b := make([]byte, n)
	r.Read(b)
	return b
}

func randHash(r *rand.Rand) common.Hash { return common.BytesToHash(randBytes(r, 32)) }

func randAddr(r *rand.Rand) common.Address { return common.BytesToAddress(randBytes(r, 20)) }

func randBig(r *rand.Rand) *big.Int {
	switch r.Intn(4) {
	case 0:
		return new(big.Int)
	case 1:
		return big.NewInt(int64(r.Intn(300)))
	case 2:
		return new(big.Int).SetUint64(r.Uint64())
	default:
		return new(big.Int).SetBytes(randBytes(r, 1+r.Intn(32)))
	}
}

func randBlock(r *rand.Rand) *types.Block {
	h := &types.Header{
		ParentHash:  randHash(r),
		UncleHash:   types.EmptyUncleHash,
		Coinbase:    randAddr(r),
		Root:        randHash(r),
		TxHash:      types.EmptyRootHash,
		ReceiptHash: types.EmptyRootHash,
		Difficulty:  big.NewInt(1),
		Number:      new(big.Int).SetUint64(uint64(r.Intn(1 << 20))),
		GasLimit:    r.Uint64() >> 8,
		GasUsed:     r.Uint64() >> 20,
		Time:        r.Uint64() >> 20,
		Extra:       randBytes(r, r.Intn(80)),
		MixDigest:   randHash(r),
	}
	var txs []*types.Transaction
	for i := 0; i < r.Intn(3); i++ {
		txs = append(txs, types.NewTransaction(r.Uint64()>>10, randAddr(r), big.NewInt(r.Int63()), r.Uint64()>>40, big.NewInt(r.Int63()>>20), randBytes(r, r.Intn(40))))
	}
	return types.NewBlock(h, txs, nil, nil, trie.NewStackTrie(nil))
}

func enc(v interface{}) []byte {
	b, err := rlp.EncodeToBytes(v)
	must(err)
	return b
}

func genMsgs(seed int64, count int) []vec {
	r := rand.New(rand.NewSource(seed))
	var out []vec
	for i := 0; i < count; i++ {
		view := &istanbul.View{Round: randBig(r), Sequence: randBig(r)}
		out = append(out, vec{Kind: "view", RLP: hx(enc(view))})
		out = append(out, vec{Kind: "subject", RLP: hx(enc(&istanbul.Subject{View: view, Digest: randHash(r)}))})
		blk := randBlock(r)
		out = append(out, vec{Kind: "preprepare", RLP: hx(enc(&istanbul.Preprepare{View: view, Proposal: blk}))})

		// ibft envelope
		m := &ibfttypes.Message{Code: uint64(r.Intn(4)), Msg: randBytes(r, r.Intn(100)), Address: randAddr(r), Signature: randBytes(r, r.Intn(70)), CommittedSeal: randBytes(r, r.Intn(70))}
		p, err := m.Payload()
		must(err)
		pn, err := m.PayloadNoSig()
		must(err)
		out = append(out, vec{Kind: "ibft-message", RLP: hx(p), Signing: hx(pn)})

		// qbft
		seq, round := randBig(r), randBig(r)
		digest := randHash(r)
		prep := qbfttypes.NewPrepare(seq, round, digest)
		prep.SetSignature(randBytes(r, r.Intn(70)))
		sp, err := prep.EncodePayloadForSigning()
		must(err)
		out = append(out, vec{Kind: "qbft-prepare", RLP: hx(enc(prep)), Signing: hx(sp)})

		com := qbfttypes.NewCommit(seq, round, digest, randBytes(r, r.Intn(70)))
		com.SetSignature(randBytes(r, r.Intn(70)))
		sc, err := com.EncodePayloadForSigning()
		must(err)
		out = append(out, vec{Kind: "qbft-commit", RLP: hx(enc(com)), Signing: hx(sc)})

		pp := qbfttypes.NewPreprepare(seq, round, blk)
		pp.SetSignature(randBytes(r, r.Intn(70)))
		if r.Intn(2) == 0 {
			for j := 0; j < r.Intn(3); j++ {
				rc := qbfttypes.NewRoundChange(randBig(r), randBig(r), randBig(r), randBlock(r)).SignedRoundChangePayload
				rc.SetSignature(randBytes(r, r.Intn(70)))
				pp.JustificationRoundChanges = append(pp.JustificationRoundChanges, &rc)
			}
			for j := 0; j < r.Intn(3); j++ {
				q := qbfttypes.NewPrepare(randBig(r), randBig(r), randHash(r))
				q.SetSignature(randBytes(r, r.Intn(70)))
				pp.JustificationPrepares = append(pp.JustificationPrepares, q)
			}
		}
		spp, err := pp.EncodePayloadForSigning()
		must(err)
		out = append(out, vec{Kind: "qbft-preprepare", RLP: hx(enc(pp)), Signing: hx(spp)})

		// round change: without / with a prepared block, with / without justification
		var pr *big.Int
		var pb istanbul.Proposal
		switch r.Intn(3) {
		case 1:
			pr, pb = randBig(r), randBlock(r)
		case 2:
			pr = randBig(r) // a prepared round without a block: the payload encodes no prepared
		}
		rc := qbfttypes.NewRoundChange(seq, round, pr, pb)
		rc.SetSignature(randBytes(r, r.Intn(70)))
		if pb != nil && r.Intn(2) == 0 {
			for j := 0; j < 1+r.Intn(3); j++ {
				q := qbfttypes.NewPrepare(randBig(r), randBig(r), randHash(r))
				q.SetSignature(randBytes(r, r.Intn(70)))
				rc.Justification = append(rc.Justification, q)
			}
		}
		src, err := rc.EncodePayloadForSigning()
		must(err)
		out = append(out, vec{Kind: "qbft-roundchange", RLP: hx(enc(rc)), Signing: hx(src)})
		srcp := rc.SignedRoundChangePayload
		out = append(out, vec{Kind: "qbft-signed-roundchange", RLP: hx(enc(&srcp)), Signing: hx(src)})
	}
	return out
}

func redecode(kind string, data []byte) string {
	fail := func(err error) string { return "error: " + err.Error() }
	switch kind {
	case "view":
		var v istanbul.View
		if err := rlp.DecodeBytes(data, &v); err != nil {
			return fail(err)
		}
		return hx(enc(&v))
	case "subject":
		var v istanbul.Subject
		if err := rlp.DecodeBytes(data, &v); err != nil {
			return fail(err)
		}
		return hx(enc(&v))
	case "preprepare":
		var v istanbul.Preprepare
		if err := rlp.DecodeBytes(data, &v); err != nil {
			return fail(err)
		}
		return hx(enc(&v))
	case "ibft-message":
		var m ibfttypes.Message
		if err := m.FromPayload(data, nil); err != nil {
			return fail(err)
		}
		p, _ := m.Payload()
		pn, _ := m.PayloadNoSig()
		return hx(p) + " " + hx(pn)
	case "qbft-prepare", "qbft-commit", "qbft-preprepare", "qbft-roundchange":
		code := map[string]uint64{"qbft-prepare": qbfttypes.PrepareCode, "qbft-commit": qbfttypes.CommitCode, "qbft-preprepare": qbfttypes.PreprepareCode, "qbft-roundchange": qbfttypes.RoundChangeCode}[kind]
		m, err := qbfttypes.Decode(code, data)
		if err != nil {
			// the sentinel hides the cause: report the typed decoder's error as well
			var cause error
			switch code {
			case qbfttypes.PreprepareCode:
				cause = rlp.DecodeBytes(data, new(qbfttypes.Preprepare))
			case qbfttypes.PrepareCode:
				cause = rlp.DecodeBytes(data, new(qbfttypes.Prepare))
			case qbfttypes.CommitCode:
				cause = rlp.DecodeBytes(data, new(qbfttypes.Commit))
			default:
				cause = rlp.DecodeBytes(data, new(qbfttypes.RoundChange))
			}
			return fail(fmt.Errorf("%v: %v", err, cause))
		}
		sp, err := m.EncodePayloadForSigning()
		if err != nil {
			return fail(err)
		}
		return hx(enc(m)) + " " + hx(sp)
	case "qbft-signed-roundchange":
		var p qbfttypes.SignedRoundChangePayload
		if err := rlp.DecodeBytes(data, &p); err != nil {
			return fail(err)
		}
		sp, err := p.EncodePayloadForSigning()
		if err != nil {
			return fail(err)
		}
		return hx(enc(&p)) + " " + hx(sp)
	}
	return "error: unknown kind " + kind
}

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: istanbuloracle <msgs|redecode> ...")
		os.Exit(2)
	}
	a := os.Args[2:]
	switch os.Args[1] {
	case "msgs":
		seed, _ := strconv.ParseInt(a[0], 10, 64)
		count, _ := strconv.Atoi(a[1])
		blob, err := json.Marshal(genMsgs(seed, count))
		must(err)
		os.Stdout.Write(blob)
	case "redecode":
		// reads "<kind> <hex>" lines from stdin, answers one line each
		var kind, h string
		for {
			if _, err := fmt.Scan(&kind, &h); err != nil {
				return
			}
			data, err := hex.DecodeString(h)
			if err != nil {
				fmt.Println("error: bad hex")
				continue
			}
			fmt.Println(redecode(kind, data))
		}
	case "core-server":
		coreServer(a)
	case "net-server":
		netServer(a)
	case "gen":
		gen(a)
	case "chain-verify":
		chainVerify(a)
	case "chain-snaps":
		chainSnaps(a)
	case "chain-headers":
		chainHeaders(a)
	case "chain-config":
		chainConfig(a)
	default:
		fmt.Fprintln(os.Stderr, "unknown command")
		os.Exit(2)
	}
}

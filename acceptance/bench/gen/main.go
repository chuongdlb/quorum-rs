// Command gen produces the fixed inputs of the acceptance workloads using the Go reference
// implementation itself (keys, genesis files with IBFT/QBFT extra-data, presigned transactions
// and the offline clique chain for W4). It is compiled INTO the Go checkout with
// `go run -overlay` (see ../README.md) so it can use the module's internal packages while the
// checkout stays byte-identical. Every output is deterministic: the same flags give the same
// bytes (checked by gen twice + sha256 compare in gen_inputs.sh).
package main

import (
	"bytes"
	"crypto/ecdsa"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"io/ioutil"
	"math/big"
	"os"
	"path/filepath"

	"github.com/ethereum/go-ethereum/accounts/keystore"
	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/consensus/clique"
	"github.com/ethereum/go-ethereum/core"
	"github.com/ethereum/go-ethereum/core/rawdb"
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/google/uuid"
)

const (
	chainID      = 2026
	genesisTime  = 1600000000
	gasLimit     = 0x2FAF080 // 50,000,000
	numSenders   = 10
	numNodes     = 4
	extraVanity  = 32
	extraSeal    = 65
	counterAddrS = "0x000000000000000000000000000000000000c0de"
	heavyAddrS   = "0x000000000000000000000000000000000000beef"
)

// Runtime code of the two fixed contracts (hand-assembled, see bench/README.md for the listing).
//
// COUNTER: calldata of exactly 32 bytes -> returns sload(calldata[0:32]);
// otherwise v = sload(caller)+1; sstore(caller, v); log1(v, topic=caller).
// HEAVY: for i in 0..9: sstore(calldata[0:32]+i, caller).
var (
	counterCode = mustHex("3660201460195733546001018033556000523360206000a1005b6000355460005260206000f3")
	heavyCode   = mustHex("60005b80600a14601757338160003501556001016002565b00")
)

func mustHex(s string) []byte {
	b, err := hex.DecodeString(s)
	if err != nil {
		panic(err)
	}
	return b
}

// keySeed: empty (the default) gives the fixed acceptance keys, so every committed input hash
// stays valid. The AKS/compose bench (acceptance/k8s) passes a random seed generated at deploy
// time, so the keys of a deployed test network exist only inside that deployment.
var keySeed = flag.String("keyseed", "", "secret prefix of every derived key (default: the fixed acceptance keys)")

func key(label string) *ecdsa.PrivateKey {
	k, err := crypto.ToECDSA(crypto.Keccak256([]byte(*keySeed + "quorum-rs-acceptance/" + label)))
	if err != nil {
		panic(err)
	}
	return k
}

func initcode(runtime []byte) []byte {
	l := byte(len(runtime))
	pre := []byte{0x60, l, 0x60, 0x0c, 0x60, 0x00, 0x39, 0x60, l, 0x60, 0x00, 0xf3}
	return append(pre, runtime...)
}

func writeJSON(path string, v interface{}) {
	b, err := json.MarshalIndent(v, "", "  ")
	if err != nil {
		panic(err)
	}
	if err := ioutil.WriteFile(path, append(b, '\n'), 0644); err != nil {
		panic(err)
	}
}

type genesisDoc map[string]interface{}

func baseConfig() map[string]interface{} {
	return map[string]interface{}{
		"chainId":             chainID,
		"homesteadBlock":      0,
		"eip150Block":         0,
		"eip155Block":         0,
		"eip158Block":         0,
		"byzantiumBlock":      0,
		"constantinopleBlock": 0,
		"petersburgBlock":     0,
		"istanbulBlock":       0,
		"isQuorum":            true,
	}
}

func alloc(senders []common.Address, extra ...common.Address) map[string]interface{} {
	a := map[string]interface{}{}
	bal := "0x" + new(big.Int).Exp(big.NewInt(10), big.NewInt(24), nil).Text(16)
	for _, s := range append(senders, extra...) {
		a[s.Hex()] = map[string]string{"balance": bal}
	}
	a[counterAddrS] = map[string]string{"balance": "0x0", "code": "0x" + hex.EncodeToString(counterCode)}
	a[heavyAddrS] = map[string]string{"balance": "0x0", "code": "0x" + hex.EncodeToString(heavyCode)}
	return a
}

// istanbulMixHash is types.IstanbulDigest ("ctical byzantine fault tolerance"), required by IBFT/QBFT.
const istanbulMixHash = "0x63746963616c2062797a616e74696e65206661756c7420746f6c6572616e6365"

func genesis(config map[string]interface{}, extra []byte, difficulty string, al map[string]interface{}) genesisDoc {
	mix := "0x0000000000000000000000000000000000000000000000000000000000000000"
	if config["ibft"] != nil || config["qbft"] != nil {
		mix = istanbulMixHash
	}
	return genesisDoc{
		"config":     config,
		"nonce":      "0x0",
		"timestamp":  fmt.Sprintf("0x%x", genesisTime),
		"extraData":  "0x" + hex.EncodeToString(extra),
		"gasLimit":   fmt.Sprintf("0x%x", gasLimit),
		"difficulty": difficulty,
		"mixHash":    mix,
		"coinbase":   "0x0000000000000000000000000000000000000000",
		"alloc":      al,
		"number":     "0x0",
		"gasUsed":    "0x0",
		"parentHash": "0x0000000000000000000000000000000000000000000000000000000000000000",
	}
}

func cliqueExtra(signer common.Address) []byte {
	e := make([]byte, extraVanity+common.AddressLength+extraSeal)
	copy(e[extraVanity:], signer[:])
	return e
}

func ibftExtra(vals []common.Address) []byte {
	ist := &types.IstanbulExtra{Validators: vals, Seal: []byte{}, CommittedSeal: [][]byte{}}
	payload, err := rlp.EncodeToBytes(&ist)
	if err != nil {
		panic(err)
	}
	return append(make([]byte, types.IstanbulExtraVanity), payload...)
}

func qbftExtra(vals []common.Address) []byte {
	q := &types.QBFTExtra{VanityData: make([]byte, types.IstanbulExtraVanity), Validators: vals, Vote: nil, Round: 0, CommittedSeal: [][]byte{}}
	b, err := rlp.EncodeToBytes(q)
	if err != nil {
		panic(err)
	}
	return b
}

func sortedAddrs(a []common.Address) []common.Address {
	out := append([]common.Address{}, a...)
	for i := range out {
		for j := i + 1; j < len(out); j++ {
			if bytes.Compare(out[j][:], out[i][:]) < 0 {
				out[i], out[j] = out[j], out[i]
			}
		}
	}
	return out
}

type txRecord struct {
	Sender int    `json:"sender"`
	Nonce  uint64 `json:"nonce"`
	Kind   string `json:"kind"`
	Hash   string `json:"hash"`
	Raw    string `json:"raw"`
}

func main() {
	out := flag.String("out", "", "output directory")
	w4blocks := flag.Int("w4blocks", 3000, "blocks in the W4 chain")
	w5perSender := flag.Int("w5txs", 600, "W5/W6 transactions per sender")
	chainName := flag.String("chainname", "chain-w4.gen.rlp", "output file of the clique chain")
	skipSmall := flag.Bool("chainonly", false, "only write the clique chain (used for the 100k-block compat chain)")
	flag.Parse()
	if *out == "" {
		fmt.Fprintln(os.Stderr, "need -out")
		os.Exit(2)
	}
	must(os.MkdirAll(filepath.Join(*out, "keystore"), 0755))

	signer := types.NewEIP155Signer(big.NewInt(chainID))
	counter := common.HexToAddress(counterAddrS)
	heavy := common.HexToAddress(heavyAddrS)

	// Keys
	var senders []*ecdsa.PrivateKey
	var senderAddrs []common.Address
	for i := 0; i < numSenders; i++ {
		k := key(fmt.Sprintf("sender-%d", i))
		senders = append(senders, k)
		senderAddrs = append(senderAddrs, crypto.PubkeyToAddress(k.PublicKey))
	}
	var nodes []*ecdsa.PrivateKey
	var nodeAddrs []common.Address
	keysDoc := map[string]interface{}{}
	var nodeInfo []map[string]string
	for i := 0; i < numNodes; i++ {
		k := key(fmt.Sprintf("node-%d", i))
		nodes = append(nodes, k)
		nodeAddrs = append(nodeAddrs, crypto.PubkeyToAddress(k.PublicKey))
		must(ioutil.WriteFile(filepath.Join(*out, fmt.Sprintf("nodekey-%d", i)), []byte(hex.EncodeToString(crypto.FromECDSA(k))), 0600))
		nodeInfo = append(nodeInfo, map[string]string{
			"address": crypto.PubkeyToAddress(k.PublicKey).Hex(),
			"pubkey":  hex.EncodeToString(crypto.FromECDSAPub(&k.PublicKey)[1:]),
		})
	}
	var senderInfo []map[string]string
	for i, k := range senders {
		senderInfo = append(senderInfo, map[string]string{"address": senderAddrs[i].Hex(), "key": hex.EncodeToString(crypto.FromECDSA(k))})
	}
	keysDoc["senders"] = senderInfo
	keysDoc["nodes"] = nodeInfo
	keysDoc["counter"] = counter.Hex()
	keysDoc["heavy"] = heavy.Hex()
	keysDoc["chainId"] = chainID
	writeJSON(filepath.Join(*out, "keys.json"), keysDoc)

	// Keystore for the clique signer (node-0), light scrypt, fixed UUID and fixed IV/salt are not
	// controllable through the public API, so the keystore file is NOT byte-deterministic; it is
	// only used to unlock the signer and is regenerated freely.
	{
		id, _ := uuid.FromBytes(make([]byte, 16))
		kk := &keystore.Key{Id: id, Address: nodeAddrs[0], PrivateKey: nodes[0]}
		j, err := keystore.EncryptKey(kk, "acceptance", keystore.LightScryptN, keystore.LightScryptP)
		must(err)
		must(ioutil.WriteFile(filepath.Join(*out, "keystore", "node0.json"), j, 0600))
		must(ioutil.WriteFile(filepath.Join(*out, "password.txt"), []byte("acceptance\n"), 0600))
	}

	// Genesis files
	{
		c := baseConfig()
		c["clique"] = map[string]interface{}{"period": 1, "epoch": 30000}
		writeJSON(filepath.Join(*out, "genesis-clique.json"), genesis(c, cliqueExtra(nodeAddrs[0]), "0x1", alloc(senderAddrs, nodeAddrs...)))
	}
	{
		c := baseConfig()
		c["ibft"] = map[string]interface{}{"epochlength": 30000, "blockperiodseconds": 1, "requesttimeoutseconds": 10, "policy": 0, "ceil2Nby3Block": 0}
		writeJSON(filepath.Join(*out, "genesis-ibft1.json"), genesis(c, ibftExtra(nodeAddrs[:1]), "0x1", alloc(senderAddrs, nodeAddrs...)))
	}
	{
		c := baseConfig()
		c["qbft"] = map[string]interface{}{"epochlength": 30000, "blockperiodseconds": 1, "requesttimeoutseconds": 10, "policy": 0, "ceil2Nby3Block": 0}
		writeJSON(filepath.Join(*out, "genesis-qbft1.json"), genesis(c, qbftExtra(nodeAddrs[:1]), "0x1", alloc(senderAddrs, nodeAddrs...)))
		writeJSON(filepath.Join(*out, "genesis-qbft4.json"), genesis(c, qbftExtra(sortedAddrs(nodeAddrs)), "0x1", alloc(senderAddrs, nodeAddrs...)))
		// compat datadirs: privacy enhancements, and multiple private states
		cp := baseConfig()
		cp["qbft"] = c["qbft"]
		cp["privacyEnhancementsBlock"] = 0
		writeJSON(filepath.Join(*out, "genesis-qbft1-private.json"), genesis(cp, qbftExtra(nodeAddrs[:1]), "0x1", alloc(senderAddrs, nodeAddrs...)))
		cm := baseConfig()
		cm["qbft"] = c["qbft"]
		cm["privacyEnhancementsBlock"] = 0
		cm["isMPS"] = true
		writeJSON(filepath.Join(*out, "genesis-qbft1-mps.json"), genesis(cm, qbftExtra(nodeAddrs[:1]), "0x1", alloc(senderAddrs, nodeAddrs...)))
	}
	{
		c := baseConfig()
		writeJSON(filepath.Join(*out, "genesis-raft.json"), genesis(c, []byte{}, "0x0", alloc(senderAddrs, nodeAddrs...)))
	}

	if *skipSmall {
		goto chain
	}
	// W5/W6 transactions: sender s, nonce n:
	//   n%3==0 value transfer of 1 wei to a fresh address derived from (s,n)
	//   n%3==1 COUNTER increment (log1)
	//   n%3==2 HEAVY with calldata base (s<<128 | n<<16): 10 fresh storage slots
	// Every operation commutes across senders, so the final state root does not depend on how
	// the transactions are split into blocks.
	{
		f, err := os.Create(filepath.Join(*out, "txs-w5.jsonl"))
		must(err)
		for n := 0; n < *w5perSender; n++ {
			for s := 0; s < numSenders; s++ {
				var tx *types.Transaction
				kind := ""
				switch n % 3 {
				case 0:
					to := common.BytesToAddress(crypto.Keccak256([]byte(fmt.Sprintf("w5-recipient-%d-%d", s, n))))
					tx = types.NewTransaction(uint64(n), to, big.NewInt(1), 21000, big.NewInt(0), nil)
					kind = "transfer"
				case 1:
					tx = types.NewTransaction(uint64(n), counter, big.NewInt(0), 60000, big.NewInt(0), []byte{0x01})
					kind = "counter"
				case 2:
					base := new(big.Int).Lsh(big.NewInt(int64(s+1)), 128)
					base.Or(base, new(big.Int).Lsh(big.NewInt(int64(n)), 16))
					tx = types.NewTransaction(uint64(n), heavy, big.NewInt(0), 300000, big.NewInt(0), common.LeftPadBytes(base.Bytes(), 32))
					kind = "heavy"
				}
				stx, err := types.SignTx(tx, signer, senders[s])
				must(err)
				raw, err := rlp.EncodeToBytes(stx)
				must(err)
				line, _ := json.Marshal(txRecord{s, uint64(n), kind, stx.Hash().Hex(), "0x" + hex.EncodeToString(raw)})
				f.Write(append(line, '\n'))
			}
		}
		must(f.Close())
	}

	// W4 chain: clique, signer node-0, one block every 10 s from genesisTime.
chain:
	if *w4blocks > 0 {
		var g core.Genesis
		b, err := ioutil.ReadFile(filepath.Join(*out, "genesis-clique.json"))
		must(err)
		must(json.Unmarshal(b, &g))
		db := rawdb.NewMemoryDatabase()
		gblock := g.MustCommit(db)
		engine := clique.New(g.Config.Clique, db)
		nonces := make([]uint64, numSenders)
		var deployed []common.Address
		parent := gblock
		f, err := os.Create(filepath.Join(*out, *chainName))
		must(err)
		txcount := 0
		for i := 1; i <= *w4blocks; i++ {
			blocks, _ := core.GenerateChain(g.Config, parent, engine, db, 1, func(_ int, bg *core.BlockGen) {
				bg.SetDifficulty(big.NewInt(2)) // diffInTurn, single signer
				ntx := (i * 7) % 9                // 0..8 txs per block, fixed pattern
				for t := 0; t < ntx; t++ {
					s := (i + t) % numSenders
					var tx *types.Transaction
					switch {
					case i%50 == 0 && t == 0:
						tx = types.NewContractCreation(nonces[s], big.NewInt(0), 200000, big.NewInt(0), initcode(counterCode))
						deployed = append(deployed, crypto.CreateAddress(senderAddrs[s], nonces[s]))
					case t%4 == 0:
						to := common.BytesToAddress(crypto.Keccak256([]byte(fmt.Sprintf("w4-recipient-%d-%d", i, t))))
						tx = types.NewTransaction(nonces[s], to, big.NewInt(int64(i)), 21000, big.NewInt(0), nil)
					case t%4 == 1:
						to := counter
						if len(deployed) > 0 {
							to = deployed[(i+t)%len(deployed)]
						}
						tx = types.NewTransaction(nonces[s], to, big.NewInt(0), 60000, big.NewInt(0), []byte{0x02})
					case t%4 == 2:
						base := new(big.Int).Lsh(big.NewInt(int64(i)), 64)
						base.Or(base, big.NewInt(int64(t)<<8))
						tx = types.NewTransaction(nonces[s], heavy, big.NewInt(0), 300000, big.NewInt(0), common.LeftPadBytes(base.Bytes(), 32))
					default:
						if i%5 == 0 {
							// out-of-gas call: receipt status 0
							tx = types.NewTransaction(nonces[s], heavy, big.NewInt(0), 30000, big.NewInt(0), common.LeftPadBytes(big.NewInt(int64(i)).Bytes(), 32))
						} else {
							tx = types.NewTransaction(nonces[s], senderAddrs[(s+1)%numSenders], big.NewInt(1000), 21000, big.NewInt(0), nil)
						}
					}
					stx, err := types.SignTx(tx, signer, senders[s])
					must(err)
					bg.AddTx(stx)
					nonces[s]++
					txcount++
				}
			})
			blk := blocks[0]
			header := blk.Header()
			if g.Config.Clique.Epoch > 0 && uint64(i)%g.Config.Clique.Epoch == 0 {
				// checkpoint block: the signer list goes between vanity and seal
				header.Extra = make([]byte, extraVanity+common.AddressLength+extraSeal)
				copy(header.Extra[extraVanity:], crypto.PubkeyToAddress(nodes[0].PublicKey).Bytes())
			} else {
				header.Extra = make([]byte, extraVanity+extraSeal)
			}
			header.Difficulty = big.NewInt(2)
			sig, err := crypto.Sign(clique.SealHash(header).Bytes(), nodes[0])
			must(err)
			copy(header.Extra[len(header.Extra)-extraSeal:], sig)
			sealed := blk.WithSeal(header)
			// The state written by GenerateChain is keyed by root, which the seal does not change,
			// so the sealed block can be the next parent.
			rawdb.WriteBlock(db, sealed)
			must(rlp.Encode(f, sealed))
			parent = sealed
		}
		must(f.Close())
		fmt.Fprintf(os.Stderr, "W4: %d blocks, %d txs, head %s root %s\n", *w4blocks, txcount, parent.Hash().Hex(), parent.Root().Hex())
	}
}

func must(err error) {
	if err != nil {
		panic(err)
	}
}

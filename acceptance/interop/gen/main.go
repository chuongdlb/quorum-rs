// Interop inputs (CRITERIA §5): genesis files for mixed Go/Rust networks, node keys and
// keystores. Compiled into the Go checkout with `go build -overlay` (the checkout is not
// modified), like bench/gen. Keys use the same derivation as bench/gen ("node-<i>",
// "sender-<i>"), so nodes 0-3 and the 10 senders are the bench ones and the presigned W5
// transactions (bench inputs txs-w5.jsonl) are valid on every chain written here.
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
	"github.com/ethereum/go-ethereum/core/types"
	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/rlp"
	"github.com/google/uuid"
)

const (
	chainID      = 2026
	numSenders   = 10
	numNodes     = 5
	gasLimit     = 700000000
	genesisTime  = 1700000000
	counterAddrS = "0x000000000000000000000000000000000000c0de"
	heavyAddrS   = "0x000000000000000000000000000000000000beef"
	// validator contract for the QBFT contract-mode run
	validatorContractS = "0x000000000000000000000000000000000000c0da"
)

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

func must(err error) {
	if err != nil {
		panic(err)
	}
}

// keySeed: empty (the default) gives the fixed acceptance keys, so every committed input hash
// stays valid. The AKS/compose bench (acceptance/k8s) passes a random seed generated at deploy
// time, so the keys of a deployed test network exist only inside that deployment.
var keySeed = flag.String("keyseed", "", "secret prefix of every derived key (default: the fixed acceptance keys)")

func key(label string) *ecdsa.PrivateKey {
	k, err := crypto.ToECDSA(crypto.Keccak256([]byte(*keySeed + "quorum-rs-acceptance/" + label)))
	must(err)
	return k
}

func writeJSON(path string, v interface{}) {
	b, err := json.MarshalIndent(v, "", "  ")
	must(err)
	must(ioutil.WriteFile(path, append(b, '\n'), 0644))
}

func sorted(a []common.Address) []common.Address {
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

func baseConfig() map[string]interface{} {
	return map[string]interface{}{
		"chainId": chainID, "homesteadBlock": 0, "eip150Block": 0, "eip155Block": 0, "eip158Block": 0,
		"byzantiumBlock": 0, "constantinopleBlock": 0, "petersburgBlock": 0, "istanbulBlock": 0, "isQuorum": true,
	}
}

func bft() map[string]interface{} {
	return map[string]interface{}{"epochlength": 30000, "blockperiodseconds": 1, "requesttimeoutseconds": 10, "policy": 0, "ceil2Nby3Block": 0}
}

const istanbulMixHash = "0x63746963616c2062797a616e74696e65206661756c7420746f6c6572616e6365"

func genesis(config map[string]interface{}, extra []byte, difficulty string, al map[string]interface{}) map[string]interface{} {
	mix := "0x0000000000000000000000000000000000000000000000000000000000000000"
	if config["ibft"] != nil || config["qbft"] != nil {
		mix = istanbulMixHash
	}
	return map[string]interface{}{
		"config": config, "nonce": "0x0", "timestamp": fmt.Sprintf("0x%x", genesisTime),
		"extraData": "0x" + hex.EncodeToString(extra), "gasLimit": fmt.Sprintf("0x%x", gasLimit),
		"difficulty": difficulty, "mixHash": mix, "coinbase": "0x0000000000000000000000000000000000000000",
		"alloc": al, "number": "0x0", "gasUsed": "0x0",
		"parentHash": "0x0000000000000000000000000000000000000000000000000000000000000000",
	}
}

func cliqueExtra(signers []common.Address) []byte {
	e := make([]byte, 32)
	for _, s := range sorted(signers) {
		e = append(e, s[:]...)
	}
	return append(e, make([]byte, 65)...)
}

func ibftExtra(vals []common.Address) []byte {
	ist := &types.IstanbulExtra{Validators: sorted(vals), Seal: []byte{}, CommittedSeal: [][]byte{}}
	payload, err := rlp.EncodeToBytes(&ist)
	must(err)
	return append(make([]byte, types.IstanbulExtraVanity), payload...)
}

func qbftExtra(vals []common.Address) []byte {
	q := &types.QBFTExtra{VanityData: make([]byte, types.IstanbulExtraVanity), Validators: sorted(vals), Vote: nil, Round: 0, CommittedSeal: [][]byte{}}
	b, err := rlp.EncodeToBytes(q)
	must(err)
	return b
}

// validatorContract returns runtime code that answers every call with the ABI encoding of
// address[] vals (getValidators() of ValidatorSmartContractInterface).
func validatorContract(vals []common.Address) []byte {
	data := common.LeftPadBytes(big.NewInt(32).Bytes(), 32)
	data = append(data, common.LeftPadBytes(big.NewInt(int64(len(vals))).Bytes(), 32)...)
	for _, v := range vals {
		data = append(data, common.LeftPadBytes(v[:], 32)...)
	}
	n := byte(len(data))
	code := []byte{0x60, n, 0x60, 0x0c, 0x60, 0x00, 0x39, 0x60, n, 0x60, 0x00, 0xf3}
	return append(code, data...)
}

func main() {
	out := flag.String("out", "", "output directory")
	flag.Parse()
	if *out == "" {
		fmt.Fprintln(os.Stderr, "need -out")
		os.Exit(2)
	}
	must(os.MkdirAll(filepath.Join(*out, "keystore"), 0755))
	var senderAddrs []common.Address
	var senderInfo []map[string]string
	for i := 0; i < numSenders; i++ {
		k := key(fmt.Sprintf("sender-%d", i))
		senderAddrs = append(senderAddrs, crypto.PubkeyToAddress(k.PublicKey))
		senderInfo = append(senderInfo, map[string]string{"address": senderAddrs[i].Hex(), "key": hex.EncodeToString(crypto.FromECDSA(k))})
	}
	var nodeAddrs []common.Address
	var nodeInfo []map[string]string
	for i := 0; i < numNodes; i++ {
		k := key(fmt.Sprintf("node-%d", i))
		a := crypto.PubkeyToAddress(k.PublicKey)
		nodeAddrs = append(nodeAddrs, a)
		must(ioutil.WriteFile(filepath.Join(*out, fmt.Sprintf("nodekey-%d", i)), []byte(hex.EncodeToString(crypto.FromECDSA(k))), 0600))
		nodeInfo = append(nodeInfo, map[string]string{"address": a.Hex(), "pubkey": hex.EncodeToString(crypto.FromECDSAPub(&k.PublicKey)[1:])})
		id, _ := uuid.FromBytes(append(make([]byte, 15), byte(i)))
		j, err := keystore.EncryptKey(&keystore.Key{Id: id, Address: a, PrivateKey: k}, "acceptance", keystore.LightScryptN, keystore.LightScryptP)
		must(err)
		must(ioutil.WriteFile(filepath.Join(*out, "keystore", fmt.Sprintf("node%d.json", i)), j, 0600))
	}
	must(ioutil.WriteFile(filepath.Join(*out, "password.txt"), []byte("acceptance\n"), 0600))
	writeJSON(filepath.Join(*out, "keys.json"), map[string]interface{}{
		"senders": senderInfo, "nodes": nodeInfo, "counter": counterAddrS, "heavy": heavyAddrS,
		"validatorContract": validatorContractS, "chainId": chainID})

	alloc := func() map[string]interface{} {
		a := map[string]interface{}{}
		bal := "0x" + new(big.Int).Exp(big.NewInt(10), big.NewInt(24), nil).Text(16)
		for _, s := range append(append([]common.Address{}, senderAddrs...), nodeAddrs...) {
			a[s.Hex()] = map[string]string{"balance": bal}
		}
		a[counterAddrS] = map[string]string{"balance": "0x0", "code": "0x" + hex.EncodeToString(counterCode)}
		a[heavyAddrS] = map[string]string{"balance": "0x0", "code": "0x" + hex.EncodeToString(heavyCode)}
		return a
	}
	v4 := nodeAddrs[:4]

	// I-CLIQUE: 4 signers (nodes 0-3); node 4 is voted in during the run.
	c := baseConfig()
	c["clique"] = map[string]interface{}{"period": 1, "epoch": 30000}
	writeJSON(filepath.Join(*out, "genesis-clique4.json"), genesis(c, cliqueExtra(v4), "0x1", alloc()))

	// harness control "clique2-guard": only nodes 0, 1 are signers
	writeJSON(filepath.Join(*out, "genesis-clique2.json"), genesis(c, cliqueExtra(nodeAddrs[:2]), "0x1", alloc()))

	// I-IBFT: legacy IBFT, 4 validators.
	c = baseConfig()
	c["ibft"] = bft()
	writeJSON(filepath.Join(*out, "genesis-ibft4.json"), genesis(c, ibftExtra(v4), "0x1", alloc()))

	// I-QBFT run 1: IBFT -> QBFT at block 30, block period 1 s -> 2 s at block 60.
	c = baseConfig()
	c["ibft"] = bft()
	c["transitions"] = []map[string]interface{}{
		{"block": 30, "algorithm": "qbft"},
		{"block": 60, "blockperiodseconds": 2},
	}
	writeJSON(filepath.Join(*out, "genesis-ibft2qbft4.json"), genesis(c, ibftExtra(v4), "0x1", alloc()))

	// I-QBFT run 2: QBFT, header validators until block 20, then contract mode with a contract
	// that returns nodes 0-2 only (node 3 stops being a validator).
	c = baseConfig()
	c["qbft"] = bft()
	c["transitions"] = []map[string]interface{}{
		{"block": 20, "validatorselectionmode": "contract", "validatorcontractaddress": validatorContractS},
	}
	al := alloc()
	al[validatorContractS] = map[string]string{"balance": "0x0", "code": "0x" + hex.EncodeToString(validatorContract(sorted(nodeAddrs[:3])))}
	writeJSON(filepath.Join(*out, "genesis-qbft4contract.json"), genesis(c, qbftExtra(v4), "0x1", al))

	// plain QBFT, 4 validators (sync source chains)
	c = baseConfig()
	c["qbft"] = bft()
	writeJSON(filepath.Join(*out, "genesis-qbft4.json"), genesis(c, qbftExtra(v4), "0x1", alloc()))
	// single QBFT validator (node 0): sync-source chains built by one implementation
	writeJSON(filepath.Join(*out, "genesis-qbft1.json"), genesis(c, qbftExtra(nodeAddrs[:1]), "0x1", alloc()))

	// I-PRIV / I-MPS: QBFT with 2 validators (nodes 0, 1), node 2 is a non-validator,
	// privacy enhancements and privacy marker transactions active from genesis.
	c = baseConfig()
	c["qbft"] = bft()
	c["privacyEnhancementsBlock"] = 0
	c["privacyPrecompileBlock"] = 0
	writeJSON(filepath.Join(*out, "genesis-qbft2-private.json"), genesis(c, qbftExtra(nodeAddrs[:2]), "0x1", alloc()))
	c = baseConfig()
	c["qbft"] = bft()
	c["privacyEnhancementsBlock"] = 0
	c["privacyPrecompileBlock"] = 0
	c["isMPS"] = true
	writeJSON(filepath.Join(*out, "genesis-qbft2-mps.json"), genesis(c, qbftExtra(nodeAddrs[:2]), "0x1", alloc()))

	// I-RAFT
	writeJSON(filepath.Join(*out, "genesis-raft.json"), genesis(baseConfig(), []byte{}, "0x0", alloc()))
}

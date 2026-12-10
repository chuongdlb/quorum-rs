// qlightvec prints the payloads that GoQuorum's qlight protocol (eth/protocols/qlight, qlight)
// puts on the wire, one "name hex" line each. The status handshake and the token update are
// produced by the real qlight.Peer (over a p2p.MsgPipe), the private block data by rlp.
//
//   qlightvec                  fixtures: "name hex" lines
//   qlightvec decode           reads "name hex" lines: status (as the payload of a QLightStatusMsg
//                              read by QLightHandshake(false, "me", "")), bpd (BlockPrivateDataPacket),
//                              token (qLightTokenUpdateData is unexported: decoded with an identical struct)
//                              and prints "name OK ..." / "name ERR text" (bpd: the re-encoding)
//   qlightvec version          the source hash set by the build
package main

import (
	"bufio"
	"bytes"
	"encoding/hex"
	"fmt"
	"io"
	"math/big"
	"os"
	"strings"
	"time"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/core/types"
	qlproto "github.com/ethereum/go-ethereum/eth/protocols/qlight"
	"github.com/ethereum/go-ethereum/p2p"
	"github.com/ethereum/go-ethereum/p2p/enode"
	"github.com/ethereum/go-ethereum/private/engine"
	"github.com/ethereum/go-ethereum/qlight"
	"github.com/ethereum/go-ethereum/rlp"
)

var srcHash = "unknown"

func hash(n uint64) common.Hash { return common.BigToHash(new(big.Int).SetUint64(n)) }

func eph(n byte) common.EncryptedPayloadHash {
	var h common.EncryptedPayloadHash
	for i := range h {
		h[i] = n + byte(i)
	}
	return h
}

func newPeer() (*qlproto.Peer, *p2p.MsgPipeRW) {
	rw1, rw2 := p2p.MsgPipe()
	p := p2p.NewPeer(enode.ID{1}, "test", nil)
	return qlproto.NewPeer(65, p, rw1, nil), rw2
}

// statusPayload returns the payload of the status message that QLightHandshake(server, psi, token) sends.
func statusPayload(server bool, psi, token string) []byte {
	peer, rw2 := newPeer()
	done := make(chan error, 1)
	go func() { done <- peer.QLightHandshake(server, psi, token) }()
	msg, err := rw2.ReadMsg()
	if err != nil {
		panic(err)
	}
	if msg.Code != 0x11 {
		panic(fmt.Sprintf("status message has code %#x", msg.Code))
	}
	b, _ := io.ReadAll(msg.Payload)
	// answer so that the handshake completes
	type st struct {
		ProtocolVersion uint32
		Server          bool
		PSI             string
		Token           string
	}
	if err := p2p.Send(rw2, 0x11, &st{65, !server, "x", ""}); err != nil {
		panic(err)
	}
	if err := <-done; err != nil {
		panic(err)
	}
	return b
}

func tokenPayload(token string) []byte {
	peer, rw2 := newPeer()
	go peer.SendNewAuthToken(token)
	msg, err := rw2.ReadMsg()
	if err != nil {
		panic(err)
	}
	if msg.Code != 0x12 {
		panic(fmt.Sprintf("token message has code %#x", msg.Code))
	}
	b, _ := io.ReadAll(msg.Payload)
	return b
}

func bpdPayload(data []qlight.BlockPrivateData) []byte {
	peer, rw2 := newPeer()
	go peer.SendBlockPrivateData(data)
	msg, err := rw2.ReadMsg()
	if err != nil {
		panic(err)
	}
	if msg.Code != 0x13 {
		panic(fmt.Sprintf("private data message has code %#x", msg.Code))
	}
	b, _ := io.ReadAll(msg.Payload)
	return b
}

func extra(n byte, hashes int) *engine.ExtraMetadata {
	e := &engine.ExtraMetadata{
		ACHashes:            make(common.EncryptedPayloadHashes),
		ACMerkleRoot:        hash(uint64(n) + 50),
		PrivacyFlag:         engine.PrivacyFlagPartyProtection,
		ManagedParties:      []string{"BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=", "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc="},
		Sender:              "BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=",
		MandatoryRecipients: []string{"QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc="},
	}
	for i := 0; i < hashes; i++ {
		e.ACHashes.Add(eph(n + byte(i)))
	}
	return e
}

func fixtures() ([]string, map[string][]byte) {
	var names []string
	m := map[string][]byte{}
	add := func(name string, b []byte) {
		names = append(names, name)
		m[name] = b
	}
	add("status-server", statusPayload(true, "", ""))
	add("status-client", statusPayload(false, "psi1", "token-value"))
	add("status-client-long", statusPayload(false, strings.Repeat("p", 60), strings.Repeat("t", 300)))
	add("token", tokenPayload("a new token"))
	add("token-empty", tokenPayload(""))
	h1 := eph(1)
	h2 := eph(9)
	one := qlight.BlockPrivateData{
		BlockHash: hash(1), PSI: types.PrivateStateIdentifier("private"), PrivateStateRoot: hash(2),
		PrivateTransactions: []qlight.PrivateTransactionData{
			{Hash: &h1, Payload: []byte{1, 2, 3, 4}, Extra: extra(1, 1), IsSender: true},
		},
	}
	two := qlight.BlockPrivateData{
		BlockHash: hash(3), PSI: types.PrivateStateIdentifier("psi-2"), PrivateStateRoot: common.Hash{},
		PrivateTransactions: []qlight.PrivateTransactionData{
			{Hash: &h1, Payload: nil, Extra: extra(2, 0), IsSender: false},
			{Hash: &h2, Payload: bytes.Repeat([]byte{0xab}, 200), Extra: extra(3, 1), IsSender: false},
		},
	}
	empty := qlight.BlockPrivateData{BlockHash: hash(4), PSI: types.PrivateStateIdentifier("private")}
	add("bpd-one", bpdPayload([]qlight.BlockPrivateData{one}))
	add("bpd-two-blocks", bpdPayload([]qlight.BlockPrivateData{one, two}))
	add("bpd-no-txs", bpdPayload([]qlight.BlockPrivateData{empty}))
	add("bpd-list-empty", bpdPayload(nil))
	return names, m
}

type tokenData struct{ Token string }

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
			switch {
			case strings.HasPrefix(f[0], "status"):
				peer, rw2 := newPeer()
				done := make(chan error, 1)
				go func() { done <- peer.QLightHandshake(false, "me", "") }()
				go func() {
					msg, err := rw2.ReadMsg()
					if err == nil {
						io.Copy(io.Discard, msg.Payload)
					}
				}()
				go rw2.WriteMsg(p2p.Msg{Code: 0x11, Size: uint32(len(raw)), Payload: bytes.NewReader(raw)})
				select {
				case err := <-done:
					if err != nil {
						fmt.Printf("%s ERR %v\n", f[0], err)
					} else {
						fmt.Printf("%s OK server=%v psi=%s token=%s\n", f[0], peer.QLightServer(), peer.QLightPSI(), peer.QLightToken())
					}
				case <-time.After(6 * time.Second):
					fmt.Printf("%s ERR timeout\n", f[0])
				}
			case strings.HasPrefix(f[0], "token"):
				var t tokenData
				if err := rlp.DecodeBytes(raw, &t); err != nil {
					fmt.Printf("%s ERR %v\n", f[0], err)
				} else {
					fmt.Printf("%s OK token=%s\n", f[0], t.Token)
				}
			case strings.HasPrefix(f[0], "bpd"):
				v := new(qlproto.BlockPrivateDataPacket)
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
			default:
				fmt.Printf("%s ERR unknown\n", f[0])
			}
		}
		return
	}
	names, m := fixtures()
	for _, n := range names {
		fmt.Printf("%s %x\n", n, m[n])
	}
}

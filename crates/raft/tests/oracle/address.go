package main

// Verbatim copies of GoQuorum raft/peer.go (Address) and raft/snapshot.go (snapshot RLP) so the
// Rust encoders can be compared with the real rlp package. log.Fatalf / fatalf are replaced by
// returned errors; nothing else is changed.

import (
	"bufio"
	"bytes"
	"encoding/hex"
	"fmt"
	"io"
	"net"
	"os"
	"strings"

	"github.com/ethereum/go-ethereum/common"
	"github.com/ethereum/go-ethereum/p2p/enode"
	"github.com/ethereum/go-ethereum/p2p/enr"
	"github.com/ethereum/go-ethereum/rlp"
)

type Address struct {
	RaftId   uint16        `json:"raftId"`
	NodeId   enode.EnodeID `json:"nodeId"`
	Ip       net.IP        `json:"-"`
	P2pPort  enr.TCP       `json:"p2pPort"`
	RaftPort enr.RaftPort  `json:"raftPort"`

	Hostname string `json:"hostname"`

	// Ignore additional fields (for forward compatibility).
	Rest []rlp.RawValue `json:"-" rlp:"tail"`
}

func (addr *Address) toBytes() []byte {
	var toEncode interface{}

	// need to check if addr.Hostname is hostname/ip
	if ip := net.ParseIP(addr.Hostname); ip == nil {
		toEncode = addr
	} else {
		toEncode = []interface{}{addr.RaftId, addr.NodeId, ip, addr.P2pPort, addr.RaftPort}
	}

	buffer, err := rlp.EncodeToBytes(toEncode)
	if err != nil {
		panic(fmt.Sprintf("error: failed to RLP-encode Address: %s", err.Error()))
	}
	return buffer
}

func bytesToAddress(input []byte) (*Address, error) {
	// try the new format first
	addr := new(Address)
	streamNew := rlp.NewStream(bytes.NewReader(input), 0)
	if err := streamNew.Decode(addr); err == nil {
		return addr, nil
	}

	// else try the old format
	var temp struct {
		RaftId   uint16
		NodeId   enode.EnodeID
		Ip       net.IP
		P2pPort  enr.TCP
		RaftPort enr.RaftPort
	}

	streamOld := rlp.NewStream(bytes.NewReader(input), 0)
	if err := streamOld.Decode(&temp); err != nil {
		return nil, err
	}

	return &Address{
		RaftId:   temp.RaftId,
		NodeId:   temp.NodeId,
		Ip:       nil,
		P2pPort:  temp.P2pPort,
		RaftPort: temp.RaftPort,
		Hostname: temp.Ip.String(),
	}, nil
}

type SnapshotWithHostnames struct {
	Addresses      []Address
	RemovedRaftIds []uint16
	HeadBlockHash  common.Hash
}

type AddressWithoutHostname struct {
	RaftId   uint16
	NodeId   enode.EnodeID
	Ip       net.IP
	P2pPort  enr.TCP
	RaftPort enr.RaftPort
}

type SnapshotWithoutHostnames struct {
	Addresses      []AddressWithoutHostname
	RemovedRaftIds []uint16 // Raft IDs for permanently removed peers
	HeadBlockHash  common.Hash
}

func (snapshot *SnapshotWithHostnames) toBytes() []byte {
	var (
		useOldSnapshot bool
		oldSnapshot    SnapshotWithoutHostnames
		toEncode       interface{}
	)

	// use old snapshot if all snapshot.Addresses are ips
	// but use the new snapshot if any of it is a hostname
	useOldSnapshot = true
	oldSnapshot.HeadBlockHash, oldSnapshot.RemovedRaftIds = snapshot.HeadBlockHash, snapshot.RemovedRaftIds
	oldSnapshot.Addresses = make([]AddressWithoutHostname, len(snapshot.Addresses))

	for index, addrWithHost := range snapshot.Addresses {
		// validate addrWithHost.Hostname is a hostname/ip
		ip := net.ParseIP(addrWithHost.Hostname)
		if ip == nil {
			// this is a hostname
			useOldSnapshot = false
			break
		}
		// this is an ip
		oldSnapshot.Addresses[index] = AddressWithoutHostname{
			addrWithHost.RaftId,
			addrWithHost.NodeId,
			ip,
			addrWithHost.P2pPort,
			addrWithHost.RaftPort,
		}
	}

	if useOldSnapshot {
		toEncode = oldSnapshot
	} else {
		toEncode = snapshot
	}
	buffer, err := rlp.EncodeToBytes(toEncode)
	if err != nil {
		panic(fmt.Sprintf("error: failed to RLP-encode Snapshot: %s", err.Error()))
	}
	return buffer
}

func bytesToSnapshot(input []byte) (*SnapshotWithHostnames, error) {
	var err, errOld error

	snapshot := new(SnapshotWithHostnames)
	streamNewSnapshot := rlp.NewStream(bytes.NewReader(input), 0)
	if err = streamNewSnapshot.Decode(snapshot); err == nil {
		return snapshot, nil
	}

	// Build new snapshot with hostname from legacy Address struct
	snapshotOld := new(SnapshotWithoutHostnames)
	streamOldSnapshot := rlp.NewStream(bytes.NewReader(input), 0)
	if errOld = streamOldSnapshot.Decode(snapshotOld); errOld == nil {
		var snapshotConverted SnapshotWithHostnames
		snapshotConverted.RemovedRaftIds, snapshotConverted.HeadBlockHash = snapshotOld.RemovedRaftIds, snapshotOld.HeadBlockHash
		snapshotConverted.Addresses = make([]Address, len(snapshotOld.Addresses))

		for index, oldAddrWithIp := range snapshotOld.Addresses {
			snapshotConverted.Addresses[index] = Address{
				RaftId:   oldAddrWithIp.RaftId,
				NodeId:   oldAddrWithIp.NodeId,
				Ip:       nil,
				P2pPort:  oldAddrWithIp.P2pPort,
				RaftPort: oldAddrWithIp.RaftPort,
				Hostname: oldAddrWithIp.Ip.String(),
			}
		}

		return &snapshotConverted, nil
	}
	return nil, fmt.Errorf("failed to RLP-decode Snapshot: %v, %v", err, errOld)
}

func (snapshot *SnapshotWithHostnames) EncodeRLP(w io.Writer) error {
	return rlp.Encode(w, []interface{}{snapshot.Addresses, snapshot.RemovedRaftIds, snapshot.HeadBlockHash})
}

// ---- protocol

func unhex(s string) []byte {
	if s == "-" {
		return nil
	}
	b, err := hex.DecodeString(s)
	if err != nil {
		die("bad hex %q", s)
	}
	return b
}

func parseAddrSpec(spec string) Address {
	f := strings.Split(spec, ":")
	if len(f) != 7 {
		die("bad addr spec %q", spec)
	}
	var a Address
	a.RaftId = uint16(u64(f[0]))
	copy(a.NodeId[:], unhex(f[1]))
	a.Ip = net.IP(unhex(f[2]))
	a.P2pPort = enr.TCP(u64(f[3]))
	a.RaftPort = enr.RaftPort(u64(f[4]))
	a.Hostname = string(unhex(f[5]))
	if f[6] != "-" {
		for _, r := range strings.Split(f[6], ",") {
			a.Rest = append(a.Rest, rlp.RawValue(unhex(r)))
		}
	}
	return a
}

func addrSummary(a *Address) string {
	h := hex.EncodeToString([]byte(a.Hostname))
	if h == "" {
		h = "-"
	}
	return fmt.Sprintf("%d,%d,%d,%s", a.RaftId, a.P2pPort, a.RaftPort, h)
}

func runAddr(in *bufio.Scanner, out *bufio.Writer) {
	defer out.Flush()
	for in.Scan() {
		f := strings.Fields(in.Text())
		if len(f) == 0 {
			continue
		}
		switch f[0] {
		case "addr-dec":
			a, err := bytesToAddress(unhex(f[1]))
			if err != nil {
				fmt.Fprintln(out, "err")
				continue
			}
			fmt.Fprintf(out, "ok %s %s\n", hex.EncodeToString(a.toBytes()), addrSummary(a))
		case "addr-enc":
			a := parseAddrSpec(f[1])
			fmt.Fprintf(out, "ok %s\n", hex.EncodeToString(a.toBytes()))
		case "snap-dec":
			s, err := bytesToSnapshot(unhex(f[1]))
			if err != nil {
				fmt.Fprintln(out, "err")
				continue
			}
			var sums []string
			for i := range s.Addresses {
				sums = append(sums, addrSummary(&s.Addresses[i]))
			}
			if len(sums) == 0 {
				sums = []string{"-"}
			}
			fmt.Fprintf(out, "ok %s %s\n", hex.EncodeToString(s.toBytes()), strings.Join(sums, ";"))
		case "snap-enc":
			var s SnapshotWithHostnames
			copy(s.HeadBlockHash[:], unhex(f[1]))
			if f[2] != "-" {
				for _, r := range strings.Split(f[2], ",") {
					s.RemovedRaftIds = append(s.RemovedRaftIds, uint16(u64(r)))
				}
			}
			for _, spec := range f[3:] {
				s.Addresses = append(s.Addresses, parseAddrSpec(spec))
			}
			fmt.Fprintf(out, "ok %s\n", hex.EncodeToString(s.toBytes()))
		default:
			die("unknown addr command %q", f[0])
		}
	}
}

var _ = os.Stdin

// Go oracle for the quorum-raft crate: drives the real etcd wal, snap and raftpb packages of
// the Consensys etcd fork pinned by GoQuorum's go.mod.
//
//	oracle wal-read   <waldir> <snapIndex> <snapTerm>   open + ReadAll, print "md=<hex|nil> state=T,V,C n=<N> digest=<sha256>"
//	oracle wal-dump   <waldir> <snapIndex> <snapTerm>   same, one "ent TERM INDEX TYPE x<hex>|-" line per entry
//	oracle wal-script <waldir> <script>                 mkdir + Create(nil) + Close + Open + ReadAll, then run the script
//	oracle snap-read  <file>                            snap.Read: prints "term index nodes learners datahex"
//	oracle raft-sim                                     script on stdin (see raftsim.go), trace on stdout
//	oracle snap-write <dir> <term> <index> <nodes> <learners> <datahex>
//
// Script lines: "save T V C N" followed by N lines "ent TERM INDEX TYPE DATAHEX|-|x" (- nil, x empty non-nil), "snap INDEX TERM",
// "release INDEX", "close". RAFT_WAL_SEGMENT overrides wal.SegmentSizeBytes.
package main

import (
	"bufio"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"os"
	"strconv"
	"strings"

	"github.com/coreos/etcd/raft/raftpb"
	"github.com/coreos/etcd/snap"
	"github.com/coreos/etcd/snap/snappb"
	"github.com/coreos/etcd/wal"
	"github.com/coreos/etcd/wal/walpb"
)

func die(format string, a ...interface{}) {
	fmt.Fprintf(os.Stderr, format+"\n", a...)
	os.Exit(1)
}

func u64(s string) uint64 {
	v, err := strconv.ParseUint(s, 10, 64)
	if err != nil {
		die("bad number %q", s)
	}
	return v
}

func ids(s string) []uint64 {
	if s == "" || s == "-" {
		return nil
	}
	var out []uint64
	for _, p := range strings.Split(s, ",") {
		out = append(out, u64(p))
	}
	return out
}

func main() {
	if v := os.Getenv("RAFT_WAL_SEGMENT"); v != "" {
		n, _ := strconv.ParseInt(v, 10, 64)
		wal.SegmentSizeBytes = n
	}
	if len(os.Args) < 2 {
		die("usage")
	}
	switch os.Args[1] {
	case "wal-read":
		w, err := wal.Open(os.Args[2], walpb.Snapshot{Index: u64(os.Args[3]), Term: u64(os.Args[4])})
		if err != nil {
			die("open: %v", err)
		}
		md, st, ents, err := w.ReadAll()
		if err != nil {
			die("readall: %v", err)
		}
		h := sha256.New()
		for _, e := range ents {
			b, _ := e.Marshal()
			h.Write(b)
		}
		mds := "nil"
		if md != nil {
			mds = hex.EncodeToString(md)
		}
		fmt.Printf("md=%s state=%d,%d,%d n=%d digest=%s\n", mds, st.Term, st.Vote, st.Commit, len(ents), hex.EncodeToString(h.Sum(nil)))
		w.Close()
	case "wal-dump":
		w, err := wal.Open(os.Args[2], walpb.Snapshot{Index: u64(os.Args[3]), Term: u64(os.Args[4])})
		if err != nil {
			die("open: %v", err)
		}
		md, st, ents, err := w.ReadAll()
		if err != nil {
			die("readall: %v", err)
		}
		fmt.Printf("state %d %d %d md %v\n", st.Term, st.Vote, st.Commit, md == nil)
		for _, e := range ents {
			d := "-"
			if e.Data != nil {
				d = "x" + hex.EncodeToString(e.Data)
			}
			fmt.Printf("ent %d %d %d %s\n", e.Term, e.Index, e.Type, d)
		}
		w.Close()
	case "wal-script":
		dir := os.Args[2]
		if err := os.Mkdir(dir, 0750); err != nil {
			die("mkdir: %v", err)
		}
		w, err := wal.Create(dir, nil)
		if err != nil {
			die("create: %v", err)
		}
		w.Close()
		w, err = wal.Open(dir, walpb.Snapshot{})
		if err != nil {
			die("open: %v", err)
		}
		if _, _, _, err := w.ReadAll(); err != nil {
			die("readall: %v", err)
		}
		f, err := os.Open(os.Args[3])
		if err != nil {
			die("script: %v", err)
		}
		sc := bufio.NewScanner(f)
		sc.Buffer(make([]byte, 1<<20), 1<<26)
		for sc.Scan() {
			fs := strings.Fields(sc.Text())
			if len(fs) == 0 {
				continue
			}
			switch fs[0] {
			case "save":
				st := raftpb.HardState{Term: u64(fs[1]), Vote: u64(fs[2]), Commit: u64(fs[3])}
				n := int(u64(fs[4]))
				var ents []raftpb.Entry
				for i := 0; i < n; i++ {
					if !sc.Scan() {
						die("short script")
					}
					es := strings.Fields(sc.Text())
					e := raftpb.Entry{Term: u64(es[1]), Index: u64(es[2]), Type: raftpb.EntryType(u64(es[3]))}
					if es[4] == "x" {
						e.Data = []byte{}
					} else if es[4] != "-" {
						e.Data, _ = hex.DecodeString(es[4])
					}
					ents = append(ents, e)
				}
				if err := w.Save(st, ents); err != nil {
					die("save: %v", err)
				}
			case "snap":
				if err := w.SaveSnapshot(walpb.Snapshot{Index: u64(fs[1]), Term: u64(fs[2])}); err != nil {
					die("snap: %v", err)
				}
			case "release":
				if err := w.ReleaseLockTo(u64(fs[1])); err != nil {
					die("release: %v", err)
				}
			case "close":
				w.Close()
				return
			}
		}
		w.Close()
	case "pb-rt":
		// stdin lines "kind hex": unmarshal then marshal; prints "ok <hex>" or "err"
		sc := bufio.NewScanner(os.Stdin)
		sc.Buffer(make([]byte, 1<<20), 1<<26)
		out := bufio.NewWriter(os.Stdout)
		defer out.Flush()
		for sc.Scan() {
			fs := strings.Fields(sc.Text())
			var b []byte
			if len(fs) > 1 {
				b, _ = hex.DecodeString(fs[1])
			}
			var res []byte
			var err error
			switch fs[0] {
			case "entry":
				var m raftpb.Entry
				if err = m.Unmarshal(b); err == nil {
					res, err = m.Marshal()
				}
			case "message":
				var m raftpb.Message
				if err = m.Unmarshal(b); err == nil {
					res, err = m.Marshal()
				}
			case "snapshot":
				var m raftpb.Snapshot
				if err = m.Unmarshal(b); err == nil {
					res, err = m.Marshal()
				}
			case "hardstate":
				var m raftpb.HardState
				if err = m.Unmarshal(b); err == nil {
					res, err = m.Marshal()
				}
			case "confstate":
				var m raftpb.ConfState
				if err = m.Unmarshal(b); err == nil {
					res, err = m.Marshal()
				}
			case "confchange":
				var m raftpb.ConfChange
				if err = m.Unmarshal(b); err == nil {
					res, err = m.Marshal()
				}
			case "record":
				var m walpb.Record
				if err = m.Unmarshal(b); err == nil {
					res, err = m.Marshal()
				}
			case "walsnap":
				var m walpb.Snapshot
				if err = m.Unmarshal(b); err == nil {
					res, err = m.Marshal()
				}
			case "snapfile":
				var m snappb.Snapshot
				if err = m.Unmarshal(b); err == nil {
					res, err = m.Marshal()
				}
			default:
				die("unknown kind %s", fs[0])
			}
			if err != nil {
				fmt.Fprintln(out, "err")
			} else {
				fmt.Fprintf(out, "ok %s\n", hex.EncodeToString(res))
			}
		}
	case "snap-read":
		s, err := snap.Read(os.Args[2])
		if err != nil {
			die("read: %v", err)
		}
		fmt.Printf("%d %d %v %v %s\n", s.Metadata.Term, s.Metadata.Index, s.Metadata.ConfState.Nodes, s.Metadata.ConfState.Learners, hex.EncodeToString(s.Data))
	case "snap-write":
		d, _ := hex.DecodeString(os.Args[7])
		s := raftpb.Snapshot{Data: d, Metadata: raftpb.SnapshotMetadata{Index: u64(os.Args[4]), Term: u64(os.Args[3]),
			ConfState: raftpb.ConfState{Nodes: ids(os.Args[5]), Learners: ids(os.Args[6])}}}
		if err := snap.New(os.Args[2]).SaveSnap(s); err != nil {
			die("save: %v", err)
		}
	case "state-get":
		stateGet(os.Args[2])
	case "state-put":
		statePut(os.Args[2], u64(os.Args[3]))
	case "raft-addr":
		sc := bufio.NewScanner(os.Stdin)
		sc.Buffer(make([]byte, 1<<22), 1<<22)
		runAddr(sc, bufio.NewWriter(os.Stdout))
	case "rafthttp-node":
		sc := bufio.NewScanner(os.Stdin)
		sc.Buffer(make([]byte, 1<<24), 1<<24)
		runRafthttp(mustID(os.Args[2]), mustID(os.Args[3]), os.Args[4], sc, bufio.NewWriter(os.Stdout))
	case "raft-sim":
		sc := bufio.NewScanner(os.Stdin)
		sc.Buffer(make([]byte, 1<<20), 1<<20)
		runSim(sc, bufio.NewWriter(os.Stdout))
	default:
		die("unknown command")
	}
}

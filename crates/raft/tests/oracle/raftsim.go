package main

// raft-sim: runs a scripted multi-node scenario over the real etcd raft RawNode and prints a
// trace (Ready contents, wire bytes of every message, state after every command). The Rust
// test runs the same script through quorum-raft and compares the two traces line by line.
//
// Script commands (one per line):
//
//	new N cq pv maxsize maxinflight
//	campaign i | propose i len | conf i add|learner|remove id | tickleaders k
//	isolate i | heal i | loseall | compact i | transfer i to | readindex i
//	unreachable i j | snapfail i j | addnode id | restart i | step | run

import (
	"bufio"
	"encoding/hex"
	"fmt"
	"io/ioutil"
	"log"
	"os"
	"sort"
	"strconv"
	"strings"

	"github.com/coreos/etcd/raft"
	"github.com/coreos/etcd/raft/raftpb"
)

type simNode struct {
	rn       *raft.RawNode
	st       *raft.MemoryStorage
	applied  uint64
	cs       raftpb.ConfState
	isolated bool
}

type sim struct {
	nodes   map[uint64]*simNode
	queue   []raftpb.Message
	seq     int
	cq, pv  bool
	maxsize uint64
	maxinfl int
	out     *bufio.Writer
}

func hx(b []byte) string {
	if len(b) == 0 {
		return "-"
	}
	return hex.EncodeToString(b)
}

func (s *sim) ids() []uint64 {
	var ids []uint64
	for id := range s.nodes {
		ids = append(ids, id)
	}
	sort.Slice(ids, func(i, j int) bool { return ids[i] < ids[j] })
	return ids
}

func (s *sim) config(id uint64, st *raft.MemoryStorage, applied uint64) *raft.Config {
	return &raft.Config{
		ID: id, ElectionTick: 10, HeartbeatTick: 1, Storage: st,
		MaxSizePerMsg: s.maxsize, MaxInflightMsgs: s.maxinfl,
		CheckQuorum: s.cq, PreVote: s.pv, Applied: applied,
	}
}

func idsStr(v []uint64) string {
	if len(v) == 0 {
		return "-"
	}
	var p []string
	for _, x := range v {
		p = append(p, strconv.FormatUint(x, 10))
	}
	return strings.Join(p, ",")
}

func (s *sim) processReady(id uint64) {
	n := s.nodes[id]
	for n.rn.HasReady() {
		rd := n.rn.Ready()
		// Go iterates the progress maps in random order when broadcasting; canonicalise the
		// order across destinations (the order per destination is deterministic).
		sort.SliceStable(rd.Messages, func(i, j int) bool { return rd.Messages[i].To < rd.Messages[j].To })
		var b strings.Builder
		fmt.Fprintf(&b, "R %d soft=", id)
		if rd.SoftState == nil {
			b.WriteString("-")
		} else {
			fmt.Fprintf(&b, "%d/%d", rd.SoftState.Lead, int(rd.SoftState.RaftState))
		}
		fmt.Fprintf(&b, " hard=%d/%d/%d ents=[", rd.HardState.Term, rd.HardState.Vote, rd.HardState.Commit)
		for i, e := range rd.Entries {
			if i > 0 {
				b.WriteString(",")
			}
			fmt.Fprintf(&b, "%d:%d:%d:%s", e.Index, e.Term, int(e.Type), hx(e.Data))
		}
		b.WriteString("] ce=[")
		for i, e := range rd.CommittedEntries {
			if i > 0 {
				b.WriteString(",")
			}
			fmt.Fprintf(&b, "%d:%d:%d:%s", e.Index, e.Term, int(e.Type), hx(e.Data))
		}
		fmt.Fprintf(&b, "] snap=%d/%d rs=[", rd.Snapshot.Metadata.Index, rd.Snapshot.Metadata.Term)
		for i, r := range rd.ReadStates {
			if i > 0 {
				b.WriteString(",")
			}
			fmt.Fprintf(&b, "%d:%s", r.Index, hx(r.RequestCtx))
		}
		sync := 0
		if rd.MustSync {
			sync = 1
		}
		fmt.Fprintf(&b, "] sync=%d nmsgs=%d", sync, len(rd.Messages))
		fmt.Fprintln(s.out, b.String())
		for _, m := range rd.Messages {
			d, err := m.Marshal()
			if err != nil {
				panic(err)
			}
			fmt.Fprintf(s.out, "M %d %s\n", id, hex.EncodeToString(d))
		}
		// persist
		if !raft.IsEmptySnap(rd.Snapshot) {
			if err := n.st.ApplySnapshot(rd.Snapshot); err == nil {
				if rd.Snapshot.Metadata.Index > n.applied {
					n.applied = rd.Snapshot.Metadata.Index
				}
				n.cs = rd.Snapshot.Metadata.ConfState
			}
		}
		if len(rd.Entries) > 0 {
			n.st.Append(rd.Entries)
		}
		if !raft.IsEmptyHardState(rd.HardState) {
			n.st.SetHardState(rd.HardState)
		}
		// apply
		for _, e := range rd.CommittedEntries {
			n.applied = e.Index
			if e.Type == raftpb.EntryConfChange {
				var cc raftpb.ConfChange
				if err := cc.Unmarshal(e.Data); err != nil {
					panic(err)
				}
				cs := n.rn.ApplyConfChange(cc)
				n.cs = *cs
				fmt.Fprintf(s.out, "C %d %d %d %d %s;%s\n", id, e.Index, int(cc.Type), cc.NodeID, idsStr(cs.Nodes), idsStr(cs.Learners))
			}
		}
		// send
		for _, m := range rd.Messages {
			dst, ok := s.nodes[m.To]
			if !ok || n.isolated || dst.isolated {
				continue
			}
			s.queue = append(s.queue, m)
		}
		n.rn.Advance(rd)
	}
}

func (s *sim) round() {
	for _, id := range s.ids() {
		s.processReady(id)
	}
	q := s.queue
	s.queue = nil
	for _, m := range q {
		dst, ok := s.nodes[m.To]
		src, ok2 := s.nodes[m.From]
		if !ok || !ok2 || dst.isolated || src.isolated {
			continue
		}
		err := dst.rn.Step(m)
		res := "ok"
		if err != nil {
			res = err.Error()
		}
		fmt.Fprintf(s.out, "D %d->%d %d %s\n", m.From, m.To, int(m.Type), res)
		if m.Type == raftpb.MsgSnap {
			src.rn.ReportSnapshot(m.To, raft.SnapshotFinish)
		}
	}
}

func (s *sim) busy() bool {
	if len(s.queue) > 0 {
		return true
	}
	for _, n := range s.nodes {
		if n.rn.HasReady() {
			return true
		}
	}
	return false
}

func (s *sim) state() {
	for _, id := range s.ids() {
		n := s.nodes[id]
		st := n.rn.Status()
		fi, _ := n.st.FirstIndex()
		li, _ := n.st.LastIndex()
		fmt.Fprintf(s.out, "S %d t=%d v=%d c=%d a=%d lead=%d st=%d fi=%d li=%d\n", id, st.HardState.Term, st.HardState.Vote,
			st.HardState.Commit, st.Applied, st.SoftState.Lead, int(st.SoftState.RaftState), fi, li)
		if st.SoftState.RaftState == raft.StateLeader {
			var pids []uint64
			for k := range st.Progress {
				pids = append(pids, k)
			}
			sort.Slice(pids, func(i, j int) bool { return pids[i] < pids[j] })
			for _, k := range pids {
				p := st.Progress[k]
				fmt.Fprintf(s.out, "P %d %d m=%d n=%d s=%s w=%v ps=%d ra=%v l=%v\n", id, k, p.Match, p.Next, p.State, p.IsPaused(), p.PendingSnapshot, p.RecentActive, p.IsLearner)
			}
		}
	}
}

func runSim(in *bufio.Scanner, out *bufio.Writer) {
	raft.SetLogger(&raft.DefaultLogger{Logger: log.New(ioutil.Discard, "", 0)})
	s := &sim{nodes: map[uint64]*simNode{}, out: out}
	defer out.Flush()
	defer func() {
		if r := recover(); r != nil {
			fmt.Fprintln(out, "PANIC")
			fmt.Fprintln(os.Stderr, "sim panic:", r)
		}
	}()
	for in.Scan() {
		line := strings.TrimSpace(in.Text())
		if line == "" || strings.HasPrefix(line, "#") {
			continue
		}
		fmt.Fprintf(out, "> %s\n", line)
		f := strings.Fields(line)
		a := func(i int) uint64 { return u64(f[i]) }
		switch f[0] {
		case "new":
			n := int(a(1))
			s.cq, s.pv = a(2) != 0, a(3) != 0
			s.maxsize, s.maxinfl = a(4), int(a(5))
			var peers []raft.Peer
			for i := 1; i <= n; i++ {
				peers = append(peers, raft.Peer{ID: uint64(i)})
			}
			for i := 1; i <= n; i++ {
				st := raft.NewMemoryStorage()
				rn, err := raft.NewRawNode(s.config(uint64(i), st, 0), peers)
				if err != nil {
					panic(err)
				}
				var nodes []uint64
				for _, p := range peers {
					nodes = append(nodes, p.ID)
				}
				s.nodes[uint64(i)] = &simNode{rn: rn, st: st, cs: raftpb.ConfState{Nodes: nodes}}
			}
		case "campaign":
			err := s.nodes[a(1)].rn.Campaign()
			fmt.Fprintf(out, "E %v\n", err)
		case "propose":
			l := int(a(2))
			d := fmt.Sprintf("d%d", s.seq)
			s.seq++
			for len(d) < l {
				d += "x"
			}
			err := s.nodes[a(1)].rn.Propose([]byte(d))
			fmt.Fprintf(out, "E %v\n", err)
		case "conf":
			var t raftpb.ConfChangeType
			switch f[2] {
			case "add":
				t = raftpb.ConfChangeAddNode
			case "learner":
				t = raftpb.ConfChangeAddLearnerNode
			case "remove":
				t = raftpb.ConfChangeRemoveNode
			case "update":
				t = raftpb.ConfChangeUpdateNode
			}
			cc := raftpb.ConfChange{Type: t, NodeID: a(3), Context: []byte(fmt.Sprintf("ctx%d", a(3)))}
			err := s.nodes[a(1)].rn.ProposeConfChange(cc)
			fmt.Fprintf(out, "E %v\n", err)
		case "seed":
			raft.SeededTimeoutSeed = u64(f[1])
		case "tickall":
			for k := uint64(0); k < a(1); k++ {
				for _, id := range s.ids() {
					s.nodes[id].rn.Tick()
				}
			}
		case "tickleaders":
			for k := uint64(0); k < a(1); k++ {
				for _, id := range s.ids() {
					n := s.nodes[id]
					if n.rn.Status().SoftState.RaftState == raft.StateLeader {
						n.rn.Tick()
					}
				}
			}
		case "isolate":
			s.nodes[a(1)].isolated = true
		case "heal":
			s.nodes[a(1)].isolated = false
		case "loseall":
			s.queue = nil
		case "compact":
			n := s.nodes[a(1)]
			if n.applied > 0 {
				cs := n.cs
				if _, err := n.st.CreateSnapshot(n.applied, &cs, []byte(fmt.Sprintf("snap%d", n.applied))); err == nil {
					n.st.Compact(n.applied)
				}
			}
		case "transfer":
			s.nodes[a(1)].rn.TransferLeader(a(2))
		case "readindex":
			s.seq++
			s.nodes[a(1)].rn.ReadIndex([]byte(fmt.Sprintf("rctx%d", s.seq)))
		case "unreachable":
			s.nodes[a(1)].rn.ReportUnreachable(a(2))
		case "snapfail":
			s.nodes[a(1)].rn.ReportSnapshot(a(2), raft.SnapshotFailure)
		case "addnode":
			id := a(1)
			st := raft.NewMemoryStorage()
			rn, err := raft.NewRawNode(s.config(id, st, 0), nil)
			if err != nil {
				panic(err)
			}
			s.nodes[id] = &simNode{rn: rn, st: st}
		case "restart":
			n := s.nodes[a(1)]
			rn, err := raft.NewRawNode(s.config(a(1), n.st, 0), nil)
			if err != nil {
				panic(err)
			}
			n.rn = rn
			n.applied = 0
		case "step":
			s.round()
		case "run":
			rounds := 0
			for rounds < 60 && s.busy() {
				s.round()
				rounds++
			}
			fmt.Fprintf(out, "RUN %d\n", rounds)
		default:
			die("unknown sim command %q", f[0])
		}
		s.state()
	}
}

package main

import (
	"bufio"
	"context"
	"encoding/hex"
	"fmt"
	"net/http"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/coreos/etcd/etcdserver/stats"
	"github.com/coreos/etcd/pkg/types"
	"github.com/coreos/etcd/raft/raftpb"
	"github.com/coreos/etcd/rafthttp"
	etcdRaft "github.com/coreos/etcd/raft"
)

// A rafthttp.Transport exactly as raft/handler.go builds it, driven over stdin/stdout so a Rust
// transport can be put in one cluster with it.
//
//   rafthttp-node <idhex> <clusterhex> <listen host:port>
//
// stdin:  send <hex pb Message> | addpeer <idhex> <url> | removepeer <idhex> | removed <idhex> |
//         urls <url,...> | active | sleep <ms> | quit
// stdout: READY | RECV <hex> | UNREACH <idhex> | SNAP <idhex> <status> | ERRC <text> | ACTIVE <n>

type rhRaft struct {
	mu      sync.Mutex
	out     *bufio.Writer
	removed map[uint64]bool
}

func (r *rhRaft) line(f string, a ...interface{}) {
	r.mu.Lock()
	defer r.mu.Unlock()
	fmt.Fprintf(r.out, f+"\n", a...)
	r.out.Flush()
}

func (r *rhRaft) Process(ctx context.Context, m raftpb.Message) error {
	b, err := m.Marshal()
	if err != nil {
		return err
	}
	r.line("RECV %s", hex.EncodeToString(b))
	return nil
}
func (r *rhRaft) IsIDRemoved(id uint64) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.removed[id]
}
func (r *rhRaft) ReportUnreachable(id uint64) { r.line("UNREACH %x", id) }
func (r *rhRaft) ReportSnapshot(id uint64, s etcdRaft.SnapshotStatus) {
	r.line("SNAP %x %d", id, int(s))
}

func mustID(s string) types.ID {
	v, err := strconv.ParseUint(s, 16, 64)
	if err != nil {
		die("bad id %q", s)
	}
	return types.ID(v)
}

func runRafthttp(id, cid types.ID, listen string, in *bufio.Scanner, out *bufio.Writer) {
	r := &rhRaft{out: out, removed: map[uint64]bool{}}
	ids := id.String()
	tr := &rafthttp.Transport{
		ID:          id,
		ClusterID:   cid,
		Raft:        r,
		ServerStats: stats.NewServerStats(ids, ids),
		LeaderStats: stats.NewLeaderStats(strconv.Itoa(int(id))),
		ErrorC:      make(chan error, 8),
	}
	tr.Start()
	go func() {
		for e := range tr.ErrorC {
			r.line("ERRC %v", e)
		}
	}()
	go func() {
		if err := (&http.Server{Addr: listen, Handler: tr.Handler()}).ListenAndServe(); err != nil {
			die("serve: %v", err)
		}
	}()
	time.Sleep(200 * time.Millisecond)
	r.line("READY")
	for in.Scan() {
		f := strings.Fields(in.Text())
		if len(f) == 0 {
			continue
		}
		switch f[0] {
		case "send":
			b, _ := hex.DecodeString(f[1])
			var m raftpb.Message
			if err := m.Unmarshal(b); err != nil {
				die("send: %v", err)
			}
			tr.Send([]raftpb.Message{m})
		case "addpeer":
			u := types.MustNewURLs([]string{f[2]})
			tr.AddPeer(mustID(f[1]), u.StringSlice())
		case "urls":
			// Quorum's setLocalAddress: advertised in X-PeerURLs to every recipient
			tr.URLs = types.MustNewURLs(strings.Split(f[1], ","))
		case "removepeer":
			tr.RemovePeer(mustID(f[1]))
		case "removed":
			r.mu.Lock()
			r.removed[uint64(mustID(f[1]))] = true
			r.mu.Unlock()
		case "active":
			r.line("ACTIVE %d", tr.ActivePeers())
		case "sleep":
			ms, _ := strconv.Atoi(f[1])
			time.Sleep(time.Duration(ms) * time.Millisecond)
		case "quit":
			tr.Stop()
			r.line("BYE")
			os.Exit(0)
		}
	}
}

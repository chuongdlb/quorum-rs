package main

// Pairs of Go p2p servers with each other as static peers, started together; the first dial of
// each side waits at a per-pair barrier so that both sides dial in the same instant (the
// "crossing" start of five nodes launched together). One JSON line per pair: the time from the
// start until both see a peer (-1 after the limit).
// Usage: meshgate <pairs> <concurrency> <limit_s> <gate 0|1> [skew_us]

import (
	"context"
	"crypto/ecdsa"
	"fmt"
	"net"
	"os"
	"strconv"
	"sync"
	"sync/atomic"
	"time"

	"github.com/ethereum/go-ethereum/crypto"
	"github.com/ethereum/go-ethereum/log"
	"github.com/ethereum/go-ethereum/p2p"
	"github.com/ethereum/go-ethereum/p2p/enode"
)

func freePort() int {
	l, _ := net.Listen("tcp", "127.0.0.1:0")
	defer l.Close()
	return l.Addr().(*net.TCPAddr).Port
}

func proto() []p2p.Protocol {
	return []p2p.Protocol{{Name: "eth", Version: 66, Length: 17, Run: func(p *p2p.Peer, rw p2p.MsgReadWriter) error {
		for {
			m, err := rw.ReadMsg()
			if err != nil {
				return err
			}
			m.Discard()
		}
	}}}
}

type gate struct {
	n  int32
	ch chan struct{}
}

type gatedDialer struct {
	skew  time.Duration
	g     *gate
	first sync.Once
	d     net.Dialer
}

func (d *gatedDialer) Dial(ctx context.Context, dest *enode.Node) (net.Conn, error) {
	d.first.Do(func() {
		if atomic.AddInt32(&d.g.n, 1) == 2 {
			close(d.g.ch)
		}
		select {
		case <-d.g.ch:
		case <-time.After(2 * time.Second):
		}
		if d.skew > 0 {
			time.Sleep(d.skew)
		}
	})
	return d.dial(ctx, dest)
}

func (d *gatedDialer) dial(ctx context.Context, dest *enode.Node) (net.Conn, error) {
	return d.d.DialContext(ctx, "tcp", (&net.TCPAddr{IP: dest.IP(), Port: dest.TCP()}).String())
}

func main() {
	log.Root().SetHandler(log.DiscardHandler())
	pairs, _ := strconv.Atoi(os.Args[1])
	conc, _ := strconv.Atoi(os.Args[2])
	limit, _ := strconv.Atoi(os.Args[3])
	gated := os.Args[4] == "1"
	skewUs := 0
	if len(os.Args) > 5 {
		skewUs, _ = strconv.Atoi(os.Args[5])
	}
	sem := make(chan struct{}, conc)
	var wg sync.WaitGroup
	var mu sync.Mutex
	for i := 0; i < pairs; i++ {
		sem <- struct{}{}
		wg.Add(1)
		go func() {
			defer wg.Done()
			defer func() { <-sem }()
			ka, _ := crypto.GenerateKey()
			kb, _ := crypto.GenerateKey()
			pa, pb := freePort(), freePort()
			node := func(k *ecdsa.PrivateKey, port int) *enode.Node {
				return enode.NewV4(&k.PublicKey, net.ParseIP("127.0.0.1"), port, 0)
			}
			na, nb := node(ka, pa), node(kb, pb)
			g := &gate{ch: make(chan struct{})}
			mk := func(k *ecdsa.PrivateKey, port int, static *enode.Node, skew time.Duration) *p2p.Server {
				c := p2p.Config{PrivateKey: k, MaxPeers: 10, NoDiscovery: true, ListenAddr: fmt.Sprintf("127.0.0.1:%d", port), Protocols: proto(), StaticNodes: []*enode.Node{static}, Name: "mesh"}
				if gated {
					c.Dialer = &gatedDialer{g: g, skew: skew}
				}
				return &p2p.Server{Config: c}
			}
			sa, sb := mk(ka, pa, nb, 0), mk(kb, pb, na, time.Duration(skewUs)*time.Microsecond)
			start := time.Now()
			var sw sync.WaitGroup
			sw.Add(2)
			go func() { sa.Start(); sw.Done() }()
			go func() { sb.Start(); sw.Done() }()
			sw.Wait()
			ok := -1.0
			for time.Since(start) < time.Duration(limit)*time.Second {
				if sa.PeerCount() >= 1 && sb.PeerCount() >= 1 {
					ok = time.Since(start).Seconds()
					break
				}
				time.Sleep(5 * time.Millisecond)
			}
			mu.Lock()
			fmt.Printf("{\"impl\":\"go\",\"connected_s\":%.3f}\n", ok)
			mu.Unlock()
			sa.Stop()
			sb.Stop()
		}()
	}
	wg.Wait()
}

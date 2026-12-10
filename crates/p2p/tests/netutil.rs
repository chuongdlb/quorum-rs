//! Ports of p2p/netutil/*_test.go.

use quorum_common::duration::Duration;
use quorum_common::mclock::Simulated;
use quorum_p2p::netutil::*;
use std::net::IpAddr;
use std::sync::Arc;

fn ip(s: &str) -> IpAddr {
    s.parse().unwrap_or_else(|_| panic!("invalid {s}"))
}

#[test]
fn parse_netlist() {
    // "" -> empty list
    assert_eq!(Netlist::parse("").unwrap(), Netlist(vec![]));
    let l = Netlist::parse("127.0.0.0/8").unwrap();
    assert_eq!(l.0, vec![IpNet { ip: vec![127, 0, 0, 0], mask: cidr_mask(8, 32).unwrap() }]);
    let err = Netlist::parse("127.0.0.0/44").unwrap_err();
    assert_eq!(err, ParseError { typ: "CIDR address".into(), text: "127.0.0.0/44".into() });
    assert_eq!(err.to_string(), "invalid CIDR address: 127.0.0.0/44");
    let l = Netlist::parse("127.0.0.0/16, 23.23.23.23/24,").unwrap();
    assert_eq!(
        l.0,
        vec![
            IpNet { ip: vec![127, 0, 0, 0], mask: cidr_mask(16, 32).unwrap() },
            IpNet { ip: vec![23, 23, 23, 0], mask: cidr_mask(24, 32).unwrap() },
        ]
    );
}

fn check_contains(f: impl Fn(&IpAddr) -> bool, inc: &[&str], exc: &[&str]) {
    for s in inc {
        assert!(f(&ip(s)), "returned false for included address {s}");
    }
    for s in exc {
        assert!(!f(&ip(s)), "returned true for excluded address {s}");
    }
}

#[test]
fn nil_netlist_contains() {
    check_contains(|i| netlist_contains(None, i), &[], &["1.2.3.4"]);
}

#[test]
fn is_lan_test() {
    check_contains(
        is_lan,
        &[
            "0.0.0.0",
            "0.2.0.8",
            "127.0.0.1",
            "10.0.1.1",
            "10.22.0.3",
            "172.31.252.251",
            "192.168.1.4",
            "fe80::f4a1:8eff:fec5:9d9d",
            "febf::ab32:2233",
            "fc00::4",
        ],
        &["192.0.2.1", "1.0.0.0", "172.32.0.1", "fec0::2233"],
    );
}

#[test]
fn is_special_network_test() {
    check_contains(
        is_special_network,
        &[
            "192.0.2.1",
            "192.0.2.44",
            "2001:db8:85a3:8d3:1319:8a2e:370:7348",
            "255.255.255.255",
            "224.0.0.22", // IPv4 multicast
            "ff05::1:3",  // IPv6 multicast
        ],
        &["192.0.3.1", "1.0.0.0", "172.32.0.1", "fec0::2233"],
    );
}

#[test]
fn check_relay_ip_test() {
    use RelayError::*;
    let tests: [(&str, &str, Option<RelayError>); 14] = [
        ("127.0.0.1", "0.0.0.0", Some(Unspecified)),
        ("192.168.0.1", "0.0.0.0", Some(Unspecified)),
        ("23.55.1.242", "0.0.0.0", Some(Unspecified)),
        ("127.0.0.1", "255.255.255.255", Some(Special)),
        ("192.168.0.1", "255.255.255.255", Some(Special)),
        ("23.55.1.242", "255.255.255.255", Some(Special)),
        ("192.168.0.1", "127.0.2.19", Some(Loopback)),
        ("23.55.1.242", "192.168.0.1", Some(Lan)),
        ("127.0.0.1", "127.0.2.19", None),
        ("127.0.0.1", "192.168.0.1", None),
        ("127.0.0.1", "23.55.1.242", None),
        ("192.168.0.1", "192.168.0.1", None),
        ("192.168.0.1", "23.55.1.242", None),
        ("23.55.1.242", "23.55.1.242", None),
    ];
    for (sender, addr, want) in tests {
        assert_eq!(check_relay_ip(&ip(sender), &ip(addr)).err(), want, "{addr} from {sender}");
    }
    // invalid length (not representable as IpAddr)
    assert_eq!(check_relay_ip_bytes(&ip("1.2.3.4"), &[1, 2, 3]), Err(RelayError::Invalid));
    assert_eq!(RelayError::Invalid.to_string(), "invalid IP");
    assert_eq!(RelayError::Unspecified.to_string(), "zero address");
    assert_eq!(RelayError::Special.to_string(), "special network");
    assert_eq!(RelayError::Loopback.to_string(), "loopback address from non-loopback host");
    assert_eq!(RelayError::Lan.to_string(), "LAN address from WAN host");
}

#[test]
fn same_net_test() {
    let tests = [
        ("0.0.0.0", "0.0.0.0", 32, true),
        ("0.0.0.0", "0.0.0.1", 0, true),
        ("0.0.0.0", "0.0.0.1", 31, true),
        ("0.0.0.0", "0.0.0.1", 32, false),
        ("0.33.0.1", "0.34.0.2", 8, true),
        ("0.33.0.1", "0.34.0.2", 13, true),
        ("0.33.0.1", "0.34.0.2", 15, false),
    ];
    for (a, b, bits, want) in tests {
        assert_eq!(same_net(bits, &ip(a), &ip(b)), want, "SameNet({bits}, {a}, {b})");
    }
    // ExampleSameNet
    assert!(same_net(24, &ip("127.0.0.1"), &ip("127.0.0.3")));
    assert!(!same_net(24, &ip("127.3.0.1"), &ip("127.5.0.3")));
}

#[test]
fn distinct_net_set() {
    struct Op {
        add: &'static str,
        remove: &'static str,
        fails: bool,
    }
    let a = |s| Op { add: s, remove: "", fails: false };
    let f = |s| Op { add: s, remove: "", fails: true };
    let ops = [
        a("127.0.0.1"),
        a("127.0.0.2"),
        f("127.0.0.3"),
        a("127.32.0.1"),
        a("127.32.0.2"),
        f("127.32.0.3"),
        f("127.33.0.1"),
        a("127.34.0.1"),
        a("127.34.0.2"),
        f("127.34.0.3"),
        Op { add: "", remove: "127.0.0.1", fails: false },
        a("127.0.0.3"),
        f("127.0.0.3"),
    ];
    let mut set = DistinctNetSet::new(15, 2);
    for op in ops {
        if !op.add.is_empty() {
            assert_eq!(set.add(&ip(op.add)), !op.fails, "Add({})", op.add);
        } else {
            set.remove(&ip(op.remove));
        }
    }
    // ×N formatting of the final state
    assert_eq!(set.to_string(), "{127.0.0.0\u{d7}2 127.32.0.0\u{d7}2 127.34.0.0\u{d7}2}");
}

#[test]
fn distinct_net_set_add_remove() {
    let mut st = 0x2545F4914F6CDD1Du64;
    let mut next = || {
        st ^= st << 13;
        st ^= st >> 7;
        st ^= st << 17;
        st
    };
    for _ in 0..500 {
        let n = next() % 20;
        let ips: Vec<IpAddr> = (0..n)
            .map(|_| {
                if next() % 2 == 0 {
                    IpAddr::from((next() as u32).to_be_bytes())
                } else {
                    let mut b = [0u8; 16];
                    b[..8].copy_from_slice(&next().to_be_bytes());
                    b[8..].copy_from_slice(&next().to_be_bytes());
                    IpAddr::from(b)
                }
            })
            .collect();
        let mut s = DistinctNetSet::new(2, 3);
        for i in &ips {
            s.add(i);
        }
        for i in &ips {
            s.remove(i);
        }
        assert_eq!(s.len(), 0);
    }
}

// ---- iptrack_test.go

#[derive(Clone, Copy)]
enum Op {
    Statement,
    Contact,
    Predict,
    CheckFullCone,
}

fn run_ip_tracker_test(evs: &[(Op, i64, &str, &str)]) {
    let clock = Simulated::new();
    let mut it = IPTracker::new(Duration::SECOND * 10, Duration::SECOND * 10, 3);
    it.set_clock(Arc::new(clock.clone()));
    for (i, (op, time, ipv, from)) in evs.iter().enumerate() {
        use quorum_common::mclock::Clock;
        let evtime = Duration::MILLISECOND * *time;
        clock.run(evtime - Duration(clock.now().0));
        match op {
            Op::Statement => it.add_statement(from, ipv),
            Op::Contact => it.add_contact(from),
            Op::Predict => {
                let pred = it.predict_endpoint();
                assert_eq!(pred, *ipv, "op {i}: wrong prediction");
            }
            Op::CheckFullCone => {
                let pred = it.predict_full_cone_nat().to_string();
                assert_eq!(pred, *ipv, "op {i}: wrong prediction");
            }
        }
    }
}

#[test]
fn ip_tracker() {
    use Op::*;
    run_ip_tracker_test(&[
        (Predict, 0, "", ""),
        (Statement, 0, "127.0.0.1", "127.0.0.2"),
        (Predict, 1000, "", ""),
        (Statement, 1000, "127.0.0.1", "127.0.0.3"),
        (Predict, 1000, "", ""),
        (Statement, 1000, "127.0.0.1", "127.0.0.4"),
        (Predict, 1000, "127.0.0.1", ""),
    ]);
    run_ip_tracker_test(&[
        (Statement, 0, "127.0.0.1", "127.0.0.2"),
        (Statement, 2000, "127.0.0.1", "127.0.0.3"),
        (Statement, 3000, "127.0.0.1", "127.0.0.4"),
        (Predict, 10000, "127.0.0.1", ""),
        (Predict, 10001, "", ""), // first statement expired
        (Statement, 10100, "127.0.0.1", "127.0.0.2"),
        (Predict, 10200, "127.0.0.1", ""),
    ]);
    run_ip_tracker_test(&[
        (Contact, 0, "", "127.0.0.2"),
        (Statement, 10, "127.0.0.1", "127.0.0.2"),
        (Contact, 2000, "", "127.0.0.3"),
        (Statement, 2010, "127.0.0.1", "127.0.0.3"),
        (Contact, 3000, "", "127.0.0.4"),
        (Statement, 3010, "127.0.0.1", "127.0.0.4"),
        (CheckFullCone, 3500, "false", ""),
    ]);
    run_ip_tracker_test(&[
        (Contact, 0, "", "127.0.0.2"),
        (Statement, 10, "127.0.0.1", "127.0.0.2"),
        (Contact, 2000, "", "127.0.0.3"),
        (Statement, 2010, "127.0.0.1", "127.0.0.3"),
        (Statement, 3000, "127.0.0.1", "127.0.0.4"),
        (Contact, 3010, "", "127.0.0.4"),
        (CheckFullCone, 3500, "true", ""),
    ]);
}

#[test]
fn ip_tracker_force_gc() {
    let clock = Simulated::new();
    let window = Duration::SECOND * 10;
    let rate = Duration::MILLISECOND * 50;
    let max = (window.0 / rate.0) as usize + 1;
    let mut it = IPTracker::new(window, window, 3);
    it.set_clock(Arc::new(clock.clone()));
    let mut st = 0x9E3779B97F4A7C15u64;
    for _ in 0..5 * max {
        st ^= st << 13;
        st ^= st >> 7;
        st ^= st << 17;
        let e1 = format!("{:08x}", st >> 32);
        let e2 = format!("{:08x}", st & 0xffff_ffff);
        it.add_statement(&e1, &e2);
        it.add_contact(&e1);
        clock.run(rate);
    }
    assert!(it.contact_len() <= 2 * max, "contacts not GCed, have {}", it.contact_len());
    assert!(it.statements_len() <= 2 * max, "statements not GCed, have {}", it.statements_len());
}

// ---- error_test.go

#[test]
fn is_packet_too_big_test() {
    use std::net::UdpSocket;
    let listener = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
    sender.connect(listener.local_addr().unwrap()).unwrap();
    listener.set_read_timeout(Some(std::time::Duration::from_secs(1))).unwrap();
    let (send_n, recv_n) = (1800usize, 300usize);
    for _ in 0..20 {
        let buf: Vec<u8> = (0..send_n).map(|i| i as u8).collect();
        sender.send(&buf).unwrap();
        let mut rb = vec![0u8; recv_n];
        match listener.recv_from(&mut rb) {
            Err(e) => {
                if is_timeout(&e) {
                    continue;
                }
                assert!(is_packet_too_big(&e), "unexpected read error: {e}");
            }
            Ok((n, _)) => {
                assert_eq!(n, recv_n, "short read");
                for (i, b) in rb.iter().enumerate() {
                    assert_eq!(*b, i as u8, "error in pattern");
                }
            }
        }
    }
}

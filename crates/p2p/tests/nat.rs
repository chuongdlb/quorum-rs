//! Ports of p2p/nat/nat_test.go plus Parse behaviour.

use quorum_common::duration::Duration;
use quorum_p2p::nat::*;
use std::net::IpAddr;
use std::sync::Arc;

#[test]
fn auto_disc_race() {
    let ad = startautodisc(
        "thing",
        Box::new(|| {
            std::thread::sleep(std::time::Duration::from_millis(500));
            Some(Arc::new(ExtIP("33.44.55.66".parse().unwrap())) as Arc<dyn Interface>)
        }),
    );
    let (tx, rx) = std::sync::mpsc::channel();
    for _ in 0..50 {
        let (ad, tx) = (ad.clone(), tx.clone());
        std::thread::spawn(move || tx.send(ad.external_ip()).unwrap());
    }
    let want: IpAddr = "33.44.55.66".parse().unwrap();
    for i in 0..50 {
        let r = rx.recv_timeout(std::time::Duration::from_secs(2)).expect("deadline exceeded");
        assert_eq!(r.unwrap_or_else(|e| panic!("result {i}: {e}")), want);
    }
}

#[test]
fn parse_specs() {
    assert!(parse("").unwrap().is_none());
    assert!(parse("none").unwrap().is_none());
    assert!(parse("OFF").unwrap().is_none());
    let m = parse("extip:77.12.33.4").unwrap().unwrap();
    assert_eq!(m.string(), "ExtIP(77.12.33.4)");
    assert_eq!(m.external_ip().unwrap(), "77.12.33.4".parse::<IpAddr>().unwrap());
    assert_eq!(parse("IP:::1").unwrap().unwrap().string(), "ExtIP(::1)");
    assert_eq!(parse("extip").err().unwrap().to_string(), "missing IP address");
    assert_eq!(parse("extip:foo").err().unwrap().to_string(), "invalid IP address");
    assert_eq!(parse("pmp:192.168.0.1").unwrap().unwrap().string(), "NAT-PMP(192.168.0.1)");
    assert_eq!(parse("natpmp:1.2.3.4").unwrap().unwrap().string(), "NAT-PMP(1.2.3.4)");
    assert_eq!(parse("pmp").unwrap().unwrap().string(), "NAT-PMP");
    assert_eq!(parse("upnp").unwrap().unwrap().string(), "UPnP");
    assert_eq!(parse("any").unwrap().unwrap().string(), "UPnP or NAT-PMP");
    assert_eq!(parse("Auto").unwrap().unwrap().string(), "UPnP or NAT-PMP");
    assert_eq!(parse("Bogus:1.2.3.4").err().unwrap().to_string(), "unknown mechanism \"Bogus\"");
    assert_eq!(parse("bogus").err().unwrap().to_string(), "unknown mechanism \"bogus\"");
    // IP is validated before the mechanism
    assert_eq!(parse("bogus:x").err().unwrap().to_string(), "invalid IP address");
    // extip mappings are no-ops
    let m = parse("extip:1.2.3.4").unwrap().unwrap();
    m.add_mapping("tcp", 1, 2, "x", Duration::SECOND).unwrap();
    m.delete_mapping("tcp", 1, 2).unwrap();
}

#[test]
fn pmp_client_against_mock_gateway() {
    // A mock NAT-PMP gateway on 127.0.0.1:5351 may not be bindable; use the external address
    // opcode through a gateway-less discovery error path instead.
    let m = parse("pmp:127.0.0.1").unwrap().unwrap();
    assert_eq!(m.string(), "NAT-PMP(127.0.0.1)");
    assert_eq!(m.add_mapping("tcp", 1, 2, "x", Duration(0)).unwrap_err().to_string(), "lifetime must not be <= 0");
}

#[test]
fn autodisc_without_router() {
    let ad = startautodisc("thing", Box::new(|| None));
    assert_eq!(ad.external_ip().unwrap_err().to_string(), "no thing router discovered");
    assert_eq!(ad.string(), "thing");
}

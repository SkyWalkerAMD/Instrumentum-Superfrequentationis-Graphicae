use isg_protocol::{parse_json, read_frame, write_frame, Command, PciBdf, Request, MAX_FRAME};
use tokio::io::{duplex, AsyncWriteExt};

#[test]
fn automatic_offset_requires_positive_evidence_before_using_a_wider_scope() {
    use isg_protocol::{
        ClockDomain, DeviceCaps, OffsetApi, OffsetCaps, Setting, WriteSupport, AUTO_CLOCK_PSTATE,
    };
    let mut caps: DeviceCaps = serde_json::from_value(serde_json::json!({
        "identity":{"bdf":"0000:21:00.0","uuid":"GPU-test","name":"virtual","generation":1},
        "driver":"test","offsets":[],"power":null,"locked_clocks":null,"fans":[],
        "temperature_limit_c":null,"locked_clock_step_mhz":null,"locked_clock_readback":false,"capabilities":{}
    })).unwrap();
    let input: Setting = serde_json::from_value(
        serde_json::json!({"kind":"clock_offset","domain":"graphics","mhz":10}),
    )
    .unwrap();
    let domain = ClockDomain::Graphics;
    caps.offsets.push(OffsetCaps {
        domain,
        pstate: u32::MAX,
        api: OffsetApi::LegacyVfOffset,
        min_mhz: -100,
        max_mhz: 100,
        current_mhz: 0,
        step_mhz: None,
        write_support: WriteSupport::Untested,
    });
    assert!(caps.resolve_clock_setting(&input).is_err());
    caps.capabilities
        .insert("nvml.clock_offsets.getter".into(), "symbol_missing".into());
    assert_eq!(
        caps.resolve_clock_setting(&input).unwrap(),
        Setting::ClockOffset {
            domain,
            pstate: u32::MAX,
            mhz: 10
        }
    );
    assert_eq!(caps.resolve_offset_pstate(domain, 0).unwrap(), 0);
    caps.capabilities
        .insert("nvml.clock_offsets.getter".into(), "available".into());
    assert_eq!(
        caps.resolve_offset_pstate(domain, AUTO_CLOCK_PSTATE)
            .unwrap(),
        0
    );
}

#[test]
fn pci_addresses_share_one_canonical_spelling() {
    let a: PciBdf = "00000000:AF:1F.7".parse().unwrap();
    assert_eq!(a.as_str(), "0000:af:1f.7");
    let wide: PciBdf = "00010000:AF:00.0".parse().unwrap();
    assert_eq!(wide.as_str(), "00010000:af:00.0");
    assert_eq!(wide.to_string().parse::<PciBdf>().unwrap(), wide);
    for invalid in [
        "../dev",
        "0000:af:20.0",
        "0000:af:1f.8",
        "000010000:af:00.0",
        "0:ab:00.0",
    ] {
        assert!(invalid.parse::<PciBdf>().is_err(), "{invalid}");
    }
}

#[test]
fn duplicate_keys_and_nesting_are_rejected_before_dispatch() {
    assert!(parse_json(br#"{"outer":{"x":0,"x":1}}"#, 16).is_err());
    assert!(parse_json(b"[[[1]]]", 3).is_err());
    assert!(parse_json(b"[]{}", 4).is_err());
    assert!(parse_json(b"[[0]]", 3).is_ok());
}

#[test]
fn routing_checks_mutations_and_denies_extra_fields() {
    let req = |method: &str, params| Request {
        jsonrpc: "2.0".into(),
        id: 1,
        method: method.into(),
        params,
    };
    let device = "0000:21:00.0";
    assert!(!Command::decode(req("status", serde_json::json!({})))
        .unwrap()
        .requires_write());
    assert!(!Command::decode(req(
        "fan",
        serde_json::json!({"op":"status","device":device})
    ))
    .unwrap()
    .requires_write());
    assert!(Command::decode(req(
        "fan",
        serde_json::json!({"op":"auto","device":device,"index":0})
    ))
    .unwrap()
    .requires_write());
    assert!(Command::decode(req("status", serde_json::json!({"admin":true}))).is_err());
}

#[tokio::test]
async fn frames_round_trip_and_bounds_precede_allocation() {
    let (mut a, mut b) = duplex(1024);
    let value = serde_json::json!({"gpu":0});
    write_frame(&mut a, &value).await.unwrap();
    let raw = read_frame(&mut b).await.unwrap().unwrap();
    assert_eq!(parse_json(&raw, 8).unwrap(), value);
    a.write_all(&((MAX_FRAME + 1) as u32).to_be_bytes())
        .await
        .unwrap();
    assert!(read_frame(&mut b).await.is_err());
    drop(a);
    assert!(read_frame(&mut b).await.unwrap().is_none());
}

#[tokio::test]
async fn frame_boundaries_reject_zero_oversize_and_accept_exact_max_frame() {
    use std::io::ErrorKind as IoKind;

    // 1. length == 0 is rejected with InvalidData before reading payload.
    let (mut a, mut b) = duplex(64);
    a.write_all(&0_u32.to_be_bytes()).await.unwrap();
    let err = read_frame(&mut b).await.unwrap_err();
    assert_eq!(err.kind(), IoKind::InvalidData);

    // 2. Exact MAX_FRAME payload round-trips cleanly via write_frame + read_frame.
    // A JSON string of (MAX_FRAME - 2) ASCII characters encodes to exact MAX_FRAME bytes.
    let exact = "x".repeat(MAX_FRAME - 2);
    assert_eq!(serde_json::to_vec(&exact).unwrap().len(), MAX_FRAME);
    let (mut a, mut b) = duplex(MAX_FRAME + 64);
    write_frame(&mut a, &exact).await.unwrap();
    let raw = read_frame(&mut b).await.unwrap().unwrap();
    assert_eq!(raw.len(), MAX_FRAME);
    assert_eq!(
        parse_json(&raw, 4).unwrap(),
        serde_json::Value::String(exact)
    );

    // 3. write_frame refuses payloads exceeding MAX_FRAME (MAX_FRAME + 1) without writing bytes.
    let oversize = "x".repeat(MAX_FRAME - 1);
    assert_eq!(serde_json::to_vec(&oversize).unwrap().len(), MAX_FRAME + 1);
    let (mut a, mut b) = duplex(MAX_FRAME + 64);
    let err = write_frame(&mut a, &oversize).await.unwrap_err();
    assert_eq!(err.kind(), IoKind::InvalidData);
    drop(a);
    assert!(read_frame(&mut b).await.unwrap().is_none());
}

#[tokio::test]
async fn truncated_header_and_payload_return_unexpected_eof() {
    use std::io::ErrorKind as IoKind;

    // Truncated 1-, 2-, and 3-byte length headers return UnexpectedEof.
    for len in 1..=3 {
        let (mut a, mut b) = duplex(64);
        a.write_all(&[0_u8; 3][..len]).await.unwrap();
        drop(a);
        let err = read_frame(&mut b).await.unwrap_err();
        assert_eq!(err.kind(), IoKind::UnexpectedEof, "header bytes={len}");
    }

    // Valid length header followed by 0 payload bytes returns UnexpectedEof.
    let (mut a, mut b) = duplex(64);
    a.write_all(&16_u32.to_be_bytes()).await.unwrap();
    drop(a);
    let err = read_frame(&mut b).await.unwrap_err();
    assert_eq!(err.kind(), IoKind::UnexpectedEof);

    // Valid length header followed by a partial payload (len - 1 bytes) returns UnexpectedEof.
    let (mut a, mut b) = duplex(64);
    a.write_all(&16_u32.to_be_bytes()).await.unwrap();
    a.write_all(&[b'a'; 15]).await.unwrap();
    drop(a);
    let err = read_frame(&mut b).await.unwrap_err();
    assert_eq!(err.kind(), IoKind::UnexpectedEof);
}

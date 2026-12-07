use isg_protocol::{Command, DesktopCommand, EffectiveRole, Request, SimScenario, WhoAmI};
use serde_json::{json, Value};

fn request(method: &str, params: Value) -> Request {
    Request {
        jsonrpc: "2.0".into(),
        id: 71,
        method: method.into(),
        params,
    }
}

#[test]
fn roles_come_from_the_server_and_legacy_routing_stays_available() {
    let who = request("whoami", json!({}));
    assert!(!DesktopCommand::decode(&who)
        .unwrap()
        .unwrap()
        .requires_write());
    let forged = request("whoami", json!({"can_write": true}));
    assert_eq!(
        DesktopCommand::decode(&forged).unwrap().unwrap_err().code,
        -32602
    );
    let legacy = request("status", json!({}));
    assert!(DesktopCommand::decode(&legacy).is_none());
    assert!(matches!(
        Command::decode(legacy).unwrap(),
        Command::Status(_)
    ));
    assert_eq!(
        serde_json::to_value(WhoAmI {
            can_write: false,
            effective_role: EffectiveRole::Monitor,
            sim_mode: true,
        })
        .unwrap(),
        json!({"can_write":false,"effective_role":"monitor","sim_mode":true}),
    );
}

#[test]
fn scenario_and_acknowledgement_require_a_write_connection() {
    let scenario = request(
        "sim-scenario",
        json!({"device":"0000:21:00.0","scenario":"pin-imbalance"}),
    );
    let cmd = DesktopCommand::decode(&scenario).unwrap().unwrap();
    assert!(cmd.requires_write());
    assert!(
        matches!(cmd, DesktopCommand::SimScenario(p) if p.scenario == SimScenario::PinImbalance)
    );
    let ack = request("safeguard-ack", json!({"device":"0000:21:00.0"}));
    assert!(DesktopCommand::decode(&ack)
        .unwrap()
        .unwrap()
        .requires_write());
}

#[test]
fn cursor_identifies_both_the_epoch_and_publication() {
    let malformed = request("telemetry-delta", json!({"cursor":{"frame_seq":4}}));
    assert_eq!(
        DesktopCommand::decode(&malformed)
            .unwrap()
            .unwrap_err()
            .code,
        -32602
    );
    let mut good = request(
        "telemetry-delta",
        json!({"cursor":{"bus_epoch":9,"frame_seq":4}}),
    );
    let cmd = DesktopCommand::decode(&good).unwrap().unwrap();
    assert!(matches!(cmd, DesktopCommand::TelemetryDelta(p) if p.cursor.unwrap().bus_epoch == 9));
    good.id = 0;
    assert_eq!(
        DesktopCommand::decode(&good).unwrap().unwrap_err().code,
        -32600
    );
}

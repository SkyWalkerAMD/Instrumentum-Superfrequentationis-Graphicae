use isg_protocol::{Command, DesktopCommand, Request, V03Command};
use serde_json::{json, Value};

fn request(method: &str, params: Value) -> Request {
    Request {
        jsonrpc: "2.0".into(),
        id: 1,
        method: method.into(),
        params,
    }
}

#[test]
fn separate_methods_preserve_the_legacy_decoders() {
    let status = request("status", json!({}));
    let who = request("whoami", json!({}));
    assert!(V03Command::decode(&status).is_none());
    assert!(V03Command::decode(&who).is_none());
    assert!(matches!(Command::decode(status), Ok(Command::Status(_))));
    assert!(matches!(
        DesktopCommand::decode(&who),
        Some(Ok(DesktopCommand::Whoami(_)))
    ));
}

#[test]
fn new_write_methods_require_server_authority() {
    let bdf = "0000:21:00.0";
    for (name, params, write) in [
        ("scan-start", json!({"device":bdf}), true),
        ("scan-status", json!({"device":bdf}), false),
        ("scan-cancel", json!({"device":bdf,"job_id":3}), true),
        (
            "scan-apply-result",
            json!({"device":bdf,"job_id":3,"transaction":"trial"}),
            true,
        ),
        ("plugin-list", json!({}), false),
        ("plugin-status", json!({"provider":"sample"}), false),
        ("plugin-register", json!({"provider":"sample"}), true),
        ("record-start", json!({}), true),
        ("record-stop", json!({}), true),
        ("record-status", json!({}), false),
        (
            "record-read",
            json!({"recording_id":1,"offset":0,"limit":1024}),
            false,
        ),
    ] {
        let command = V03Command::decode(&request(name, params)).unwrap().unwrap();
        assert_eq!(command.requires_write(), write, "{name}");
    }
    let forged = request(
        "plugin-register",
        json!({"provider":"sample","executable":"arbitrary"}),
    );
    assert_eq!(
        V03Command::decode(&forged).unwrap().unwrap_err().code,
        -32602
    );
    let mut invalid = request("plugin-list", json!({}));
    invalid.id = 0;
    assert_eq!(
        V03Command::decode(&invalid).unwrap().unwrap_err().code,
        -32600
    );
}

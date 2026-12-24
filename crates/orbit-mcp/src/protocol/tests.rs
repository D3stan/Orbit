use super::*;
use std::io::BufReader;

fn replies(bytes: &[u8]) -> Vec<Value> {
    let mut out = Vec::new();
    let shares = Shares::default();
    serve(BufReader::with_capacity(37, bytes), &mut out, &shares).unwrap();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

const PING: &str = r#"{"jsonrpc":"2.0","method":"ping","id":7}"#;
const INIT: &str = r#"{"jsonrpc":"2.0","method":"initialize","id":"init","params":{"protocolVersion":"2025-11-25"}}"#;

#[test]
fn frame_limits_recover_and_process_unterminated_last_frame() {
    let mut input = b"\n\r\n\xff\n".to_vec();
    input.extend(PING.bytes());
    input.extend(std::iter::repeat_n(b' ', MAX_REQUEST - PING.len()));
    input.push(b'\n');
    input.extend(std::iter::repeat_n(b'x', MAX_REQUEST * 3));
    input.extend(format!("\n{PING}").bytes());
    let r = replies(&input);
    assert_eq!(r.len(), 4);
    assert_eq!(r[0]["error"]["code"], -32700);
    assert_eq!(r[1], json!({"jsonrpc":"2.0","id":7,"result":{}}));
    assert_eq!(r[2]["error"]["code"], -32600);
    assert_eq!(r[3], r[1]);
}

#[test]
fn enforce_depth_duplicate_and_id_limits() {
    let deep = format!("{}{}", "[".repeat(33), "]".repeat(33));
    let mut input = format!("{deep}\n{PING} {PING}\n{INIT}\n");
    input.push_str(r#"{"jsonrpc":"2.0","id":2,"method":"ping","meth\u006fd":"ping"}
{"jsonrpc":"2.0","id":3,"method":"ping","params":{"x":1,"x":2}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"orbit_volumes","arguments":{"x":1,"x":2}}}
"#);
    for id in [
        json!(null),
        json!(true),
        json!(0.5),
        json!(u64::MAX),
        json!("a".repeat(4097)),
    ] {
        input.push_str(&format!(
            "{}\n",
            json!({"jsonrpc":"2.0","method":"ping","id":id})
        ));
    }
    let r = replies(input.as_bytes());
    assert_eq!(r.len(), 11);
    assert_eq!(r[0]["error"]["code"], -32700);
    assert_eq!(r[1]["error"]["code"], -32700);
    assert_eq!(r[3]["error"]["code"], -32600);
    assert_eq!(r[4]["error"]["code"], -32602);
    assert_eq!(r[5]["error"]["code"], -32602);
    for invalid in &r[6..] {
        assert_eq!(invalid["error"]["code"], -32600);
        assert_eq!(invalid["id"], Value::Null);
    }
}

#[test]
fn handshake_errors_notifications_and_discovery() {
    let input = [
        r#"{"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"initialize"}"#,
        INIT,
        INIT,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","method":"tools/call","params":[]}"#,
        r#"{"jsonrpc":"2.0","id":3,"result":{}}"#,
        r#"{"jsonrpc":"2.0","id":4,"error":{}}"#,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/list","params":{"cursor":"bad"}}"#,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"orbit_scan"}}"#,
        r#"{"jsonrpc":"2.0","id":8,"method":"unknown"}"#,
    ]
    .join("\n");
    let r = replies(input.as_bytes());
    assert_eq!(r.len(), 8);
    assert_eq!(r[0]["error"]["code"], -32002);
    assert_eq!(r[1]["error"]["code"], -32602);
    assert_eq!(r[2]["result"]["protocolVersion"], LATEST);
    assert_eq!(r[2]["id"], "init");
    assert_eq!(r[3]["error"]["code"], -32600);
    let tools = r[4]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    for tool in tools {
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["annotations"]["destructiveHint"], false);
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        let params = &tool["inputSchema"]["properties"];
        if params.get("path").is_some() {
            assert_eq!(params["path"]["type"], "string");
            assert_eq!(params["sortBy"]["default"], "allocated");
            assert_eq!(params["sortBy"]["enum"], json!(["allocated", "logical"]));
        }
        if params.get("limit").is_some() {
            assert_eq!(params["offset"]["default"], 0);
            assert_eq!(params["limit"]["maximum"], 500);
        }
    }
    let browse = tools.iter().find(|t| t["name"] == "orbit_browse").unwrap();
    assert_eq!(
        browse["inputSchema"]["properties"]["parent"]["default"],
        "5"
    );
    assert_eq!(r[5]["error"]["code"], -32602);
    assert_eq!(r[6]["error"]["code"], -32602);
    assert_eq!(r[7]["error"]["code"], -32601);
}

#[test]
fn version_negotiation_changes_only_tool_validation_errors() {
    for version in ["2024-11-05", "2025-03-26", "2025-06-18", LATEST, "future"] {
        let input = [
            INIT.replace(LATEST, version),
            json!({"jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{"name":"orbit_find", "arguments":{"volume":"C:"}}}).to_string(),
            json!({"jsonrpc":"2.0", "id":2, "method":"tools/call", "params":{"name":"orbit_volumes", "arguments":[]}}).to_string(),
        ].join("\n");
        let r = replies(input.as_bytes());
        if matches!(version, LATEST | "future") {
            assert_eq!(r[0]["result"]["protocolVersion"], LATEST);
            assert_eq!(r[1]["result"]["isError"], true);
            assert!(
                r[1]["result"]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("query")
            );
        } else {
            assert_eq!(r[0]["result"]["protocolVersion"], version);
            assert_eq!(r[1]["error"]["code"], -32602);
        }
        assert_eq!(r[2]["error"]["code"], -32602);
    }
}

#[test]
fn bounded_result_serialization() {
    assert_eq!(
        encode(&"a".repeat(MAX_RESULT - 2)).unwrap().len(),
        MAX_RESULT
    );
    assert!(matches!(
        encode(&"a".repeat(MAX_RESULT - 1)),
        Err(tools::Failure::TooLarge)
    ));
}

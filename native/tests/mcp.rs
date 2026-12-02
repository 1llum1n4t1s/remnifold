mod support;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct Mcp {
    child: Child,
    input: Option<support::QueuedStdin>,
    output: mpsc::Receiver<Result<Value, String>>,
}
impl Mcp {
    fn send(&mut self, value: Value) {
        self.input
            .as_ref()
            .unwrap()
            .send(format!("{value}\n").into_bytes())
            .unwrap();
    }
    fn receive(&self) -> Value {
        self.output
            .recv_timeout(Duration::from_secs(10))
            .expect("bounded MCP response")
            .expect("bounded MCP output")
    }
    fn exchange(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let response = self.receive();
        assert_eq!(response["id"], id);
        response
    }
}
impl Drop for Mcp {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_mcp(endpoint: &str) -> Mcp {
    let mut command = Command::new(env!("CARGO_BIN_EXE_remnifold"));
    support::isolate(&mut command);
    let mut child = command
        .arg("mcp")
        .env("REMNIFOLD_API_URL", endpoint)
        .env("REMNIFOLD_API_KEY", "local-mcp-fixture-key")
        .env(
            "CODEX_HOME",
            std::env::temp_dir().join("remnifold-mcp-unused-config"),
        )
        .env(
            "REMNIFOLD_HOME",
            std::env::temp_dir().join("remnifold-mcp-unused-config"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = child.stdin.take();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(16);
    let err_tx = tx.clone();
    thread::spawn(move || {
        if support::read_limited(stderr).is_err() {
            let _ = err_tx.try_send(Err("MCP stderr exceeded its limit or failed".into()));
        }
    });
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut total = 0;
        loop {
            let mut line = Vec::new();
            match Read::by_ref(&mut reader)
                .take(8 * 1024 * 1024 + 1)
                .read_until(b'\n', &mut line)
            {
                Ok(0) => break,
                Ok(_) if line.len() <= 8 * 1024 * 1024 => (),
                _ => {
                    let _ =
                        tx.try_send(Err("MCP stdout frame exceeded its limit or failed".into()));
                    break;
                }
            }
            total += line.len();
            if total > 16 * 1024 * 1024 {
                let _ = tx.try_send(Err("MCP stdout exceeded its total limit".into()));
                break;
            }
            if let Ok(value) = serde_json::from_slice(&line) {
                if tx.try_send(Ok(value)).is_err() {
                    break;
                }
            }
        }
    });
    Mcp {
        child,
        input: input.map(support::QueuedStdin::new),
        output: rx,
    }
}

/// 接続できないエンドポイント。検証で弾かれる呼び出しはここへ到達しない。
const UNREACHABLE: &str = "http://127.0.0.1:9";

fn call(mcp: &mut Mcp, id: u64, name: &str, arguments: Value) -> Value {
    mcp.exchange(id, "tools/call", json!({"name":name,"arguments":arguments}))["result"].clone()
}

fn error_text(result: &Value) -> &str {
    assert_eq!(result["isError"], true, "{result}");
    result["content"][0]["text"].as_str().unwrap()
}

const GENERIC: &str = "Remnifold request failed. Check connection settings and tool arguments.";

mod call_tool_rejections {
    use super::*;

    fn rejected(name: &str, arguments: Value) -> String {
        let mut mcp = spawn_mcp(UNREACHABLE);
        error_text(&call(&mut mcp, 1, name, arguments)).to_owned()
    }

    fn at_most(key: &str, limit: usize) -> String {
        format!("{key} must be a nonempty string of at most {limit} characters.")
    }

    #[test]
    fn arguments_that_are_not_an_object() {
        assert_eq!(
            rejected("listSpaces", json!([])),
            "Tool arguments must be an object."
        );
    }

    #[test]
    fn an_empty_container_tag() {
        assert_eq!(
            rejected("listSpaces", json!({"containerTag":""})),
            at_most("containerTag", 160)
        );
    }

    #[test]
    fn a_container_tag_that_is_not_a_string() {
        assert_eq!(
            rejected("listSpaces", json!({"containerTag":7})),
            at_most("containerTag", 160)
        );
    }

    #[test]
    fn a_container_tag_of_one_hundred_sixty_one_characters() {
        assert_eq!(
            rejected("listSpaces", json!({"containerTag":"t".repeat(161)})),
            at_most("containerTag", 160)
        );
    }

    #[test]
    fn a_search_without_a_query() {
        assert_eq!(rejected("search_memory", json!({})), at_most("query", 1000));
    }

    #[test]
    fn a_query_of_one_thousand_and_two_utf16_units() {
        assert_eq!(
            rejected("search_memory", json!({"query":"😀".repeat(501)})),
            at_most("query", 1000)
        );
    }

    #[test]
    fn an_empty_session_id() {
        assert_eq!(
            rejected("search_memory", json!({"query":"q","sessionId":" "})),
            at_most("sessionId", 160)
        );
    }

    #[test]
    fn the_current_session_placeholder() {
        assert_eq!(
            rejected(
                "search_memory",
                json!({"query":"q","sessionId":" current "})
            ),
            "sessionId \"current\" is resolved only by the Remnifold Claude Code hook; pass the session ID."
        );
    }

    #[test]
    fn an_unknown_memory_action() {
        assert_eq!(
            rejected("add_memory", json!({"content":"c","action":"delete"})),
            "action must be save or forget."
        );
    }

    #[test]
    fn a_save_without_content() {
        assert_eq!(
            rejected("add_memory", json!({})),
            at_most("content", 200000)
        );
    }

    #[test]
    fn a_save_with_a_document_id() {
        assert_eq!(
            rejected("add_memory", json!({"content":"c","documentId":"d"})),
            "documentId is valid only when action is forget."
        );
    }

    #[test]
    fn a_forget_without_content_or_document_id() {
        assert_eq!(
            rejected("add_memory", json!({"action":"forget"})),
            "forget requires content or documentId."
        );
    }

    #[test]
    fn a_forget_with_a_document_id_of_sixty_five_characters() {
        assert_eq!(
            rejected(
                "add_memory",
                json!({"action":"forget","documentId":"d".repeat(65)})
            ),
            at_most("documentId", 64)
        );
    }

    #[test]
    fn a_consolidation_without_a_project_or_workspace() {
        assert_eq!(
            rejected("consolidate_memory", json!({})),
            "projectId or exactly one workspace root/sourceFolder is required."
        );
    }

    #[test]
    fn an_empty_project_id() {
        assert_eq!(
            rejected("consolidate_memory", json!({"projectId":""})),
            at_most("projectId", 160)
        );
    }

    #[test]
    fn a_page_of_zero() {
        assert_eq!(
            rejected("listMemories", json!({"page":0})),
            "page must be a positive integer."
        );
    }

    #[test]
    fn a_page_that_is_not_a_number() {
        assert_eq!(
            rejected("listDocuments", json!({"page":"2"})),
            "page must be a positive integer."
        );
    }

    #[test]
    fn a_limit_of_fifty_one_for_documents() {
        assert_eq!(
            rejected("listDocuments", json!({"limit":51})),
            "limit must be an integer from 1 through 50."
        );
    }

    #[test]
    fn a_limit_of_zero_for_memories() {
        assert_eq!(
            rejected("listMemories", json!({"limit":0})),
            "limit must be an integer from 1 through 50."
        );
    }

    #[test]
    fn a_limit_of_one_hundred_and_one_for_topics() {
        assert_eq!(
            rejected("listTopics", json!({"limit":101})),
            "limit must be an integer from 1 through 100."
        );
    }

    #[test]
    fn a_topic_of_eighty_one_characters() {
        assert_eq!(
            rejected("listMemories", json!({"topic":"t".repeat(81)})),
            at_most("topic", 80)
        );
    }

    #[test]
    fn a_document_read_without_an_id() {
        assert_eq!(
            rejected("getDocument", json!({})),
            "documentId must be a nonempty string."
        );
    }

    #[test]
    fn a_document_read_with_a_blank_id() {
        assert_eq!(
            rejected("getDocument", json!({"documentId":"  "})),
            "documentId must be a nonempty string."
        );
    }

    #[test]
    fn an_unknown_tool() {
        assert_eq!(rejected("nope", json!({})), "Unknown tool");
    }

    #[test]
    fn a_relative_source_folder() {
        assert_eq!(
            rejected("whoAmI", json!({"sourceFolder":"relative/path"})),
            "sourceFolder must be an absolute existing directory path."
        );
    }

    #[test]
    fn a_source_folder_that_is_not_a_string() {
        assert_eq!(
            rejected("whoAmI", json!({"sourceFolder":3})),
            "sourceFolder must be an absolute existing directory path."
        );
    }

    #[test]
    fn an_absolute_source_folder_that_does_not_exist() {
        let missing = std::env::temp_dir().join(format!("remnifold-mcp-missing-{}", uuid::Uuid::new_v4()));
        assert_eq!(
            rejected("whoAmI", json!({"sourceFolder":missing.to_string_lossy()})),
            "sourceFolder must be an absolute existing directory path."
        );
    }

    #[test]
    fn a_source_folder_that_is_a_file() {
        let file = std::env::current_exe().unwrap();
        assert_eq!(
            rejected("whoAmI", json!({"sourceFolder":file.to_string_lossy()})),
            "sourceFolder must be an absolute existing directory path."
        );
    }

    #[test]
    fn a_server_that_cannot_be_reached_is_reported_generically() {
        assert_eq!(rejected("listSpaces", json!({})), GENERIC);
    }
}

mod message_loop {
    use super::*;

    fn ping(mcp: &mut Mcp, id: u64) {
        assert_eq!(mcp.exchange(id, "ping", json!({}))["result"], json!({}));
    }

    #[test]
    fn a_line_over_one_mebibyte_is_dropped() {
        let mut mcp = spawn_mcp(UNREACHABLE);
        let mut line = vec![b'x'; 1024 * 1024 + 16];
        line.push(b'\n');
        mcp.input.as_ref().unwrap().send(line).unwrap();
        ping(&mut mcp, 1);
    }

    #[test]
    fn a_whitespace_only_line_is_ignored() {
        let mut mcp = spawn_mcp(UNREACHABLE);
        mcp.input
            .as_ref()
            .unwrap()
            .send(b" \t \n\n".to_vec())
            .unwrap();
        ping(&mut mcp, 1);
    }

    #[test]
    fn a_json_value_that_is_not_an_object_is_ignored() {
        let mut mcp = spawn_mcp(UNREACHABLE);
        mcp.input
            .as_ref()
            .unwrap()
            .send(b"[1,2]\n".to_vec())
            .unwrap();
        mcp.input.as_ref().unwrap().send(b"7\n".to_vec()).unwrap();
        ping(&mut mcp, 1);
    }

    #[test]
    fn a_response_to_a_request_nobody_made_is_ignored() {
        let mut mcp = spawn_mcp(UNREACHABLE);
        mcp.send(json!({"jsonrpc":"2.0","id":"remnifold-99","result":{"roots":[]}}));
        mcp.send(json!({"jsonrpc":"2.0","id":5,"result":{}}));
        ping(&mut mcp, 1);
    }

    #[test]
    fn a_notification_gets_no_reply() {
        let mut mcp = spawn_mcp(UNREACHABLE);
        mcp.send(json!({"jsonrpc":"2.0","method":"notifications/unknown"}));
        mcp.send(json!({"jsonrpc":"2.0","method":"notifications/roots/list_changed"}));
        ping(&mut mcp, 1);
    }

    #[test]
    fn a_tool_call_with_null_arguments_runs_with_an_empty_object() {
        let mut mcp = spawn_mcp(UNREACHABLE);
        let result =
            mcp.exchange(1, "tools/call", json!({"name":"nope","arguments":null}))["result"]
                .clone();
        assert_eq!(error_text(&result), "Unknown tool");
    }

    #[test]
    fn a_tool_call_without_arguments_runs_with_an_empty_object() {
        let mut mcp = spawn_mcp(UNREACHABLE);
        let result = mcp.exchange(1, "tools/call", json!({"name":"nope"}))["result"].clone();
        assert_eq!(error_text(&result), "Unknown tool");
    }

    #[test]
    fn initialize_without_roots_support_means_no_workspace() {
        let mut mcp = spawn_mcp(UNREACHABLE);
        mcp.exchange(1, "initialize", json!({"capabilities":{}}));
        let result = call(&mut mcp, 2, "consolidate_memory", json!({}));
        assert_eq!(
            error_text(&result),
            "projectId or exactly one workspace root/sourceFolder is required."
        );
    }

    #[test]
    fn the_server_stops_when_stdin_closes() {
        let mut mcp = spawn_mcp(UNREACHABLE);
        ping(&mut mcp, 1);
        mcp.input.take();
        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            if let Some(status) = mcp.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "server kept running");
            thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success());
    }
}

mod roots_context {
    use super::*;

    fn roots_uri(path: &std::path::Path) -> String {
        url::Url::from_directory_path(path).unwrap().to_string()
    }

    fn resolved_source(roots: Value) -> Value {
        let mut mcp = spawn_mcp(UNREACHABLE);
        mcp.exchange(1, "initialize", json!({"capabilities":{"roots":{}}}));
        mcp.send(json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"consolidate_memory","arguments":{}}}));
        let request = mcp.receive();
        assert_eq!(request["method"], "roots/list");
        mcp.send(json!({"jsonrpc":"2.0","id":request["id"],"result":{"roots":roots}}));
        let response = mcp.receive();
        assert_eq!(response["id"], 2);
        response["result"].clone()
    }

    const NO_WORKSPACE: &str = "projectId or exactly one workspace root/sourceFolder is required.";

    #[test]
    fn two_different_root_folders() {
        let here = std::env::current_dir().unwrap();
        let parent = here.parent().unwrap().to_path_buf();
        let result = resolved_source(json!([{"uri":roots_uri(&here)},{"uri":roots_uri(&parent)}]));
        assert_eq!(error_text(&result), NO_WORKSPACE);
    }

    #[test]
    fn no_root_folders() {
        assert_eq!(error_text(&resolved_source(json!([]))), NO_WORKSPACE);
    }

    #[test]
    fn a_root_folder_that_does_not_exist() {
        let missing = std::env::temp_dir().join(format!("remnifold-mcp-missing-{}", uuid::Uuid::new_v4()));
        let result = resolved_source(json!([{"uri":roots_uri(&missing)}]));
        assert_eq!(error_text(&result), NO_WORKSPACE);
    }

    #[test]
    fn the_folder_the_program_is_installed_in_is_not_a_workspace() {
        let install = std::path::PathBuf::from(env!("CARGO_BIN_EXE_remnifold"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let result = resolved_source(json!([{"uri":roots_uri(&install)}]));
        assert_eq!(error_text(&result), NO_WORKSPACE);
    }

    #[test]
    fn one_folder_listed_twice_is_one_workspace() {
        let here = std::env::current_dir().unwrap();
        let uri = roots_uri(&here);
        let result = resolved_source(json!([{"uri":uri},{"uri":uri},{"name":"no uri"}]));
        // 1 つに決まったので、プロジェクト ID を得て API（到達不能）まで進む。
        assert_eq!(error_text(&result), GENERIC);
    }
}

#[test]
fn real_mcp_transport_preserves_protocol_storage_and_roots() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let (requests_tx, requests_rx) = mpsc::channel();
    let fixture = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(25);
        for _ in 0..7 {
            let mut stream = support::accept_blocking(&listener, || Instant::now() < deadline)
                .expect("fixture accept timed out");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            let mut length = 0;
            let mut authenticated = false;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse::<usize>().unwrap();
                    }
                    if name.eq_ignore_ascii_case("authorization") {
                        authenticated = value.trim() == "Bearer local-mcp-fixture-key";
                    }
                }
            }
            assert!(authenticated);
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body: Value = if body.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&body).unwrap()
            };
            let response = if first.starts_with("POST /v3/documents ") {
                json!({"id":"saved-id","status":"created"})
            } else if first.starts_with("DELETE /v4/memories ") {
                json!({"id":"saved-id","message":"Forgotten"})
            } else if first.starts_with("POST /v4/consolidate ") {
                json!({"status":"consolidated","sourceCount":3})
            } else if first.starts_with("GET /v3/session ") {
                json!({"user":{"id":"owner","name":"Local"},"role":"owner","accessType":"api-key"})
            } else if first.starts_with("GET /v3/container-tags") {
                json!({"spaces":[{"containerTag":"memories","documentCount":1}],"pagination":{"hasMore":false}})
            } else if first.starts_with("POST /v4/search ") {
                let row = |id: &str, session: &str| {
                    json!({"id":id,"containerTag":"memories","metadata":{"sessionId":session,"memoryIndex":{"version":1,"title":"Selection state","description":"Selection state","sections":[],"recallable":true,"sourceKind":"conversation","sourceUpdatedAt":"2026-10-01T00:00:00Z"}}})
                };
                json!({"searchScope":"all-containers","searchedContainers":["memories"],"spaceDiscoveryComplete":true,"results":[row("other-doc","elsewhere"),row("mine-doc","mine")]})
            } else {
                panic!("unexpected fixture route {first}");
            };
            requests_tx.send((first, body)).unwrap();
            let encoded = response.to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{encoded}",encoded.len()).unwrap();
        }
    });
    let mut mcp = spawn_mcp(&endpoint);
    let initialize = mcp.exchange(
        1,
        "initialize",
        json!({"capabilities":{"roots":{}},"protocolVersion":"2099-01-01"}),
    );
    assert_eq!(initialize["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(
        initialize["result"]["serverInfo"]["version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        mcp.exchange(2, "tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        9
    );
    assert_eq!(mcp.exchange(3, "ping", json!({}))["result"], json!({}));
    assert_eq!(
        mcp.exchange(4, "resources/list", json!({}))["result"],
        json!({"resources":[]})
    );
    assert_eq!(
        mcp.exchange(5, "prompts/list", json!({}))["result"],
        json!({"prompts":[]})
    );
    assert_eq!(
        mcp.exchange(6, "unknown", json!({}))["error"]["code"],
        -32601
    );
    mcp.input
        .as_ref()
        .unwrap()
        .send(b"{bad-json\n".to_vec())
        .unwrap();
    assert_eq!(mcp.receive()["error"]["code"], -32700);
    mcp.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    let source = std::env::current_dir().unwrap().canonicalize().unwrap();
    let save = mcp.exchange(7,"tools/call",json!({"name":"add_memory","arguments":{"content":"日本語の保存内容","sourceFolder":source.to_string_lossy()}}));
    assert_eq!(save["result"]["structuredContent"]["id"], "saved-id");
    let (_, body) = requests_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(body["containerTag"], "memories");
    assert_eq!(body["metadata"]["sm_scope"], "project");
    assert!(
        body["metadata"]["sm_project_id"]
            .as_str()
            .unwrap()
            .starts_with("repo_")
    );
    assert_eq!(
        body["metadata"]["memoryIndex"]["sourceKind"],
        "explicit-memory"
    );
    let forget = mcp.exchange(
        8,
        "tools/call",
        json!({"name":"add_memory","arguments":{"action":"forget","documentId":" saved-id "}}),
    );
    assert_eq!(forget["result"]["structuredContent"]["action"], "forget");
    assert_eq!(
        requests_rx.recv_timeout(Duration::from_secs(5)).unwrap().1,
        json!({"containerTag":"memories","documentId":"saved-id"})
    );
    let consolidation = mcp.exchange(
        9,
        "tools/call",
        json!({"name":"consolidate_memory","arguments":{"projectId":"repo-explicit"}}),
    );
    assert_eq!(
        consolidation["result"]["structuredContent"]["sourceCount"],
        3
    );
    assert_eq!(
        requests_rx.recv_timeout(Duration::from_secs(5)).unwrap().1,
        json!({"projectId":"repo-explicit","force":true})
    );
    mcp.send(json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"whoAmI","arguments":{}}}));
    let roots = mcp.receive();
    assert_eq!(roots["method"], "roots/list");
    mcp.send(json!({"jsonrpc":"2.0","id":roots["id"],"result":{"roots":[{"uri":url::Url::from_directory_path(source).unwrap().as_str()}]}}));
    let identity = mcp.receive();
    assert_eq!(identity["id"], 10);
    assert_eq!(
        identity["result"]["structuredContent"]["workspaceSource"],
        "mcp-roots"
    );
    assert_eq!(
        identity["result"]["structuredContent"]["defaultStorageContainer"],
        "memories"
    );
    // 未解決の "current" は固定エラーで、検索リクエストを送らない。
    let unresolved = mcp.exchange(
        12,
        "tools/call",
        json!({"name":"search_memory","arguments":{"query":"Selection","sessionId":"current"}}),
    );
    assert_eq!(unresolved["result"]["isError"], true);
    assert!(
        unresolved["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("resolved only by the Remnifold Claude Code hook")
    );
    // 既定ではコンテナー一覧を省き、sessionId で他セッションの行を除く。
    let search = mcp.exchange(
        13,
        "tools/call",
        json!({"name":"search_memory","arguments":{"query":"Selection","sessionId":"mine"}}),
    );
    let structured = &search["result"]["structuredContent"];
    assert!(structured.get("searchedContainers").is_none());
    assert!(structured.get("profile").is_none());
    assert_eq!(structured["discoveredContainerCount"], 1);
    assert_eq!(structured["results"].as_array().unwrap().len(), 1);
    assert_eq!(structured["results"][0]["id"], "mine-doc");
    // whoAmI の GET 2 件が先に積まれているので、検索リクエストまで読み飛ばす。
    let (_, body) = loop {
        let request = requests_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        if request.0.starts_with("POST /v4/search ") {
            break request;
        }
    };
    assert_eq!(body["sessionId"], "mine");
    assert!(body.get("indexOnly").is_none());
    // includeProfile:true ではコンテナー一覧を従来どおり返す。
    let profiled = mcp.exchange(
        14,
        "tools/call",
        json!({"name":"search_memory","arguments":{"query":"Selection","sessionId":"mine","includeProfile":true}}),
    );
    let structured = &profiled["result"]["structuredContent"];
    assert_eq!(structured["searchedContainers"], json!(["memories"]));
    assert_eq!(structured["profile"]["containers"], json!(["memories"]));
    fixture.join().unwrap();
    let error = mcp.exchange(11,"tools/call",json!({"name":"add_memory","arguments":{"content":"local-mcp-fixture-key","sourceFolder":"relative/local-mcp-fixture-key"}}));
    assert_eq!(error["result"]["isError"], true);
    assert!(!error.to_string().contains("local-mcp-fixture-key"));
}

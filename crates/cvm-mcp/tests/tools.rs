//! M3 araçları, gerçek binary üzerinden: ilan edilen şemalar, yapılandırılmış çıktı, hata ayrımı, iki el sıkışma
//! biçimi ve çalışan sunucuya paralel bir senkronizasyon.

mod common;
use common::{check_schema, Client};

#[path = "../../cvm-sync/tests/common/mod.rs"]
mod git;
use git::{seed_cassandra_like, Env};

#[path = "../../cvm-sync/tests/common/provider.rs"]
mod provider;

use serde_json::{json, Value};

const TOOLS: [&str; 3] = ["get_item", "get_source_status", "search_knowledge"];

fn synced() -> Env {
    let mut env = Env::with(|r| {
        seed_cassandra_like(r);
    });
    env.engine().run_once(&mut env.writer).unwrap();
    env
}

fn tools(c: &mut Client) -> Vec<Value> {
    let r = c.request("tools/list", json!({}));
    r["result"]["tools"].as_array().unwrap().clone()
}

fn find<'a>(tools: &'a [Value], name: &str) -> &'a Value {
    tools.iter().find(|t| t["name"] == name).unwrap()
}

#[test]
fn three_read_only_tools_are_advertised_with_input_and_output_schemas() {
    let mut c = Client::ready(&[]);
    let tools = tools(&mut c);
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, TOOLS);
    for t in &tools {
        assert_eq!(t["annotations"]["readOnlyHint"], true, "{t}");
        assert!(t["description"].as_str().unwrap().len() > 40);
        assert_eq!(t["outputSchema"]["type"], "object");
        assert_eq!(
            t["inputSchema"]["additionalProperties"],
            json!(false),
            "a misspelled filter must not be ignored: {t}"
        );
        for (name, p) in t["inputSchema"]["properties"].as_object().unwrap() {
            assert!(p["description"].is_string(), "{name} has no description");
        }
        assert!(
            t["inputSchema"]["properties"]
                .get("scope_project")
                .is_none(),
            "the authorization scope is never an argument"
        );
    }
    let search = &find(&tools, "search_knowledge")["inputSchema"];
    assert_eq!(search["required"], json!(["query"]));
    assert_eq!(search["properties"]["limit"]["maximum"], 20);
}

#[test]
fn every_kind_of_answer_matches_its_advertised_schema_and_its_text_copy() {
    let env = synced();
    let db = env.db_path.to_str().unwrap();
    let empty = Env::new();
    let mut answers = 0;
    for envs in [
        vec![],
        vec![("CVM_SCOPE_PROJECT", "proj-alpha")],
        vec![("CVM_DB", db)],
        vec![("CVM_DB", empty.db_path.to_str().unwrap())],
    ] {
        let mut c = Client::ready(&envs);
        let advertised = tools(&mut c);
        let id = if envs.iter().any(|(k, _)| *k == "CVM_DB") {
            "work:cassandra/hypothesis-027"
        } else {
            "work:cassandra-synthetic/hypothesis-027"
        };
        for (tool, arguments) in [
            (
                "search_knowledge",
                json!({"query": "context stage", "limit": 1}),
            ),
            (
                "search_knowledge",
                json!({"query": "compaction preprint release"}),
            ),
            ("search_knowledge", json!({"query": "zzzzqqq"})),
            (
                "search_knowledge",
                json!({"query": "context", "kinds": null, "as_of": null, "cursor": null}),
            ),
            ("get_item", json!({"item_id": id})),
            ("get_source_status", json!({})),
        ] {
            let input = &find(&advertised, tool)["inputSchema"];
            check_schema(input, &arguments).unwrap();
            let r = c.call(tool, arguments.clone())["result"].clone();
            if r["isError"] == json!(true) {
                assert_eq!(envs.len() + tool.len(), 1 + "get_item".len(), "{r}"); // yalnızca boş depoda get_item
                continue;
            }
            let output = &find(&advertised, tool)["outputSchema"];
            check_schema(output, &r["structuredContent"])
                .unwrap_or_else(|e| panic!("{tool} {arguments}: {e}"));
            let text: Value =
                serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
            assert_eq!(text, r["structuredContent"]);
            assert_eq!(text["schema_version"], "cvm.v1");
            answers += 1;
        }
    }
    assert_eq!(answers, 23);

    // Denetleyici gerçekten yakalıyor mu?
    let mut c = Client::ready(&[]);
    let advertised = tools(&mut c);
    let schema = &find(&advertised, "search_knowledge")["outputSchema"];
    let good = c.ok("search_knowledge", json!({"query": "context"}));
    for (pointer, bad) in [
        ("/status", json!("fine")),
        ("/results/0/work_id", json!("hypothesis-027")),
        ("/results/0/citations/0/locator/type", json!("svn")),
        ("/coverage", json!(null)),
    ] {
        let mut v = good.clone();
        *v.pointer_mut(pointer).unwrap() = bad;
        assert!(check_schema(schema, &v).is_err(), "{pointer}");
    }
}

#[test]
fn correctable_mistakes_are_tool_errors_and_malformed_requests_are_protocol_errors() {
    let mut c = Client::ready(&[]);
    for (tool, arguments, code) in [
        (
            "search_knowledge",
            json!({"query": " "}),
            "invalid_argument",
        ),
        (
            "search_knowledge",
            json!({"query": "x1", "limit": 99}),
            "invalid_argument",
        ),
        (
            "search_knowledge",
            json!({"query": "x1", "cursor": "junk"}),
            "invalid_cursor",
        ),
        (
            "search_knowledge",
            json!({"query": "x1", "as_of": "2000-01-01T00:00:00Z"}),
            "as_of_out_of_range",
        ),
        (
            "search_knowledge",
            json!({"query": "x1", "topic": "llm"}),
            "not_found",
        ),
        ("get_item", json!({"item_id": "work:a/b"}), "not_found"),
        (
            "get_source_status",
            json!({"source_id": "src:nope"}),
            "not_found",
        ),
    ] {
        assert_eq!(
            c.error_code(tool, arguments.clone()),
            code,
            "{tool} {arguments}"
        );
    }
    // Şemaya uymayan argümanı SDK yakalar; model düzeltebilsin diye o da araç hatasıdır ve alanı adıyla söyler.
    for (arguments, needle) in [
        (json!({}), "query"),
        (json!({"query": "a b", "topik": "x"}), "topik"),
        (json!({"query": "a b", "kinds": ["paper"]}), "paper"),
        (json!({"query": "a b", "limit": -1}), "-1"),
        (json!({"query": 5}), "string"),
    ] {
        let r = c.call("search_knowledge", arguments.clone());
        assert_eq!(r["result"]["isError"], json!(true), "{arguments}: {r}");
        assert!(r.to_string().contains(needle), "{arguments}: {r}");
    }

    let r = c.call("drop_tables", json!({}));
    assert_eq!(r["error"]["code"], -32602, "{r}");
    let r = c.request("tools/call", json!({"arguments": {}}));
    assert!(r["error"]["code"].is_i64(), "no tool name: {r}");
    let r = c.request("no/such/method", json!({}));
    assert_eq!(r["error"]["code"], -32601, "{r}");

    // Hiçbiri oturumu bozmadı.
    c.ok("get_source_status", json!({}));
}

/// Yeni protokol (2026-07-28): `initialize` yok; istemci `server/discover` ile sorar, her istek kendi `_meta`'sını taşır.
#[test]
fn a_client_without_initialize_can_discover_and_call_tools() {
    let mut c = Client::spawn(&[]);
    c.meta = Some(json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "cvm-test-client", "version": "0.0.0"},
        "io.modelcontextprotocol/clientCapabilities": {}
    }));
    let d = c.request("server/discover", json!({}))["result"].clone();
    assert!(
        d["supportedVersions"]
            .as_array()
            .unwrap()
            .contains(&json!("2026-07-28")),
        "{d}"
    );
    assert!(d["capabilities"]["tools"].is_object(), "{d}");
    assert_eq!(
        d["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "cassandra-viam-mcp"
    );
    assert_eq!(tools(&mut c).len(), 3);
    let r = c.ok("search_knowledge", json!({"query": "hypothesis 027"}));
    assert_eq!(
        r["results"][0]["work_id"],
        "work:cassandra-synthetic/hypothesis-027"
    );
    assert_eq!(
        c.error_code("search_knowledge", json!({"query": ""})),
        "invalid_argument"
    );

    // `_meta` olmadan başlayan istemci açık bir protokol hatası alır.
    let mut bare = Client::spawn(&[]);
    let r = bare.request("tools/list", json!({}));
    assert!(r["error"]["code"].is_i64(), "{r}");
}

#[test]
fn demo_mode_says_the_evidence_is_synthetic_and_a_real_store_does_not() {
    let demo = Client::ready(&[]).ok("search_knowledge", json!({"query": "context"}));
    assert!(
        demo["warnings"].to_string().contains("synthetic fixture"),
        "{demo}"
    );
    let env = synced();
    let real = Client::ready(&[("CVM_DB", env.db_path.to_str().unwrap())])
        .ok("search_knowledge", json!({"query": "context"}));
    assert!(
        !real["warnings"].to_string().contains("synthetic"),
        "{real}"
    );
}

#[test]
fn a_running_server_serves_new_publications_and_keeps_old_cursors_and_as_of() {
    let mut env = synced();
    let mut c = Client::ready(&[("CVM_DB", env.db_path.to_str().unwrap())]);
    let q = json!({"query": "stage context coherence", "limit": 1});
    let first = c.ok("search_knowledge", q.clone());
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    let quiet_second = c.ok(
        "search_knowledge",
        json!({"query": "stage context coherence", "limit": 1, "cursor": cursor}),
    );

    env.advance(3600);
    env.remote.write(
        "docs/hypotheses/028-new.md",
        "# Hypothesis 028\n\nstage context coherence stage context coherence\n",
    );
    env.remote.commit("new");
    env.engine().run_once(&mut env.writer).unwrap();

    let now = c.ok("search_knowledge", q);
    assert_ne!(now["snapshot_id"], first["snapshot_id"]);
    assert_eq!(
        now["results"][0]["work_id"],
        "work:cassandra/hypothesis-028"
    );
    let second = c.ok(
        "search_knowledge",
        json!({"query": "stage context coherence", "limit": 1, "cursor": cursor}),
    );
    assert_eq!(second["results"], quiet_second["results"]);
    assert_eq!(second["snapshot"]["is_current"], false);
    let pinned = c.ok(
        "search_knowledge",
        json!({"query": "stage context coherence", "limit": 1, "as_of": first["as_of"]}),
    );
    assert_eq!(pinned["results"], first["results"]);
    assert_eq!(
        c.error_code(
            "get_item",
            json!({"item_id": "work:cassandra/hypothesis-028", "as_of": first["as_of"]})
        ),
        "not_found"
    );
}

/// M4: konu süzgeci ve geri çekilme bilgisi, ilan edilen şemalara uyarak binary'den okunur.
#[test]
fn papers_are_filtered_by_topic_and_a_withdrawal_is_reported() {
    let mut e = provider::Ext::new();
    let mut p = provider::paper("2612.00001", "2026-12-28T09:00:00Z", &["alpha"]);
    e.world().papers = vec![
        p.clone(),
        provider::paper("2612.00002", "2026-12-28T09:00:00Z", &["beta"]),
    ];
    let engine = e.arxiv("reconcile_hours = 0");
    e.run(&engine);
    let mut c = Client::ready(&[("CVM_DB", e.db.to_str().unwrap())]);
    let advertised = tools(&mut c);
    let call = |c: &mut Client, tool: &str, args: Value| {
        check_schema(&find(&advertised, tool)["inputSchema"], &args).unwrap();
        let v = c.ok(tool, args);
        check_schema(&find(&advertised, tool)["outputSchema"], &v).unwrap();
        v
    };
    let r = call(
        &mut c,
        "search_knowledge",
        json!({"query": "abstract", "topic": "topic-b"}),
    );
    assert_eq!(r["results"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["results"][0]["topics"], json!(["topic-b"]));
    assert_eq!(
        r["results"][0]["citations"][0]["locator"]["url"],
        "https://arxiv.org/abs/2612.00002v1"
    );
    let st = call(&mut c, "get_source_status", json!({}));
    assert_eq!(st["sources"][0]["topics"][0]["topic"], "topic-a", "{st}");

    (p.version, p.withdrawn) = (2, true);
    p.updated = "2026-12-29T09:00:00Z".into();
    p.comment = "withdrawn: wrong proof".into();
    e.world().papers[0] = p;
    e.clock.advance(3600);
    e.run(&engine);
    let i = call(
        &mut c,
        "get_item",
        json!({"item_id": "work:arxiv/2612.00001"}),
    );
    assert_eq!(i["item"]["withdrawal"]["version"], "v2", "{i}");
    assert!(i["item"]["withdrawal"]["reason"]
        .as_str()
        .unwrap()
        .contains("wrong proof"));
}

#[test]
fn an_unusable_database_stops_the_server_at_startup_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.db");
    let old = dir.path().join("old.db");
    std::fs::write(&old, b"").unwrap();
    for (value, needle) in [
        (missing.to_str().unwrap(), "missing.db"),
        (old.to_str().unwrap(), "cvm-store migrate"),
        ("", "set but empty"),
    ] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_cvm-mcp"))
            .env("CVM_DB", value)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(out.stdout.is_empty(), "stdout is for JSON-RPC only");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(needle), "{err}");
        assert!(!missing.exists(), "a reader never creates the database");
    }
}

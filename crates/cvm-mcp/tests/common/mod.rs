#![allow(dead_code)]
//! Gerçek binary'yi stdio üzerinden süren istemci ve küçük bir JSON Schema denetleyicisi.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde_json::{json, Value};

pub struct Client {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
    next_id: u64,
    /// 2026-07-28 yaşam döngüsünde her isteğe eklenen `_meta`.
    pub meta: Option<Value>,
}

impl Client {
    pub fn spawn(envs: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cvm-mcp"));
        cmd.env_remove("CVM_DB")
            .env_remove("CVM_SCOPE_PROJECT")
            .envs(envs.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn cvm-mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Client {
            child,
            stdin,
            rx,
            next_id: 1,
            meta: None,
        }
    }

    /// `initialize` el sıkışması tamamlanmış istemci.
    pub fn ready(envs: &[(&str, &str)]) -> Self {
        let mut c = Self::spawn(envs);
        let init = c.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "cvm-test-client", "version": "0.0.0"}
            }),
        );
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25", "{init}");
        c.send_raw(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}).to_string());
        c
    }

    pub fn send_raw(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").expect("write to server");
        self.stdin.flush().expect("flush");
    }

    /// Sıradaki satır. stdout'a JSON-RPC dışında bir şey yazılırsa burada patlar.
    pub fn receive(&mut self) -> Value {
        let line = self
            .rx
            .recv_timeout(Duration::from_secs(20))
            .expect("timed out waiting for the server");
        serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("stdout must carry only JSON-RPC ({e}): {line}"))
    }

    pub fn request(&mut self, method: &str, mut params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        if let Some(meta) = &self.meta {
            params["_meta"] = meta.clone();
        }
        self.send_raw(
            &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string(),
        );
        loop {
            let msg = self.receive();
            if msg["id"] == json!(id) {
                return msg;
            }
        }
    }

    pub fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": tool, "arguments": arguments}))
    }

    /// Başarılı çağrının yapılandırılmış içeriği.
    pub fn ok(&mut self, tool: &str, arguments: Value) -> Value {
        let r = self.call(tool, arguments);
        assert_ne!(r["result"]["isError"], json!(true), "{r}");
        let structured = r["result"]["structuredContent"].clone();
        assert!(structured.is_object(), "{r}");
        structured
    }

    /// Düzeltilebilir hatanın kodu.
    pub fn error_code(&mut self, tool: &str, arguments: Value) -> String {
        let r = self.call(tool, arguments);
        assert_eq!(r["result"]["isError"], json!(true), "{r}");
        assert!(
            r["result"].get("structuredContent").is_none(),
            "an error must not pretend to match the output schema: {r}"
        );
        let text = r["result"]["content"][0]["text"].as_str().unwrap();
        let body: Value = serde_json::from_str(text).unwrap_or_else(|_| panic!("{text}"));
        body["error"]["code"].as_str().unwrap().to_owned()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// JSON Schema'nın bu projede üretilen alt kümesi. Tanımadığı bir anahtar kelimede HATA verir: desteklenmeyen bir
/// kural sessizce atlanıp "geçerli" denmesin.
pub fn check_schema(schema: &Value, value: &Value) -> Result<(), String> {
    check(schema, schema, value, "$")
}

fn check(root: &Value, schema: &Value, v: &Value, at: &str) -> Result<(), String> {
    let Some(s) = schema.as_object() else {
        return match schema {
            Value::Bool(true) => Ok(()),
            _ => Err(format!("{at}: nothing is allowed here")),
        };
    };
    for (key, rule) in s {
        match key.as_str() {
            "$schema" | "$defs" | "title" | "description" | "default" => {}
            "$ref" => {
                let pointer = rule.as_str().and_then(|r| r.strip_prefix('#')).unwrap();
                let target = root
                    .pointer(pointer)
                    .ok_or_else(|| format!("{at}: dangling $ref {rule}"))?;
                check(root, target, v, at)?;
            }
            "type" => {
                let names: Vec<&str> = match rule {
                    Value::String(s) => vec![s],
                    Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
                    _ => return Err(format!("{at}: bad type rule")),
                };
                let ok = names.iter().any(|n| match *n {
                    "object" => v.is_object(),
                    "array" => v.is_array(),
                    "string" => v.is_string(),
                    "boolean" => v.is_boolean(),
                    "null" => v.is_null(),
                    "integer" => v.is_i64() || v.is_u64(),
                    "number" => v.is_number(),
                    other => panic!("unsupported type {other}"),
                });
                if !ok {
                    return Err(format!("{at}: expected {rule}, got {v}"));
                }
            }
            "properties" => {
                for (name, sub) in rule.as_object().unwrap() {
                    if let Some(x) = v.get(name) {
                        check(root, sub, x, &format!("{at}.{name}"))?;
                    }
                }
            }
            "required" => {
                for name in rule.as_array().unwrap() {
                    if v.is_object() && v.get(name.as_str().unwrap()).is_none() {
                        return Err(format!("{at}: missing {name}"));
                    }
                }
            }
            "additionalProperties" => {
                if rule == &json!(false) {
                    let known = s.get("properties").and_then(Value::as_object);
                    for name in v.as_object().into_iter().flat_map(|o| o.keys()) {
                        if !known.is_some_and(|k| k.contains_key(name)) {
                            return Err(format!("{at}: unexpected property {name}"));
                        }
                    }
                }
            }
            "items" => {
                for (i, x) in v.as_array().into_iter().flatten().enumerate() {
                    check(root, rule, x, &format!("{at}[{i}]"))?;
                }
            }
            "enum" => {
                if !rule.as_array().unwrap().contains(v) {
                    return Err(format!("{at}: {v} is not one of {rule}"));
                }
            }
            "const" => {
                if rule != v {
                    return Err(format!("{at}: {v} is not {rule}"));
                }
            }
            "oneOf" | "anyOf" => {
                let errors: Vec<String> = rule
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|r| check(root, r, v, at).err())
                    .collect();
                let matched = rule.as_array().unwrap().len() - errors.len();
                if matched == 0 || (key == "oneOf" && matched != 1) {
                    return Err(format!("{at}: {key} matched {matched}: {errors:?}"));
                }
            }
            "minimum" => {
                if v.as_f64().is_some_and(|n| n < rule.as_f64().unwrap()) {
                    return Err(format!("{at}: {v} is below {rule}"));
                }
            }
            "maximum" => {
                if v.as_f64().is_some_and(|n| n > rule.as_f64().unwrap()) {
                    return Err(format!("{at}: {v} is above {rule}"));
                }
            }
            "minLength" | "maxLength" => {
                if let Some(t) = v.as_str() {
                    let (n, limit) = (t.chars().count() as u64, rule.as_u64().unwrap());
                    if (key == "minLength" && n < limit) || (key == "maxLength" && n > limit) {
                        return Err(format!("{at}: length {n} breaks {key} {limit}"));
                    }
                }
            }
            // Kimlik dil bilgisi: burada yalnızca önek sınanır; tamamını `ids.rs` zorlar.
            "pattern" => {
                let prefix: String = rule.as_str().unwrap()[1..]
                    .chars()
                    .take_while(|c| *c != '[')
                    .collect();
                if v.as_str().is_some_and(|t| !t.starts_with(&prefix)) {
                    return Err(format!("{at}: {v} does not match {rule}"));
                }
            }
            // `uint32` / `int64` gibi bilgi amaçlı biçimler.
            "format" => {}
            other => panic!("{at}: schema keyword `{other}` is not supported by this checker"),
        }
    }
    Ok(())
}

//! 結合テストで使う MCP のクライアント。

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

pub fn exe() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_csharp-agent-tools"));
    c.env_remove("CSHARP_AGENT_TOOLS_WORKER");
    c
}

pub fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// `rel` を Unity プロジェクトの形にする。
#[allow(dead_code)] // 使わないテストのファイルもある
pub fn make_unity(root: &Path, rel: &str) {
    std::fs::create_dir_all(root.join(rel).join("Assets")).unwrap();
    write(
        &root.join(rel),
        "ProjectSettings/ProjectVersion.txt",
        "m_EditorVersion: 6000.0.0f1",
    );
}

pub struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl Mcp {
    pub fn start(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut m = Self {
            child,
            stdin,
            stdout,
        };
        m.request(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},
                "clientInfo":{"name":"test","version":"0"}}),
        );
        m
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let v = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        writeln!(self.stdin.as_mut().unwrap(), "{v}").unwrap();
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"))
    }

    /// ツールの答え。エラーなら Err。
    pub fn call(&mut self, tool: &str, arguments: Value) -> Result<String, String> {
        let r = self.request("tools/call", json!({"name":tool,"arguments":arguments}));
        let text = r["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{r}"))
            .to_string();
        if r["result"]["isError"] == true {
            Err(text)
        } else {
            Ok(text)
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

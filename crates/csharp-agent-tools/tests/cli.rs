//! MCP を通さずに 1 回だけ実行するコマンド。

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

fn exe() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_csharp-agent-tools"));
    c.env_remove("CSHARP_AGENT_TOOLS_WORKER");
    c
}

fn run(root: &Path, args: &[&str]) -> Output {
    exe()
        .args(args)
        .arg("--root")
        .arg(root)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// 新しいサーバーの、最初のツールの答え。
fn mcp(root: &Path, tool: &str, arguments: Value) -> String {
    let mut child = exe()
        .args(["--no-semantic", "--root"])
        .arg(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut call = |v: Value| -> Value {
        writeln!(stdin, "{v}").unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    call(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},
        "clientInfo":{"name":"test","version":"0"}}}),
    );
    let r = call(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
        "name":tool,"arguments":arguments}}),
    );
    drop(stdin);
    child.wait().unwrap();
    r["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

const PLAYER: &str = "namespace Game\n{\n    public class Player\n    {\n        int _hp; // 体力\n        public void Move(int x) { list.Sort(); }\n#if UNITY_EDITOR\n        void Debug() { }\n#endif\n    }\n}\n";

fn projects() -> [tempfile::TempDir; 2] {
    let unity = tempfile::tempdir().unwrap();
    write(
        unity.path(),
        "ProjectSettings/ProjectVersion.txt",
        "m_EditorVersion: 6000.0.0f1",
    );
    write(unity.path(), "Assets/Scripts/Player.cs", PLAYER);
    let dotnet = tempfile::tempdir().unwrap();
    write(
        dotnet.path(),
        "Assets/App.csproj",
        r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net8.0</TargetFramework></PropertyGroup></Project>"#,
    );
    write(dotnet.path(), "Assets/Scripts/Player.cs", PLAYER);
    [unity, dotnet]
}

#[test]
fn subcommands_print_the_same_text_as_the_mcp_tools() {
    let file = "Assets/Scripts/Player.cs";
    let cases: Vec<(Vec<&str>, &str, Value)> = vec![
        (
            vec!["outline", "Assets/Scripts"],
            "get_outline",
            json!({"path":"Assets/Scripts"}),
        ),
        (
            vec![
                "outline",
                file,
                "--no-fields",
                "--visibility=public",
                "--max-depth",
                "2",
                "--limit",
                "1",
            ],
            "get_outline",
            json!({"path":file,"include_fields":false,"visibility":"public","max_depth":2,"limit":1}),
        ),
        (
            vec!["symbol-body", file, "Move", "_hp", "--include-context"],
            "get_symbol_body",
            json!({"path":file,"anchors":["Move","_hp"],"include_context":true}),
        ),
        (
            vec![
                "search-symbols",
                "move",
                "--kind",
                "method",
                "--path-glob",
                "Assets/**",
                "--limit=5",
            ],
            "search_symbols",
            json!({"query":"move","kind":"method","path_glob":"Assets/**","limit":5}),
        ),
        (
            vec![
                "search-pattern",
                r"\.Sort\(",
                "--path-glob",
                "Assets/**",
                "--case-sensitive",
                "--context-lines",
                "1",
                "--limit",
                "3",
            ],
            "search_pattern",
            json!({"pattern":r"\.Sort\(","path_glob":"Assets/**","case_sensitive":true,"context_lines":1,"limit":3}),
        ),
    ];
    for root in &projects() {
        for (args, tool, arguments) in &cases {
            let out = run(root.path(), args);
            let text = String::from_utf8(out.stdout).unwrap();
            assert_eq!(out.status.code(), Some(0), "{args:?}: {text}");
            assert_eq!(text, mcp(root.path(), tool, arguments.clone()), "{args:?}");
        }
    }
}

#[test]
fn exit_codes_and_streams() {
    let [unity, _] = projects();
    let code = |args: &[&str]| {
        let out = run(unity.path(), args);
        (
            out.status.code().unwrap(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    // 0 件は成功
    let (c, out, _) = code(&["search-pattern", "no_such_text"]);
    assert!(c == 0 && out.contains("[NOTE:NO_MATCHES"), "{c} {out}");
    // `--` の後ろは、`-` で始まっても検索する文字列
    let out = exe()
        .args(["search-pattern", "--root"])
        .arg(unity.path())
        .args(["--", "--no-such-text"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    for args in [
        &["outline", "Assets/None.cs"][..],
        &["outline", "../outside.cs"],
        &["outline"],
        &["outline", "a", "b"],
        &["outline", "Assets", "--bogus"],
        &["outline", "Assets", "--limit", "x"],
        &["outline", "Assets", "--visibility", "x"],
        &["symbol-body", "Assets/Scripts/Player.cs"],
        &["search-pattern", "("],
        &["search-symbols", "a", "--read-only"],
    ] {
        let (c, out, err) = code(args);
        assert_eq!((c, out.as_str()), (2, ""), "{args:?}");
        assert!(!err.is_empty(), "{args:?}");
    }
}

/// `| head` のように読み手が先に閉じても、パニックしない。
#[test]
fn a_closed_reader_is_not_a_crash() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "ProjectSettings/ProjectVersion.txt", "");
    let long: String = (0..200)
        .map(|i| format!("class C{i} {{ }} // {}\n", "x".repeat(2000)))
        .collect();
    write(d.path(), "Assets/A.cs", &long);
    let mut child = exe()
        .args(["search-pattern", "class", "--limit", "200", "--root"])
        .arg(d.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let mut err = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut err)
        .unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0), "{err}");
    assert!(!err.contains("panicked"), "{err}");
}

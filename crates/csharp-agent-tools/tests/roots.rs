//! `--allow-root` で許可したフォルダの下のプロジェクトを、`root` 引数で読む。

mod common;

use common::{Mcp, exe, make_unity, write};
use serde_json::{Value, json};

struct Setup {
    /// サーバーのルート。
    main: tempfile::TempDir,
    /// 許可するフォルダ。
    allowed: tempfile::TempDir,
    /// 許可しないフォルダ。
    outside: tempfile::TempDir,
}

fn setup() -> Setup {
    let s = Setup {
        main: tempfile::tempdir().unwrap(),
        allowed: tempfile::tempdir().unwrap(),
        outside: tempfile::tempdir().unwrap(),
    };
    make_unity(s.main.path(), ".");
    write(s.main.path(), "Assets/A.cs", "class InMain { }\n");
    make_unity(s.allowed.path(), "one");
    write(s.allowed.path(), "one/Assets/A.cs", "class InOne { }\n");
    make_unity(s.outside.path(), ".");
    write(s.outside.path(), "Assets/A.cs", "class Outside { }\n");
    s
}

impl Setup {
    fn start(&self) -> Mcp {
        Mcp::start(
            exe()
                .args(["--no-semantic", "--root"])
                .arg(self.main.path())
                .arg("--allow-root")
                .arg(self.allowed.path()),
        )
    }
}

#[test]
fn one_session_reads_two_projects() {
    let s = setup();
    let mut m = s.start();
    let one = s.allowed.path().join("one");
    let main = m
        .call("get_outline", json!({"path":"Assets/A.cs"}))
        .unwrap();
    assert!(main.contains("InMain"), "{main}");
    for (tool, args) in [
        ("get_outline", json!({"path":"Assets/A.cs","root":one})),
        (
            "get_symbol_body",
            json!({"path":"Assets/A.cs","anchors":["InOne"],"root":one}),
        ),
        ("search_symbols", json!({"query":"In","root":one})),
        ("search_pattern", json!({"pattern":"class","root":one})),
    ] {
        let out = m.call(tool, args).unwrap();
        assert!(out.contains("InOne") && !out.contains("InMain"), "{out}");
        assert!(out.contains("Assets/A.cs"), "{out}");
    }
    // 起動したあとに作ったフォルダも読める。中に 1 つだけある Unity プロジェクトを選ぶ
    make_unity(s.allowed.path(), "late/client");
    write(
        s.allowed.path(),
        "late/client/Assets/B.cs",
        "class Late {\n#if UNITY_EDITOR\n  void E() { }\n#endif\n}\n",
    );
    let late = s.allowed.path().join("late");
    let out = m
        .call("get_outline", json!({"path":"Assets/B.cs","root":late}))
        .unwrap();
    assert!(
        out.contains("Late") && out.contains("[NOTE:ROOT root=client"),
        "{out}"
    );
    // もとのルートはそのまま
    let again = m
        .call("get_outline", json!({"path":"Assets/A.cs"}))
        .unwrap();
    assert!(again.contains("InMain"), "{again}");
}

/// 開いたあとに csproj が作られたり、下の Unity プロジェクトが変わったりしたら、開き直す。
#[test]
fn changes_to_the_project_files_are_noticed() {
    let s = setup();
    let mut m = s.start();
    let one = s.allowed.path().join("one");
    write(
        &one,
        "Assets/C.cs",
        "class C {\n#if FROM_CSPROJ\n  void OnlyWithSymbol() { }\n#endif\n}\n",
    );
    let args = json!({"path":"Assets/C.cs","root":one});
    let before = m.call("get_outline", args.clone()).unwrap();
    assert!(!before.contains("OnlyWithSymbol"), "{before}");
    let csproj = |symbols: &str| {
        format!(
            "<Project><PropertyGroup><DefineConstants>{symbols}</DefineConstants></PropertyGroup><ItemGroup><Compile Include=\"Assets\\C.cs\" /></ItemGroup></Project>"
        )
    };
    write(&one, "Assembly-CSharp.csproj", &csproj("FROM_CSPROJ"));
    let after = m.call("get_outline", args.clone()).unwrap();
    assert!(after.contains("OnlyWithSymbol"), "{after}");
    write(&one, "Assembly-CSharp.csproj", &csproj("OTHER"));
    let again = m.call("get_outline", args).unwrap();
    assert!(!again.contains("OnlyWithSymbol"), "{again}");

    // 選んだ下のプロジェクトがなくなり、別のものができた
    let ws = s.allowed.path().join("ws");
    make_unity(&ws, "a");
    write(&ws, "a/Assets/X.cs", "class InA { }\n");
    let args = json!({"path":"Assets/X.cs","root":ws});
    assert!(m.call("get_outline", args.clone()).unwrap().contains("InA"));
    std::fs::rename(ws.join("a"), ws.join("b")).unwrap();
    write(&ws, "b/Assets/X.cs", "class InB { }\n");
    assert!(m.call("get_outline", args).unwrap().contains("InB"));
}

#[test]
fn folders_outside_the_allowed_ones_are_refused() {
    let s = setup();
    let mut m = s.start();
    let one = s.allowed.path().join("one");
    let dotdot = s.allowed.path().join("..");
    let missing = s.allowed.path().join("missing");
    let file = one.join("Assets/A.cs");
    for root in [
        json!(s.outside.path()),
        json!(dotdot),
        json!(missing),
        json!(file),
        json!(""),
    ] {
        let r = m.call("get_outline", json!({"path":"Assets/A.cs","root":root}));
        assert!(r.is_err(), "{root}: {r:?}");
    }
    // 選んだルートの外のパスも拒否する
    for path in [
        "../../A.cs",
        s.main.path().join("Assets/A.cs").to_str().unwrap(),
    ] {
        let r = m.call("get_outline", json!({"path":path,"root":one}));
        assert!(r.unwrap_err().contains("outside"), "{path}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_allowed_folder_is_refused() {
    let s = setup();
    let link = s.allowed.path().join("link");
    std::os::unix::fs::symlink(s.outside.path(), &link).unwrap();
    let r = s
        .start()
        .call("get_outline", json!({"path":"Assets/A.cs","root":link}));
    assert!(r.is_err(), "{r:?}");
}

/// 許可したフォルダがなければ、`root` は説明にも出さず、受け付けない。
#[test]
fn root_is_hidden_and_refused_without_allow_root() {
    let s = setup();
    let has_root = |m: &mut Mcp| -> Vec<String> {
        m.request("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["inputSchema"]["properties"].get("root").is_some())
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    };
    let mut names = has_root(&mut s.start());
    names.sort();
    // 書き込みと第2層のツールには付けない
    assert_eq!(
        names,
        [
            "get_outline",
            "get_symbol_body",
            "search_pattern",
            "search_symbols"
        ]
    );
    let mut m = Mcp::start(exe().args(["--no-semantic", "--root"]).arg(s.main.path()));
    assert_eq!(has_root(&mut m), Vec::<String>::new());
    let args: Value = json!({"path":"Assets/A.cs","root":s.allowed.path().join("one")});
    let r = m.call("get_outline", args);
    assert!(r.unwrap_err().contains("--allow-root"));
}

#[test]
fn a_missing_allow_root_stops_the_start() {
    let s = setup();
    let out = exe()
        .arg("--root")
        .arg(s.main.path())
        .arg("--allow-root")
        .arg(s.allowed.path().join("missing"))
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--allow-root"));
}

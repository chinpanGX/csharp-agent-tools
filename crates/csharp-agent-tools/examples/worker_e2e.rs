//! CI 用の E2E: 本物の C# ワーカーを使って find_references を通しで確かめる。
//!
//! 使い方: cargo run -p csharp-agent-tools --example worker_e2e -- <ワーカーのフォルダ> <csharp-agent-tools の実行ファイル>
//!
//! .NET ランタイムの DLL を参照する小さな Unity のプロジェクトを一時フォルダに作り、
//! csharp-agent-tools を `--worker` 付きで起動して、MCP でツールを呼ぶ。
//! 出力(見出し行を含む)は期待値のファイルと比べ、Unity での結果が変わらないことを確かめる。
//!
//! .NET: `tests/fixtures/DotnetProbeProject` を一時フォルダに複製して `dotnet restore` し、同じように呼ぶ
//! (design-time build、生成ファイルの参照の除外、最初のターゲットの注意、読み込んだあとに足したファイル)。

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// BOM、CRLF、名前の前の日本語（UTF-8 と UTF-16 で列がずれる）で、Rust と Roslyn の位置の数え方が合うかを確かめる。
const A: &str = "\u{feff}// 日本語のコメント\r\npublic class A\r\n{\r\n    /* 体力 */ public void M() {}\r\n}\r\n";
const B: &str = "public class B\n{\n    void N()\n    {\n        new A().M();\n    }\n}\n";

/// UnityEngine の型は、DLL の代わりにソースで置く。
const ENGINE: &str = "namespace UnityEngine\n{\n    public class Object {}\n    public class MonoBehaviour : Object {}\n    public class ScriptableObject : Object {}\n    public sealed class SerializeField : System.Attribute {}\n}\n";

/// Unity 特有の見出し行(メッセージメソッド、シリアライズされるフィールド)、実装の検索、`#if` を出すためのコード。
const PLAYER: &str = "using UnityEngine;\n\npublic interface IThing { void Do(); }\n\npublic class Thing : IThing\n{\n    public void Do() {}\n}\n\npublic class Player : MonoBehaviour\n{\n    [SerializeField] int hp;\n    IThing thing;\n    public float speed;\n    [System.NonSerialized] public int cache;\n\n    void Update()\n    {\n        hp++;\n        thing.Do();\n        cache = (int)speed;\n#if UNITY_EDITOR\n        new Thing().Do();\n#endif\n    }\n\n#if UNITY_EDITOR\n    void EditorOnly() {}\n#endif\n#if UNITY_IOS\n    void IosOnly() {}\n#endif\n}\n";

/// 見出し行が付く場面と、付かない場面(Unity の型でないもの)。
const SETTINGS: &str = "using UnityEngine;\n\n[System.Serializable]\npublic class Stats\n{\n    public int level;\n}\n\npublic class Config : ScriptableObject\n{\n    void OnEnable() {}\n}\n\npublic class Plain\n{\n    public int value;\n    void Update() {}\n}\n";

/// (パス、中身、csproj に入れるか)。Packages と Library/PackageCache は検索に出て、
/// Temp、`~` で終わるフォルダ、`.` で始まるフォルダ、obj は出ない。
const FILES: &[(&str, &str, bool)] = &[
    ("Assets/A.cs", A, true),
    ("Assets/B.cs", B, true),
    ("Assets/Engine/Engine.cs", ENGINE, true),
    ("Assets/Player.cs", PLAYER, true),
    ("Assets/Settings.cs", SETTINGS, true),
    (
        "Packages/com.example.x/X.cs",
        "public class FromPackage { public void Do() {} }\n",
        false,
    ),
    (
        "Library/PackageCache/com.example.y@1.0.0/Y.cs",
        "public class FromCache { public void Do() {} }\n",
        false,
    ),
    (
        "Temp/T.cs",
        "public class InTemp { public void Do() {} }\n",
        false,
    ),
    (
        "Assets/Samples~/S.cs",
        "public class InSamples { public void Do() {} }\n",
        false,
    ),
    (
        "Assets/.hidden/H.cs",
        "public class InHidden { public void Do() {} }\n",
        false,
    ),
    (
        "obj/O.cs",
        "public class InObj { public void Do() {} }\n",
        false,
    ),
    (
        "ProjectSettings/ProjectVersion.txt",
        "m_EditorVersion: 6000.0.0f1\n",
        false,
    ),
];

/// 期待値に入れる呼び出し(ツール、引数)。最初のものは、起動時に 1 回だけ付く見出し行も含む。
const CALLS: &[(&str, &str)] = &[
    ("find_references", r#"{"path":"Assets/A.cs","anchor":"M"}"#),
    (
        "find_references",
        r#"{"path":"Assets/Player.cs","anchor":"Update"}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Player.cs","anchor":"hp"}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Player.cs","anchor":"speed"}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Player.cs","anchor":"cache"}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Player.cs","anchor":"thing"}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Player.cs","anchor":"IThing","kind":"implementations"}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Player.cs","line":7,"column":17}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Settings.cs","anchor":"level"}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Settings.cs","anchor":"OnEnable"}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Settings.cs","anchor":"value"}"#,
    ),
    (
        "find_references",
        r#"{"path":"Assets/Settings.cs","anchor":"Update"}"#,
    ),
    ("get_outline", r#"{"path":"Assets","include_fields":true}"#),
    ("get_outline", r#"{"path":"Packages"}"#),
    ("search_symbols", r#"{"query":"Do"}"#),
    ("search_symbols", r#"{"query":"Only"}"#),
    ("search_pattern", r#"{"pattern":"Do\\(\\)"}"#),
    ("search_pattern", r#"{"pattern":"NoSuchText"}"#),
];

/// Unity での出力(見出し行を含む)の期待値。.NET 対応で Unity の結果が変わらないことを確かめる。
/// 書き直すときは、環境変数 CSHARP_AGENT_TOOLS_UPDATE_EXPECTED=1 を付けて実行する。
const EXPECTED: &str = "examples/worker_e2e_unity.txt";

fn main() -> ExitCode {
    match run().and_then(|(server, worker)| run_dotnet(&server, &worker)) {
        Ok(()) => {
            println!("worker_e2e: OK");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("worker_e2e: FAILED: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Unity の E2E。続く .NET の E2E のために、サーバーとワーカーのパスを返す。
fn run() -> Result<(String, PathBuf), String> {
    let usage = "usage: worker_e2e <worker folder> <csharp-agent-tools executable>";
    let dir = std::env::args().nth(1).ok_or(usage)?;
    let server = std::env::args().nth(2).ok_or(usage)?;
    let name = if cfg!(windows) {
        "csharp-agent-tools-worker.exe"
    } else {
        "csharp-agent-tools-worker"
    };
    let worker = dunce::canonicalize(Path::new(&dir).join(name))
        .map_err(|e| format!("worker not found in {dir}: {e}"))?;

    let project = tempfile::tempdir().map_err(|e| e.to_string())?;
    let root = project.path();
    let mut compile = String::new();
    for (i, (path, text, in_csproj)) in FILES.iter().enumerate() {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).map_err(|e| e.to_string())?;
        std::fs::write(&file, text).map_err(|e| e.to_string())?;
        if *in_csproj {
            // Unity は、すべてのスクリプトに .meta を作る
            let meta = format!("fileFormatVersion: 2\nguid: {i:032x}\n");
            std::fs::write(root.join(format!("{path}.meta")), meta).map_err(|e| e.to_string())?;
            compile.push_str(&format!(
                "    <Compile Include=\"{}\" />\n",
                path.replace('/', "\\")
            ));
        }
    }
    let mut refs = String::new();
    for dll in runtime_dlls()? {
        refs.push_str(&format!(
            "    <Reference Include=\"{0}\"><HintPath>{1}</HintPath></Reference>\n",
            xml_escape(&dll.file_stem().unwrap().to_string_lossy()),
            xml_escape(&dll.display().to_string())
        ));
    }
    let csproj = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<Project ToolsVersion=\"4.0\" xmlns=\"http://schemas.microsoft.com/developer/msbuild/2003\">\n  <PropertyGroup>\n    <LangVersion>9.0</LangVersion>\n    <AssemblyName>Assembly-CSharp</AssemblyName>\n    <DefineConstants>UNITY_EDITOR</DefineConstants>\n  </PropertyGroup>\n  <ItemGroup>\n{compile}  </ItemGroup>\n  <ItemGroup>\n{refs}  </ItemGroup>\n</Project>\n"
    );
    std::fs::write(root.join("Assembly-CSharp.csproj"), csproj).map_err(|e| e.to_string())?;

    let mut session = Session::start(&server, root, &worker)?;
    let mut snapshot = String::new();
    let mut first = None;
    for (tool, args) in CALLS {
        let mut arguments: Value = serde_json::from_str(args).map_err(|e| e.to_string())?;
        if *tool == "find_references" {
            arguments["wait_for_ready_ms"] = json!(30000);
        }
        let reply = session.call(tool, arguments)?;
        snapshot.push_str(&format!("### {tool} {args}\n{}\n", describe(&reply)));
        first.get_or_insert(reply);
    }
    check_unity_assets(&mut session, root)?;
    check_unity_diagnostics(&mut session, root)?;
    check_unity_inactive(&mut session, root)?;
    let log = session.stop();

    let res = first.ok_or("no calls")?;
    let text = res["result"]["content"][0]["text"]
        .as_str()
        .ok_or_else(|| format!("unexpected reply: {res}"))?
        .to_string();
    println!("{text}");

    let expect = |cond: bool, what: &str| {
        if cond {
            Ok(())
        } else {
            Err(format!("{what}\n--- output ---\n{text}"))
        }
    };
    expect(
        log.contains(" unity=true "),
        "the fixture was not detected as a Unity project",
    )?;
    expect(
        !text.contains("LOADING_FALLBACK"),
        "the semantic layer was not used",
    )?;
    expect(
        text.lines()
            .any(|l| l.starts_with("[DEF] Assets/A.cs:4 | M:A.M()#")),
        "definition of A.M not found",
    )?;
    expect(
        text.lines().any(|l| {
            l.starts_with("[CALL] Assets/B.cs:5 | M:B.N()#") && l.ends_with("new A().M();")
        }),
        "call in B.N not found",
    )?;
    compare_snapshot(&snapshot)?;
    Ok((server, worker))
}

/// Unity の診断。csproj にないファイルと、メソッドの引数を変えたときに別のファイルに出るエラー。
fn check_unity_diagnostics(session: &mut Session, root: &Path) -> Result<(), String> {
    let mut diagnose = |args: Value| text_of(&session.call("get_diagnostics", args)?);
    let check = |text: &str, cond: bool, what: &str| {
        cond.then_some(())
            .ok_or_else(|| format!("{what}\n--- output ---\n{text}"))
    };
    let text = diagnose(json!({"path":"Assets"}))?;
    check(
        &text,
        text.starts_with("[NOTE:NO_ERRORS files=5]\n") && !text.contains("[ERROR]"),
        "the fixture has errors",
    )?;
    std::fs::write(root.join("Assets/A.cs"), A.replace("M()", "M(int n)"))
        .map_err(|e| e.to_string())?;
    std::fs::write(
        root.join("Assets/New.cs"),
        "class New { void N() { new A().M(); } }\n",
    )
    .map_err(|e| e.to_string())?;
    let text = diagnose(json!({"path":"Assets"}))?;
    check(
        &text,
        text.contains("[NOTE:PROJECT_GUESSED project=Assembly-CSharp files=1]")
            && text.contains("[ERROR] Assets/B.cs:5:17 | CS7036 | ")
            && text.contains("[ERROR] Assets/New.cs:1:32 | CS7036 | "),
        "the errors of the changed method were not returned",
    )?;
    let text = diagnose(json!({"path":"Assets","limit":1}))?;
    check(
        &text,
        text.contains("[NOTE:TRUNCATED shown=1 total=2]") && text.matches("[ERROR]").count() == 1,
        "the limit was not applied",
    )
}

/// アセットだけが使うスクリプト。プレハブは、どのシーンにも置いていない。
fn check_unity_assets(session: &mut Session, root: &Path) -> Result<(), String> {
    let guid = "0123456789abcdef0123456789abcdef";
    let write =
        |path: &str, text: String| std::fs::write(root.join(path), text).map_err(|e| e.to_string());
    write(
        "Assets/Player.cs.meta",
        format!("fileFormatVersion: 2\nguid: {guid}\n"),
    )?;
    write(
        "Assets/Player.prefab",
        format!(
            "%YAML 1.1\n--- !u!1 &1\nGameObject:\n  m_Name: Hero\n--- !u!114 &2\nMonoBehaviour:\n  m_GameObject: {{fileID: 1}}\n  m_Script: {{fileID: 11500000, guid: {guid}, type: 3}}\n"
        ),
    )?;
    write(
        "Assets/Run.anim",
        "%YAML 1.1\n--- !u!74 &1\nAnimationClip:\n  m_Events:\n  - functionName: Update\n"
            .to_string(),
    )?;
    let before = tree(root)?;
    for (tool, args, expected) in [
        (
            "find_references",
            json!({"path":"Assets/Player.cs","anchor":"Player"}),
            "\n[ASSET] Assets/Player.prefab | GameObject=Hero\n",
        ),
        (
            "find_references",
            json!({"path":"Assets/Player.cs","anchor":"Update"}),
            "\n[ASSET] Assets/Run.anim | - | AnimationEvent=Update | matched by name\n",
        ),
        (
            "find_unused_scripts",
            json!({}),
            // MonoBehaviour と ScriptableObject は、この fixture ではソースにあるので数に入る
            "[NOTE:SCRIPTS checked=4 in_assets=1 in_code=2 unused=1 check=0]\n[UNUSED] Assets/Settings.cs:9 | T:Config#",
        ),
    ] {
        let text = text_of(&session.call(tool, args)?)?;
        if !text.contains(expected) {
            return Err(format!(
                "{tool} did not use the assets\n--- output ---\n{text}"
            ));
        }
    }
    if tree(root)? != before {
        return Err("the tools changed the project".to_string());
    }
    Ok(())
}

/// フォルダの下のすべてのファイルと、その中身。
fn tree(dir: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, String> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.is_dir() {
            files.extend(tree(&path)?);
        } else {
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            files.insert(path, bytes);
        }
    }
    Ok(files)
}

/// 無効な `#if` の中の行。表示する行は、ワーカーが返した位置からディスクの中身を読む。
fn check_unity_inactive(session: &mut Session, root: &Path) -> Result<(), String> {
    std::fs::write(
        root.join("Assets/B.cs"),
        format!("{B}#if UNITY_IOS\nclass Ios {{ void N() {{ new A().M(); }} }}\n#endif\n"),
    )
    .map_err(|e| e.to_string())?;
    // 監視の通知が届くまで聞き直す
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let text = text_of(&session.call(
            "find_references",
            json!({"path":"Assets/A.cs","anchor":"M"}),
        )?)?;
        if text.contains("[NOTE:INACTIVE_MATCHES count=1 files=1 ")
            && text.contains(
                "\n[INACTIVE] Assets/B.cs:9 | - | class Ios { void N() { new A().M(); } }\n",
            )
        {
            return Ok(());
        }
        if Instant::now() > deadline {
            return Err(format!(
                "the call in the inactive branch was not returned\n--- output ---\n{text}"
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// .NET の E2E。fixture を複製して restore し、本物のワーカー(MSBuildWorkspace)で答えることを確かめる。
fn run_dotnet(server: &str, worker: &Path) -> Result<(), String> {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/DotnetProbeProject");
    let project = tempfile::tempdir().map_err(|e| e.to_string())?;
    let root = project.path();
    copy_dir(&fixture, root)?;
    // project.assets.json には絶対パスが入るので、複製した先で restore する
    let status = Command::new("dotnet")
        .args(["restore", "DotnetProbe.slnx"])
        .current_dir(root)
        .stdout(Stdio::null())
        .status()
        .map_err(|e| format!("cannot run dotnet restore: {e}"))?;
    if !status.success() {
        return Err(format!("dotnet restore failed: {status}"));
    }
    let mut session = Session::start(server, root, worker)?;
    // 最初の読み込み(design-time build)が終わるまで聞き直す
    let deadline = Instant::now() + Duration::from_secs(300);
    let run = json!({"path":"Lib/Base.cs","anchor":"Run","wait_for_ready_ms":30000});
    let text = loop {
        let text = text_of(&session.call("find_references", run.clone())?)?;
        if !text.contains("LOADING_FALLBACK") {
            break text;
        }
        if Instant::now() > deadline {
            return Err(format!(
                "the .NET projects did not load\n{text}\n{}",
                session.stop()
            ));
        }
    };
    println!("{text}");
    let check = |text: &str, cond: bool, what: &str| {
        if cond {
            Ok(())
        } else {
            Err(format!("{what}\n--- output ---\n{text}"))
        }
    };
    check(
        &text,
        text.contains("[IMPL] App/Derived.cs:5"),
        "override in App/Derived.cs not found",
    )?;
    check(
        &text,
        text.contains("[CALL] App/Derived.cs:7"),
        "call in App/Derived.cs not found",
    )?;
    let text = text_of(&session.call(
        "get_type_info",
        json!({"path":"App/Derived.cs","line":7,"column":20,"wait_for_ready_ms":30000}),
    )?)?;
    check(
        &text,
        text.contains("symbol | Method App.Derived.Run()")
            && text.contains("defined_at | App/Derived.cs:5"),
        "the call in App/Derived.cs was not resolved",
    )?;
    let text = text_of(&session.call(
        "get_diagnostics",
        json!({"path":"Tools","wait_for_ready_ms":30000}),
    )?)?;
    check(
        &text,
        text.contains("[NOTE:NO_ERRORS files=1]")
            && text.contains("[WARN:NOT_CHECKED files=1 paths=\"Tools/Excluded/Old.cs\"]")
            && !text.contains("ANALYZER_FAILED")
            && !text.contains("PROJECT_ERRORS"),
        "the diagnostics of Tools are not as expected",
    )?;
    // 生成ファイル(obj/ の GlobalUsings.g.cs)の参照は外して知らせる
    let text = text_of(&session.call(
        "find_references",
        json!({"path":"Lib/Base.cs","anchor":"Base","wait_for_ready_ms":30000}),
    )?)?;
    check(
        &text,
        text.contains("[NOTE:GENERATED_EXCLUDED count="),
        "generated references were not reported",
    )?;
    check(
        &text,
        !text.contains("/obj/"),
        "a reference in obj/ was shown",
    )?;
    // ワーカーの projects で、複数ターゲットのファイルの #if を最初のターゲットで評価する
    let text = text_of(&session.call("get_outline", json!({"path":"Lib/Greeter.cs"}))?)?;
    check(
        &text,
        text.contains("[NOTE:FIRST_TARGET target=net8.0"),
        "the first target note is missing",
    )?;
    check(
        &text,
        !text.contains("SYMBOLS_GUESSED"),
        "the guessed symbols were not replaced",
    )?;
    // 読み込んだあとに足したファイルも探す(監視、または find_references の前の安全網)
    std::fs::write(
        root.join("App/Late.cs"),
        "namespace App;\n\npublic class Late\n{\n    void M(Lib.Base b) => b.Run();\n}\n",
    )
    .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let text = text_of(&session.call("find_references", run.clone())?)?;
        if text.contains("[CALL] App/Late.cs:5") {
            break;
        }
        if Instant::now() > deadline {
            return Err(format!("the added file was not searched\n{text}"));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let log = session.stop();
    check(
        &log,
        log.contains(" unity=false "),
        "the fixture was not detected as a .NET project",
    )?;
    check(
        &log,
        log.contains("execute code from this repository's project files"),
        "the MSBuild notice is missing",
    )?;
    println!("worker_e2e: .NET OK");
    Ok(())
}

fn text_of(reply: &Value) -> Result<String, String> {
    reply["result"]["content"][0]["text"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("unexpected reply: {reply}"))
}

/// bin/ と obj/ を除いて複製する(テストが作る)。
fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    for e in std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
        let e = e.map_err(|e| e.to_string())?;
        let name = e.file_name();
        if name == "bin" || name == "obj" {
            continue;
        }
        let (src, dst) = (e.path(), to.join(&name));
        if e.file_type().map_err(|e| e.to_string())?.is_dir() {
            copy_dir(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// `--worker` 付きで起動した csharp-agent-tools との MCP のやりとり。捨てると止める。
struct Session {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<String>,
    log: Arc<Mutex<String>>,
    next_id: u64,
}

impl Session {
    fn start(server: &str, root: &Path, worker: &Path) -> Result<Session, String> {
        let mut child = Command::new(server)
            .arg("--root")
            .arg(root)
            .arg("--worker")
            .arg(worker)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot start csharp-agent-tools: {e}"))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = BufReader::new(child.stderr.take().unwrap());
        let log = Arc::new(Mutex::new(String::new()));
        let log_writer = Arc::clone(&log);
        std::thread::spawn(move || {
            for line in stderr.lines().map_while(Result::ok) {
                eprintln!("{line}");
                let mut log = log_writer.lock().unwrap();
                log.push_str(&line);
                log.push('\n');
            }
        });
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut s = Session {
            child,
            stdin,
            rx,
            log,
            next_id: 2,
        };
        s.send(
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"worker_e2e","version":"0"}}}),
        )?;
        s.recv(1)?;
        s.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        Ok(s)
    }

    fn send(&mut self, v: Value) -> Result<(), String> {
        writeln!(self.stdin, "{v}").map_err(|e| e.to_string())?;
        self.stdin.flush().map_err(|e| e.to_string())
    }

    /// 指定した id の応答が来るまで読む（通知は飛ばす）。2 分で諦める。
    fn recv(&self, id: u64) -> Result<Value, String> {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .rx
                .recv_timeout(left)
                .map_err(|e| format!("no reply for id {id}: {e}"))?;
            let v: Value = serde_json::from_str(&line).map_err(|e| format!("{e}: {line}"))?;
            if v["id"] == id {
                return Ok(v);
            }
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":tool,"arguments":arguments}}))?;
        self.recv(id)
    }

    /// 止めて、標準エラーの内容を返す。
    fn stop(mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.log.lock().unwrap().clone()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 応答を期待値に書く形にする。エラーの印と、本文がいくつあるかも入れる。
fn describe(reply: &Value) -> String {
    let mut out = String::new();
    if reply["result"]["isError"] == true {
        out.push_str("(isError)\n");
    }
    let content = reply["result"]["content"].as_array();
    if content.is_none_or(|c| c.len() != 1) {
        out.push_str(&format!("(unexpected reply: {reply})\n"));
    }
    let text = reply["result"]["content"][0]["text"].as_str().unwrap_or("");
    for line in text.lines() {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// 出力を期待値と比べる。違えば、両方を並べて失敗する。
fn compare_snapshot(actual: &str) -> Result<(), String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(EXPECTED);
    if std::env::var("CSHARP_AGENT_TOOLS_UPDATE_EXPECTED").as_deref() == Ok("1") {
        std::fs::write(&path, actual).map_err(|e| e.to_string())?;
        println!("worker_e2e: wrote {}", path.display());
        return Ok(());
    }
    let expected = std::fs::read_to_string(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .replace("\r\n", "\n");
    // 末尾の空行は、エディターが消すことがあるので比べない
    if expected.trim_end() == actual.trim_end() {
        return Ok(());
    }
    let first = expected
        .lines()
        .zip(actual.lines())
        .position(|(a, b)| a != b)
        .unwrap_or(expected.lines().count().min(actual.lines().count()));
    Err(format!(
        "Unity output changed (first difference at line {}; rerun with CSHARP_AGENT_TOOLS_UPDATE_EXPECTED=1 only if the change is intended)\n--- expected ---\n{expected}\n--- actual ---\n{actual}",
        first + 1
    ))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// `dotnet --list-runtimes` から、最新の Microsoft.NETCore.App の DLL を集める。
fn runtime_dlls() -> Result<Vec<PathBuf>, String> {
    let out = Command::new("dotnet")
        .arg("--list-runtimes")
        .output()
        .map_err(|e| format!("cannot run dotnet: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    // 例: Microsoft.NETCore.App 10.0.1 [/usr/share/dotnet/shared/Microsoft.NETCore.App]
    let line = text
        .lines()
        .rfind(|l| l.starts_with("Microsoft.NETCore.App "))
        .ok_or("no Microsoft.NETCore.App runtime found")?;
    let mut parts = line.splitn(3, ' ');
    parts.next();
    let version = parts.next().ok_or("bad runtime line")?;
    let base = parts
        .next()
        .and_then(|s| s.strip_prefix('[')?.strip_suffix(']'))
        .ok_or("bad runtime line")?;
    let dir = Path::new(base).join(version);
    let mut dlls: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "dll"))
        // Windows の実行時のフォルダにはネイティブの DLL もある。OS で入力が変わらないよう、マネージドのものだけを使う
        .filter(|p| is_managed(p))
        .collect();
    dlls.sort();
    Ok(dlls)
}

/// PE の CLI ヘッダー(データディレクトリの 15 番目)があれば、マネージドのアセンブリ。
fn is_managed(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let u16_at = |i: usize| {
        bytes
            .get(i..i + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_at = |i: usize| {
        bytes
            .get(i..i + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let Some(pe) = u32_at(0x3c).map(|v| v as usize) else {
        return false;
    };
    if bytes.get(pe..pe + 4) != Some(b"PE\0\0") {
        return false;
    }
    let optional = pe + 24;
    let directories = match u16_at(optional) {
        Some(0x10b) => optional + 96,
        Some(0x20b) => optional + 112,
        _ => return false,
    };
    u32_at(directories + 14 * 8).is_some_and(|rva| rva != 0)
}

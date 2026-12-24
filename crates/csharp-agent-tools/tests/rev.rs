//! `rev` 引数で、git のコミットの内容を読む。

mod common;

use std::path::Path;
use std::process::Command;

use common::{Mcp, exe, make_unity, write};
use serde_json::{Value, json};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// リポジトリの下の `game` が Unity プロジェクト。最初のコミットのハッシュを返す。
fn repo() -> (tempfile::TempDir, String) {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    git(r, &["init", "-q"]);
    make_unity(r, "game");
    write(
        r,
        "game/Assets/Player.cs",
        "class Player\n{\n    void Old() { int before = 1; }\n#if UNITY_EDITOR\n    void Ed() { }\n#endif\n}\n",
    );
    write(r, "game/Assets/Gone.cs", "class Gone { }\n");
    write(r, "game/Library/Gen.cs", "class Generated { }\n");
    write(r, "game/Assets/日本語.cs", "class Nihongo { }\n");
    write(r, "Outside.cs", "class OutsideOfRoot { }\n");
    git(r, &["add", "-A"]);
    git(r, &["commit", "-qm", "1"]);
    let first = git(r, &["rev-parse", "HEAD"]);
    std::fs::remove_file(r.join("game/Assets/Gone.cs")).unwrap();
    write(
        r,
        "game/Assets/Player.cs",
        "class Player\n{\n    void New() { int after = 2; }\n}\n",
    );
    git(r, &["add", "-A"]);
    git(r, &["commit", "-qm", "2"]);
    // コミットしていない変更
    write(
        r,
        "game/Assets/Player.cs",
        "class Player\n{\n    void Working() { }\n}\n",
    );
    (d, first)
}

fn start(d: &Path) -> Mcp {
    Mcp::start(exe().args(["--no-semantic", "--root"]).arg(d.join("game")))
}

#[test]
fn the_four_tools_read_the_commit() {
    let (d, first) = repo();
    let mut m = start(d.path());
    let working = m
        .call("get_outline", json!({"path":"Assets/Player.cs"}))
        .unwrap();
    assert!(working.contains("Working"), "{working}");

    let out = m
        .call(
            "get_outline",
            json!({"path":"Assets/Player.cs","rev":first}),
        )
        .unwrap();
    assert!(out.contains("Old()") && !out.contains("Working"), "{out}");
    // シンボルは今のプロジェクトのもの(csproj がないので UNITY_EDITOR)
    assert!(out.contains("Ed()"), "{out}");
    assert!(
        out.starts_with(&format!("[NOTE:COMMIT sha={first} ")),
        "{out}"
    );
    let head = m
        .call(
            "get_symbol_body",
            json!({"path":"Assets/Player.cs","anchors":["New"],"rev":"HEAD"}),
        )
        .unwrap();
    assert!(head.contains("int after = 2;"), "{head}");
    // 今は消えているファイルと、フォルダ
    let gone = m
        .call(
            "get_symbol_body",
            json!({"path":"Assets/Gone.cs","anchors":["Gone"],"rev":"HEAD~1"}),
        )
        .unwrap();
    assert!(gone.contains("class Gone"), "{gone}");
    let folder = m
        .call("get_outline", json!({"path":"Assets","rev":first}))
        .unwrap();
    for n in ["Assets/Gone.cs", "Assets/Player.cs", "Assets/日本語.cs"] {
        assert!(folder.contains(n), "{folder}");
    }
    let sym = m
        .call("search_symbols", json!({"query":"*","rev":first}))
        .unwrap();
    assert!(sym.contains("Gone") && sym.contains("Old"), "{sym}");
    // 生成物のフォルダと、ルートの外は出さない
    assert!(
        !sym.contains("Generated") && !sym.contains("OutsideOfRoot"),
        "{sym}"
    );
    let pat = m
        .call(
            "search_pattern",
            json!({"pattern":"before|after","path_glob":"Assets","rev":first}),
        )
        .unwrap();
    assert!(
        pat.contains("Assets/Player.cs:3 | M:Player.Old()#") && !pat.contains("after"),
        "{pat}"
    );
    // 作業ツリーの答えは変わらない(キャッシュが混ざらない)
    let again = m
        .call("get_outline", json!({"path":"Assets/Player.cs"}))
        .unwrap();
    assert_eq!(working.lines().last(), again.lines().last());
    let sym = m.call("search_symbols", json!({"query":"Gone"})).unwrap();
    assert!(sym.contains("[NOTE:NO_MATCHES"), "{sym}");
}

#[test]
fn bad_revisions_are_refused() {
    let (d, first) = repo();
    let mut m = start(d.path());
    let evil = d.path().join("game/evil.txt");
    for rev in [
        String::new(),
        " ".into(),
        "-h".into(),
        format!("--output={}", evil.display()),
        "HEAD:game/Assets/Player.cs".into(),
        "HEAD\nHEAD".into(),
        "HEAD\0".into(),
        "HEAD~1..HEAD".into(),
        "^HEAD".into(),
        "no-such-branch".into(),
        format!("{first}; echo x"),
        "HEAD^{tree}".into(),
    ] {
        let r = m.call("get_outline", json!({"path":"Assets/Player.cs","rev":rev}));
        assert!(r.is_err(), "{rev:?}: {r:?}");
    }
    assert!(!evil.exists());
    for path in ["Assets/None.cs", "../Outside.cs"] {
        let r = m.call("get_outline", json!({"path":path,"rev":"HEAD"}));
        assert!(r.is_err(), "{path}: {r:?}");
    }
}

#[test]
fn a_folder_without_git_is_an_error() {
    let d = tempfile::tempdir().unwrap();
    make_unity(d.path(), "game");
    let r = start(d.path()).call("get_outline", json!({"path":"Assets","rev":"HEAD"}));
    assert!(r.unwrap_err().contains("git"), "git のエラーを返す");
}

/// 読んでいないものがあるのに「ない」と読める答えを返さない。
#[test]
fn what_the_commit_does_not_hold_is_reported() {
    let (d, first) = repo();
    let r = d.path();
    // サブモジュールの項目
    let entry = format!("160000,{first},game/Assets/Sub");
    git(r, &["update-index", "--add", "--cacheinfo", &entry]);
    git(r, &["commit", "-qm", "sub"]);
    let mut m = start(r);
    let out = m
        .call("search_symbols", json!({"query":"Player","rev":"HEAD"}))
        .unwrap();
    assert!(out.contains("submodules_not_read=1"), "{out}");
    let out = m
        .call("search_symbols", json!({"query":"Player","rev":first}))
        .unwrap();
    assert!(!out.contains("submodules_not_read"), "{out}");

    // そのコミットには、まだないフォルダ
    make_unity(r, "later");
    let e = Mcp::start(exe().args(["--no-semantic", "--root"]).arg(r.join("later")))
        .call("search_symbols", json!({"query":"Player","rev":"HEAD"}))
        .unwrap_err();
    assert!(e.contains("no files"), "{e}");
}

#[test]
fn rev_works_with_root_and_with_the_command() {
    let (d, first) = repo();
    let main = tempfile::tempdir().unwrap();
    make_unity(main.path(), ".");
    let mut m = Mcp::start(
        exe()
            .args(["--no-semantic", "--root"])
            .arg(main.path())
            .arg("--allow-root")
            .arg(d.path()),
    );
    let args: Value = json!({"path":"Assets/Player.cs","root":d.path().join("game"),"rev":first});
    let out = m.call("get_outline", args).unwrap();
    assert!(out.contains("Old()"), "{out}");

    // git のフックの中で動かしたときのように GIT_DIR があっても、ルートのリポジトリを読む
    let out = exe()
        .args(["outline", "Assets/Player.cs", "--rev", &first, "--root"])
        .arg(d.path().join("game"))
        .env("GIT_DIR", "no-such-dir")
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("Old()"), "{text} {:?}", out.stderr);
}

/// 中身を取り出せないファイルがあるとき、欠けた答えを返さずにエラーにする。
#[test]
fn a_missing_object_is_an_error_not_a_partial_answer() {
    let (d, first) = repo();
    let oid = git(
        d.path(),
        &["rev-parse", &format!("{first}:game/Assets/Gone.cs")],
    );
    let object = d
        .path()
        .join(".git/objects")
        .join(&oid[..2])
        .join(&oid[2..]);
    let mut m = start(d.path());
    // 一覧(大きさ)を覚えさせてから消す
    m.call(
        "get_outline",
        json!({"path":"Assets/Player.cs","rev":first}),
    )
    .unwrap();
    #[cfg(windows)]
    {
        let mut p = std::fs::metadata(&object).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(&object, p).unwrap();
    }
    std::fs::remove_file(&object).unwrap();
    for (tool, args) in [
        ("search_symbols", json!({"query":"Player","rev":first})),
        ("search_pattern", json!({"pattern":"class","rev":first})),
        ("get_outline", json!({"path":"Assets","rev":first})),
    ] {
        let r = m.call(tool, args);
        assert!(r.is_err(), "{tool}: {r:?}");
    }
}

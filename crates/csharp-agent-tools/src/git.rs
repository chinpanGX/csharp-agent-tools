//! `rev` 引数: git のコミットのファイルを、作業ツリーに触れずに読む。
//!
//! 使うのは `rev-parse`、`ls-tree`、`cat-file` だけ。どれもリポジトリの設定にあるコマンド
//! （フィルター、textconv、フック）を動かさない。

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::search::CachedFile;

/// 1 回の要求の中で、git の 1 つのプロセスを待つ上限。
const TIMEOUT: Duration = Duration::from_secs(30);
/// 一覧を覚えておくコミットの数。
const MAX_COMMITS: usize = 4;
/// 覚えておく解析結果の数。超えたら全部捨てる。
const MAX_PARSED: usize = 40_000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// シェルを通さずに git を起動する準備。`dir` のリポジトリを使う。
fn command(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.current_dir(dir)
        // 部分クローンで、ないオブジェクトを取りに行かせない（古い git は下の GIT_ALLOW_PROTOCOL で止める）
        .env("GIT_NO_LAZY_FETCH", "1")
        // リポジトリの設定の protocol.<名前>.allow より優先される。ext:: は設定に書かれたコマンドを動かす
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("--no-replace-objects");
    // git のフックの中で動かしたときに、別のリポジトリを見ないようにする
    for k in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_PREFIX",
        "GIT_COMMON_DIR",
        "GIT_NAMESPACE",
    ] {
        c.env_remove(k);
    }
    c
}

/// `TIMEOUT` を超えたら止めるプロセス。捨てたときも止める。
struct Guarded {
    child: Arc<Mutex<Child>>,
    _done: Sender<()>,
}

impl Guarded {
    fn spawn(command: &mut Command) -> Result<(Self, Child3), String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("cannot run git: {e}"))?;
        let io = Child3 {
            stdin: child.stdin.take(),
            stdout: child.stdout.take().expect("stdout is piped"),
            stderr: child.stderr.take().expect("stderr is piped"),
        };
        let child = Arc::new(Mutex::new(child));
        let (done, wait) = channel::<()>();
        let watched = child.clone();
        std::thread::spawn(move || {
            if wait.recv_timeout(TIMEOUT) == Err(RecvTimeoutError::Timeout) {
                let _ = lock(&watched).kill();
            }
        });
        Ok((Self { child, _done: done }, io))
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        let mut c = lock(&self.child);
        let _ = c.kill();
        let _ = c.wait();
    }
}

struct Child3 {
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    stderr: std::process::ChildStderr,
}

/// git を動かし、標準出力を返す。失敗したら、標準エラーの最初の行をエラーにする。
fn run(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let (guard, mut io) = Guarded::spawn(command(dir).args(args))?;
    drop(io.stdin.take());
    let errors = std::thread::spawn(move || {
        let mut e = Vec::new();
        let _ = io.stderr.read_to_end(&mut e);
        e
    });
    let mut out = Vec::new();
    io.stdout
        .read_to_end(&mut out)
        .map_err(|e| format!("git: {e}"))?;
    let errors = errors.join().unwrap_or_default();
    // 出力が閉じたあとなので、すぐに終わる
    let status = lock(&guard.child).wait().map_err(|e| format!("git: {e}"))?;
    if status.success() {
        return Ok(out);
    }
    let errors = String::from_utf8_lossy(&errors);
    let line = errors.lines().find(|l| !l.trim().is_empty());
    Err(match line {
        Some(l) => format!("git: {}", l.trim()),
        None => format!("git {} failed or timed out", args[0]),
    })
}

/// `rev` をコミットのハッシュに直す。以後の git には、このハッシュだけを渡す。
pub fn resolve(dir: &Path, rev: &str) -> Result<String, String> {
    if rev.trim().is_empty()
        || rev.starts_with('-')
        || rev.contains(':')
        || rev.contains(char::is_control)
    {
        return Err(format!(
            "rev must be a commit hash, branch or tag (got {rev:?})"
        ));
    }
    let spec = format!("{rev}^{{commit}}");
    let out = run(dir, &["rev-parse", "--verify", "--end-of-options", &spec])
        .map_err(|e| format!("cannot resolve rev {rev:?}: {e}"))?;
    let sha = String::from_utf8_lossy(&out).trim().to_string();
    if matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(sha)
    } else {
        Err(format!("rev {rev:?} is not a single commit"))
    }
}

/// コミットの中の 1 ファイル。
pub struct TreeFile {
    /// プロジェクトのルートからの相対パス（`/` 区切り）。
    pub path: String,
    pub oid: String,
    pub len: u64,
}

/// コミットの、プロジェクトのルート以下のファイルの一覧。
pub struct Tree {
    pub sha: String,
    /// パスの順。
    pub files: Vec<TreeFile>,
    /// 読まないサブモジュールの数。
    pub submodules: usize,
    by_path: HashMap<String, usize>,
    dirs: HashSet<String>,
}

/// Windows と macOS では、作業ツリーと同じく大文字小文字を区別しない。
fn key(path: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        path.to_lowercase()
    } else {
        path.to_string()
    }
}

impl Tree {
    fn load(dir: &Path, sha: &str) -> Result<Self, String> {
        // フォルダの中で動かすと、そのフォルダからの相対パスで、その下だけを出す
        let out = run(dir, &["ls-tree", "-r", "-z", "-l", sha])?;
        if out.is_empty() {
            return Err(format!(
                "commit {sha} has no files in this project's folder (it may be ignored by git, or in another place in that commit)"
            ));
        }
        let mut files = Vec::new();
        let mut submodules = 0;
        for entry in out.split(|&b| b == 0).filter(|e| !e.is_empty()) {
            let entry = String::from_utf8_lossy(entry);
            let parsed = entry.split_once('\t').and_then(|(meta, path)| {
                let mut m = meta.split_ascii_whitespace();
                Some((m.next()?, m.nth(1)?, m.next()?, path))
            });
            let Some((mode, oid, len, path)) = parsed else {
                return Err(format!("unexpected git ls-tree output: {entry}"));
            };
            // シンボリックリンク（120000）とサブモジュール（160000）は読まない
            if !mode.starts_with("100") {
                submodules += usize::from(mode == "160000");
                continue;
            }
            files.push(TreeFile {
                path: path.to_string(),
                oid: oid.to_string(),
                len: len
                    .parse()
                    .map_err(|_| format!("git has no size for {path}"))?,
            });
        }
        // git の順は `a.b/` が `a/` より先になる。作業ツリーの走査と同じく、フォルダごとの名前の順にする
        files.sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
        let mut dirs = HashSet::from([String::new()]);
        let mut by_path = HashMap::new();
        for (i, f) in files.iter().enumerate() {
            by_path.insert(key(&f.path), i);
            let mut p = f.path.as_str();
            while let Some((dir, _)) = p.rsplit_once('/') {
                if !dirs.insert(key(dir)) {
                    break;
                }
                p = dir;
            }
        }
        // 大文字小文字だけが違うファイルがあるときは、書かれたとおりのものを優先する
        for (i, f) in files.iter().enumerate() {
            by_path.insert(f.path.clone(), i);
        }
        Ok(Self {
            sha: sha.to_string(),
            files,
            submodules,
            by_path,
            dirs,
        })
    }

    pub fn file(&self, path: &str) -> Option<&TreeFile> {
        self.by_path
            .get(path)
            .or_else(|| self.by_path.get(&key(path)))
            .map(|&i| &self.files[i])
    }

    pub fn is_dir(&self, path: &str) -> bool {
        self.dirs.contains(&key(path))
    }
}

/// 解析結果のキー: パス（`#if` のシンボルが変わる）と blob。
type ParsedKey = (String, String);

/// 読んだコミットの記憶。作業ツリーのキャッシュ（`FileCache`）とは分ける。
#[derive(Default)]
pub struct Commits {
    /// 最後に使ったものが末尾。
    trees: Mutex<Vec<Arc<Tree>>>,
    parsed: Mutex<HashMap<ParsedKey, Arc<CachedFile>>>,
}

impl Commits {
    pub fn open(self: &Arc<Self>, dir: &Path, rev: &str) -> Result<Commit, String> {
        let sha = resolve(dir, rev)?;
        let known = {
            let mut trees = lock(&self.trees);
            trees.iter().position(|t| t.sha == sha).map(|i| {
                let t = trees.remove(i);
                trees.push(t.clone());
                t
            })
        };
        let tree = match known {
            Some(t) => t,
            None => {
                let t = Arc::new(Tree::load(dir, &sha)?);
                let mut trees = lock(&self.trees);
                trees.push(t.clone());
                if trees.len() > MAX_COMMITS {
                    trees.remove(0);
                }
                t
            }
        };
        Ok(Commit {
            tree,
            store: self.clone(),
            reader: Mutex::new(Reader::Closed),
            dir: dir.to_path_buf(),
            failed: Mutex::new(None),
        })
    }
}

enum Reader {
    Closed,
    Open {
        stdin: ChildStdin,
        stdout: BufReader<ChildStdout>,
        _guard: Guarded,
    },
}

/// 1 回の要求で読むコミット。
pub struct Commit {
    pub tree: Arc<Tree>,
    store: Arc<Commits>,
    /// 最初に中身を読むときに開き、要求の間は使い回す。
    reader: Mutex<Reader>,
    dir: std::path::PathBuf,
    failed: Mutex<Option<String>>,
}

impl Commit {
    pub fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        self.tree
            .file(path)
            .ok_or_else(|| "not in the commit".to_string())
            .and_then(|file| self.read_blob(&file.oid))
            .map_err(|e| format!("cannot read {path}: {e}"))
            // 1 つでも読めなければ、呼び出し側が欠けた答えを返さないように覚えておく
            .inspect_err(|e| {
                lock(&self.failed).get_or_insert_with(|| e.clone());
            })
    }

    pub fn failure(&self) -> Option<String> {
        lock(&self.failed).clone()
    }

    fn read_blob(&self, oid: &str) -> Result<Vec<u8>, String> {
        let mut reader = lock(&self.reader);
        if matches!(*reader, Reader::Closed) {
            let (guard, io) = Guarded::spawn(command(&self.dir).args(["cat-file", "--batch"]))?;
            *reader = Reader::Open {
                stdin: io.stdin.expect("stdin is piped"),
                stdout: BufReader::new(io.stdout),
                _guard: guard,
            };
        }
        let Reader::Open { stdin, stdout, .. } = &mut *reader else {
            unreachable!("opened above");
        };
        let io = |e: std::io::Error| format!("git cat-file failed or timed out: {e}");
        writeln!(stdin, "{oid}")
            .and_then(|()| stdin.flush())
            .map_err(io)?;
        let mut head = String::new();
        stdout.read_line(&mut head).map_err(io)?;
        // `<oid> blob <大きさ>`。なければ `<oid> missing`
        let len: usize = head
            .trim_end()
            .strip_prefix(oid)
            .and_then(|r| r.strip_prefix(" blob "))
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| match head.trim() {
                "" => "git cat-file stopped or timed out".to_string(),
                h => format!("git cat-file: {h}"),
            })?;
        let mut data = vec![0; len + 1]; // 末尾に改行が 1 つ付く
        stdout.read_exact(&mut data).map_err(io)?;
        data.pop();
        Ok(data)
    }

    /// 同じパスと中身を、同じシンボルの世代で解析した結果。
    pub fn parsed(&self, file: &TreeFile, generation: u64) -> Option<Arc<CachedFile>> {
        lock(&self.store.parsed)
            .get(&(file.path.clone(), file.oid.clone()))
            .filter(|c| c.generation == generation)
            .cloned()
    }

    pub fn remember(&self, file: &TreeFile, entry: Arc<CachedFile>) {
        let mut parsed = lock(&self.store.parsed);
        if parsed.len() >= MAX_PARSED {
            parsed.clear();
        }
        parsed.insert((file.path.clone(), file.oid.clone()), entry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refs::tests::{fake_worker, ready, sample};
    use crate::server::{LayerOneCall, OutlineParams};

    /// `GIT_NO_LAZY_FETCH` を知らない古い git でも、リポジトリの設定に書かれたコマンドを動かさない。
    #[test]
    fn a_missing_object_never_runs_a_command_from_the_repository_settings() {
        let (d, _ctx) = sample();
        let dir = d.path();
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "1",
            ],
            &["config", "core.repositoryformatversion", "1"],
            &["config", "extensions.partialClone", "origin"],
            &["config", "remote.origin.promisor", "true"],
            &["config", "remote.origin.url", "ext::sh -c touch% ran"],
            &["config", "protocol.ext.allow", "always"],
        ] {
            run(dir, args).unwrap();
        }
        let oid = run(dir, &["rev-parse", "HEAD:Assets/Player.cs"]).unwrap();
        let oid = String::from_utf8(oid).unwrap();
        let object = dir
            .join(".git/objects")
            .join(&oid[..2])
            .join(oid[2..].trim());
        // Windows では、読み取り専用のファイルを消せない
        std::fs::rename(object, dir.join("moved")).unwrap();
        let out = command(dir)
            .env("GIT_NO_LAZY_FETCH", "0")
            .args(["cat-file", "-p", oid.trim()])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(!dir.join("ran").exists(), "{out:?}");
    }

    /// ワーカーは作業ツリーの本文を持つ。コミットの本文を送ると、作業ツリーの答えが変わってしまう。
    #[tokio::test]
    async fn reading_a_commit_sends_nothing_to_the_worker() {
        let (d, mut ctx) = sample();
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "1",
            ],
        ] {
            run(d.path(), args).unwrap();
        }
        let (worker, seen) = fake_worker(ready(), |_| serde_json::json!({"result": {}})).await;
        ctx.worker = Some(worker.clone());
        let call = LayerOneCall::Outline(OutlineParams {
            path: "Assets/Player.cs".to_string(),
            rev: Some("HEAD".to_string()),
            ..Default::default()
        });
        let out = call.run(&ctx).unwrap();
        assert!(out.starts_with("[NOTE:COMMIT "), "{out}");
        // 先に送ったものがあれば、この要求より前に届いている
        worker
            .request("last", serde_json::Value::Null, TIMEOUT)
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        let methods: Vec<_> = seen.iter().map(|m| m["method"].clone()).collect();
        assert_eq!(methods, ["last"]);
    }
}

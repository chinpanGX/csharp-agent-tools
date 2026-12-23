//! プロジェクトを開く処理と、`root` 引数で読むサーバーのルート以外のプロジェクト（第1層だけ、読み取り専用）。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::paths::{PathGuard, is_within};
use crate::tools::Context;
use crate::workspace::{self, Workspace};

/// 開いたままにするプロジェクトの数。解析結果のキャッシュが、ソースの約 2 倍のメモリを使うため。
const MAX_OPEN: usize = 4;

/// ルートを決めて開く。`write_roots` は Unity かどうかから、書き込める領域を決める。
pub fn open(
    choice: workspace::RootChoice,
    solution: Option<&Path>,
    write_roots: impl FnOnce(bool) -> Vec<PathBuf>,
    read_only: bool,
) -> Result<(PathGuard, Workspace), String> {
    let unity = workspace::is_unity_root(&choice.root);
    let guard = PathGuard::new(&choice.root, &write_roots(unity), read_only)
        .map_err(|e| format!("cannot open root {}: {e}", choice.root.display()))?;
    let guard = if unity { guard } else { guard.dotnet() };
    let mut workspace = Workspace::load(guard.root(), solution);
    workspace.warnings.extend(choice.warning);
    workspace.root_note = choice.note;
    Ok((guard, workspace))
}

struct Open {
    /// 渡されたフォルダの実体パス。
    folder: PathBuf,
    /// 選んだルート。
    root: PathBuf,
    inputs: Vec<(PathBuf, u64, Option<std::time::SystemTime>)>,
    ctx: Arc<Context>,
}

#[derive(Default)]
pub struct Roots {
    /// `--allow-root` の実体パス。
    allowed: Vec<PathBuf>,
    /// 開いているプロジェクト。最後に使ったものが末尾。
    open: Mutex<Vec<Open>>,
}

impl Roots {
    pub fn new(allowed: &[PathBuf]) -> Result<Self, String> {
        let allowed = allowed
            .iter()
            .map(|a| {
                dunce::canonicalize(a)
                    .map_err(|e| format!("cannot open --allow-root {}: {e}", a.display()))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            allowed,
            open: Mutex::default(),
        })
    }

    pub fn is_empty(&self) -> bool {
        self.allowed.is_empty()
    }

    /// `root`（絶対パス、またはサーバーのルートからの相対パス）のプロジェクト。
    pub fn get(&self, main: &Arc<Context>, root: &str) -> Result<Arc<Context>, String> {
        let refused = || {
            format!(
                "root is not under a folder allowed with --allow-root, or does not exist: {root}"
            )
        };
        if root.trim().is_empty() {
            return Err("root must not be empty".to_string());
        }
        // リンクの張り替えに気づけるよう、開いているものでも毎回実体パスで確かめる
        let real = dunce::canonicalize(main.guard.root().join(root)).map_err(|_| refused())?;
        if real == main.guard.root() {
            return Ok(main.clone());
        }
        if !real.is_dir() || !self.allowed.iter().any(|a| is_within(&real, a)) {
            return Err(refused());
        }
        // 監視していないので、選ぶルートと csproj が変わっていないかを毎回確かめる
        let choice = workspace::choose_root(&real, false);
        let inputs = workspace::inputs(&choice.root);
        let mut open_roots = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let known = open_roots
            .iter()
            .position(|o| o.folder == real)
            .map(|i| open_roots.remove(i))
            .filter(|o| o.root == choice.root && o.inputs == inputs);
        let entry = match known {
            Some(o) => o,
            None => {
                let root = choice.root.clone();
                let (guard, workspace) = open(choice, None, |_| Vec::new(), true)?;
                Open {
                    folder: real,
                    root,
                    inputs,
                    ctx: Arc::new(Context::new(guard, workspace)),
                }
            }
        };
        let ctx = entry.ctx.clone();
        open_roots.push(entry);
        if open_roots.len() > MAX_OPEN {
            open_roots.remove(0);
        }
        Ok(ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_four_most_recently_used_projects() {
        let d = tempfile::tempdir().unwrap();
        for i in 0..6 {
            std::fs::create_dir_all(d.path().join(format!("p{i}/Assets"))).unwrap();
        }
        let main_dir = tempfile::tempdir().unwrap();
        let keep = workspace::RootChoice::keep(main_dir.path());
        let (guard, ws) = open(keep, None, |_| vec![], true).unwrap();
        let main = Arc::new(Context::new(guard, ws));
        let roots = Roots::new(&[d.path().to_path_buf()]).unwrap();
        let get = |i: usize| {
            let p = d.path().join(format!("p{i}"));
            roots.get(&main, p.to_str().unwrap()).unwrap()
        };
        let first = get(0);
        assert!(first.guard.read_only() && first.worker.is_none());
        for i in 1..4 {
            get(i);
        }
        assert!(Arc::ptr_eq(&first, &get(0)), "使い回す");
        get(4); // いちばん長く使っていない p1 を捨てる
        let names: Vec<_> = roots
            .open
            .lock()
            .unwrap()
            .iter()
            .map(|o| o.folder.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["p2", "p3", "p0", "p4"]);
        get(1); // 捨てたものも、もう一度読める
        // サーバーのルートは、許可がなくても今のものを使う
        let own = roots.get(&main, ".").unwrap();
        assert!(Arc::ptr_eq(&own, &main));
    }
}

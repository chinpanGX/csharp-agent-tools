//! csharp-agent-tools: Unity / C# 向け MCP サーバー（Rust フロント、第1層）。
//!
//! 標準入出力で MCP を話す。ログは標準エラーに出す（標準出力はプロトコル専用）。

mod cli;
mod dotnet;
mod edit;
mod format;
mod paths;
mod refs;
mod search;
mod server;
mod tools;
mod watch;
mod worker;
mod workspace;

use std::process::ExitCode;

use rmcp::ServiceExt;

use crate::cli::Command;
use crate::paths::PathGuard;
use crate::tools::Context;
use crate::workspace::Workspace;

/// ルートを決めて開く。`write_roots` は Unity かどうかから、書き込める領域を決める。
fn open(
    root: Option<&std::path::Path>,
    solution: Option<&std::path::Path>,
    write_roots: impl FnOnce(bool) -> Vec<std::path::PathBuf>,
    read_only: bool,
) -> Result<(PathGuard, Workspace), String> {
    let choice = match root {
        Some(root) => workspace::RootChoice::keep(root),
        None => workspace::choose_root(std::path::Path::new("."), solution.is_some()),
    };
    let unity = workspace::is_unity_root(&choice.root);
    let guard = PathGuard::new(&choice.root, &write_roots(unity), read_only)
        .map_err(|e| format!("cannot open root {}: {e}", choice.root.display()))?;
    let guard = if unity { guard } else { guard.dotnet() };
    let mut workspace = Workspace::load(guard.root(), solution);
    workspace.warnings.extend(choice.warning);
    workspace.root_note = choice.note;
    Ok((guard, workspace))
}

/// サブコマンド: ツールを 1 回だけ実行し、答えを標準出力に出す。
fn run_once(o: cli::Once) -> Result<(), String> {
    use std::io::Write;
    let (guard, workspace) = open(o.root.as_deref(), o.solution.as_deref(), |_| vec![], true)?;
    let text = server::run_once(&Context::new(guard, workspace), o.call)?;
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        // `| head` のように、読み手が先に閉じただけ
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        r => r.map_err(|e| format!("cannot write the answer: {e}")),
    }
}

/// 第2層のワーカーを探して起動し、読み込みを始めさせる。見つからなければ第1層だけで動く。
/// `entries` は .NET の入口(ルートからの相対)。Unity では None。
fn start_worker(
    opts: &cli::Options,
    root: &std::path::Path,
    entries: Option<Vec<String>>,
) -> Option<worker::WorkerClient> {
    let exe = std::env::current_exe().ok();
    let path = worker::find_worker(
        opts.worker.as_deref(),
        std::env::var_os("CSHARP_AGENT_TOOLS_WORKER"),
        exe.as_deref().and_then(std::path::Path::parent),
    );
    let Some(path) = path else {
        eprintln!("csharp-agent-tools: no C# worker found; semantic tools are disabled");
        return None;
    };
    let client = match worker::WorkerClient::spawn(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!(
                "csharp-agent-tools: cannot start worker {}: {e}; semantic tools are disabled",
                path.display()
            );
            return None;
        }
    };
    let mut states = client.subscribe();
    tokio::spawn(async move {
        while states.changed().await.is_ok() {
            let state = states.borrow_and_update().clone();
            eprintln!("csharp-agent-tools: worker state: {state:?}");
        }
    });
    let init = client.clone();
    let dotnet = entries.is_some();
    let params = worker::initialize_params(root, entries.as_deref());
    tokio::spawn(async move {
        let timeout = std::time::Duration::from_secs(30);
        match init.request("initialize", params, timeout).await {
            Ok(v) => match worker::check_kinds(&v, dotnet) {
                Ok(()) => eprintln!("csharp-agent-tools: worker initialized: {v}"),
                Err(e) => {
                    // 古いワーカーは kind を見ずに Unity として読み込みを続けるので、止める
                    eprintln!("csharp-agent-tools: {e}");
                    init.reject(e);
                    init.shutdown(std::time::Duration::from_secs(2)).await;
                }
            },
            Err(e) => {
                eprintln!("csharp-agent-tools: worker initialize failed: {e:?}");
                init.fail(format!("initialize failed: {e:?}"));
            }
        }
    });
    Some(client)
}

#[tokio::main]
async fn main() -> ExitCode {
    let opts = match cli::parse(std::env::args().skip(1)) {
        Ok(Command::Run(o)) => o,
        Ok(Command::Once(o)) => {
            return match run_once(o) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("csharp-agent-tools: {e}");
                    ExitCode::from(2)
                }
            };
        }
        Ok(Command::Help) => {
            print!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Command::Version) => {
            println!("csharp-agent-tools {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };

    let (guard, workspace) = match open(
        opts.root.as_deref(),
        opts.solution.as_deref(),
        |unity| opts.write_roots(unity),
        opts.read_only,
    ) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("csharp-agent-tools: {e}");
            return ExitCode::from(2);
        }
    };
    eprintln!(
        "csharp-agent-tools {}: root={} unity={} csproj={}",
        env!("CARGO_PKG_VERSION"),
        guard.root().display(),
        workspace.is_unity,
        workspace.projects.len()
    );
    if let Some(n) = &workspace.root_note {
        eprintln!("csharp-agent-tools: {n}");
    }
    for e in &workspace.entries {
        eprintln!("csharp-agent-tools: entry: {}", guard.display(e));
    }
    for w in &workspace.warnings {
        eprintln!("csharp-agent-tools: warning: {w}");
    }

    let entries: Vec<String> = workspace.entries.iter().map(|e| guard.display(e)).collect();
    let unity = workspace.is_unity;
    let mut ctx = Context::new(guard, workspace);
    let worker = if opts.no_semantic {
        eprintln!("csharp-agent-tools: --no-semantic: semantic tools are disabled");
        None
    } else if unity {
        start_worker(&opts, ctx.guard.root(), None)
    } else {
        eprintln!(
            "csharp-agent-tools: note: the C# worker runs MSBuild design-time builds, which execute code from this repository's project files (like opening it in an IDE); use --no-semantic to disable"
        );
        // 外されたファイルと取りこぼしの安全網の基準は、initialize を送る前に取る
        ctx.mark_load_start();
        start_worker(&opts, ctx.guard.root(), Some(entries))
    };
    ctx.worker = worker.clone();
    let server = server::Server::new(ctx);
    // ワーカーがあるときだけファイルを監視する（第1層のキャッシュは検索のたびに更新日時で確かめる）。
    let _watch = if worker.is_some() {
        match watch::start(server.context(), watch::DEFAULT_DEBOUNCE) {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!(
                    "csharp-agent-tools: cannot watch files: {e}; edits outside edit_symbol may not reach the semantic layer"
                );
                None
            }
        }
    } else {
        None
    };
    // 検索用のキャッシュを裏で作る（MCP の応答は待たせない）。
    let ctx = server.context();
    tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        let n = search::warm_up(&ctx);
        eprintln!(
            "csharp-agent-tools: indexed {n} files in {} ms",
            started.elapsed().as_millis()
        );
    });
    let service = match server.serve(rmcp::transport::stdio()).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("csharp-agent-tools: failed to start MCP session: {e}");
            std::process::exit(1);
        }
    };
    let code = match service.waiting().await {
        Ok(_) => 0,
        Err(e) => {
            eprintln!("csharp-agent-tools: {e}");
            1
        }
    };
    if let Some(w) = &worker {
        w.shutdown(std::time::Duration::from_secs(2)).await;
    }
    // 裏のキャッシュ作成が終わるのを待たずに終了する（ランタイムの破棄は blocking タスクを待つため）。
    std::process::exit(code)
}

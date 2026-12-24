//! 近似で答えない、第2層のツール。答えられないときは、理由を付けてエラーにする。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use csharp_agent_tools_syntax::symbols::SymbolKind;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::assets;
use crate::format::{Response, escape, header, row};
use crate::refs::byte_of;
use crate::search::MAX_LIMIT;
use crate::tools::{Context, Encoding};
use crate::worker::{WorkerError, WorkerState};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// ワーカーの答え。
struct Answer {
    value: Value,
    /// 読み込みが不完全なとき、解決できなかった参照の数。
    degraded: Option<u64>,
}

/// 読み込みを待ってからワーカーに尋ねる。`changed` は、保存した直後で本文が古いときに知らせ直すファイル。
async fn ask(
    ctx: &Context,
    method: &str,
    params: Value,
    changed: &str,
    wait_for_ready: Duration,
) -> Result<Answer, String> {
    let unavailable = |why: String| format!("no answer from the semantic layer: {why}");
    let Some(worker) = &ctx.worker else {
        return Err(unavailable("no C# worker is running".to_string()));
    };
    let degraded = match worker.wait_ready(wait_for_ready).await {
        WorkerState::Ready(_) => None,
        WorkerState::Degraded(s) => Some(s.unresolved_references),
        WorkerState::Starting | WorkerState::Loading => {
            return Err(unavailable(
                "it is still loading; retry, or raise wait_for_ready_ms (max 30000)".to_string(),
            ));
        }
        WorkerState::Failed(m) => return Err(unavailable(format!("it failed to load: {m}"))),
        WorkerState::Exited(m) => return Err(unavailable(format!("the C# worker exited: {m}"))),
    };
    let mut reply = worker
        .request(method, params.clone(), REQUEST_TIMEOUT)
        .await;
    if matches!(&reply, Err(WorkerError::RequestFailed(m)) if m.contains("changed on disk")) {
        worker.notify("filesChanged", json!({ "paths": [changed] }));
        reply = worker.request(method, params, REQUEST_TIMEOUT).await;
    }
    match reply {
        Ok(value) => Ok(Answer { value, degraded }),
        Err(WorkerError::Remote(m) | WorkerError::RequestFailed(m)) => Err(unavailable(m)),
        Err(WorkerError::NotReady) => Err(unavailable("it is still loading".to_string())),
        Err(WorkerError::Timeout) => Err(unavailable(format!(
            "the C# worker did not answer within {} seconds",
            REQUEST_TIMEOUT.as_secs()
        ))),
        Err(WorkerError::Exited(m)) => Err(unavailable(format!("the C# worker exited: {m}"))),
    }
}

fn state_headers(res: &mut Response, degraded: Option<u64>, reloading: bool) {
    if let Some(n) = degraded {
        res.header(header(
            "WARN",
            "DEGRADED",
            &[
                ("unresolved_refs", n.to_string()),
                ("note", "results may be incomplete".to_string()),
            ],
        ));
    }
    if reloading {
        res.header(header(
            "NOTE",
            "RELOADING",
            &[(
                "note",
                "the projects are being reloaded; answered from the previous load (file edits are applied)".to_string(),
            )],
        ));
    }
}

// ---------------------------------------------------------------- get_type_info

pub struct TypeQuery {
    pub path: String,
    /// 1 始まり。
    pub line: usize,
    /// 1 始まり（UTF-16 のコード単位）。
    pub column: usize,
    pub wait_for_ready: Duration,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TypeResult {
    answers: Vec<TypeAnswer>,
    #[serde(default)]
    reloading: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TypeAnswer {
    expression: String,
    #[serde(rename = "type")]
    type_name: Option<String>,
    base_types: Vec<String>,
    symbol: Option<TypeSymbol>,
    error: Option<String>,
    projects: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TypeSymbol {
    name: String,
    kind: String,
    containing_type: Option<String>,
    assembly: Option<String>,
    locations: Vec<Place>,
    #[serde(default)]
    more_locations: usize,
}

#[derive(Debug, Deserialize)]
struct Place {
    path: String,
    line: usize,
}

pub async fn get_type_info(ctx: Arc<Context>, q: TypeQuery) -> Result<String, String> {
    let c = ctx.clone();
    let (path, line, column) = (q.path, q.line, q.column);
    let (display, params) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        // .NET: 監視の取りこぼしを、聞く前に送る(Unity では何もしない)
        crate::watch::sweep(&c);
        let file = c.guard.resolve_read(&path).map_err(|e| e.to_string())?;
        let source = std::fs::read(&file).map_err(|e| format!("cannot read {path}: {e}"))?;
        if Encoding::detect(&source) == Encoding::Utf16 {
            return Err(format!(
                "{path} is UTF-16; save it as UTF-8 to use this tool"
            ));
        }
        let byte = byte_of(&source, line, column)?;
        let display = c.guard.display(&file);
        // byteOffset があると、ワーカーは本文がディスクと同じかを確かめる(監視の通知は保存より遅れる)
        let params = json!({ "path": display, "line": line, "column": column, "byteOffset": byte });
        Ok((display, params))
    })
    .await
    .map_err(|e| e.to_string())??;
    let answer = ask(
        &ctx,
        "inspectExpression",
        params,
        &display,
        q.wait_for_ready,
    )
    .await?;
    let result: TypeResult = serde_json::from_value(answer.value)
        .map_err(|e| format!("unexpected reply from the C# worker: {e}"))?;

    let mut res = Response::default();
    state_headers(&mut res, answer.degraded, result.reloading);
    for a in result.answers {
        let mut line = |name: &str, value: &str| {
            res.line(row(&[name, &escape(value)]));
        };
        line("expression", &a.expression);
        if let Some(p) = &a.projects {
            line("projects", &p.join(", "));
        }
        line("type", a.type_name.as_deref().unwrap_or("-"));
        if !a.base_types.is_empty() {
            line("base_types", &a.base_types.join(", "));
        }
        match &a.symbol {
            Some(s) => {
                line("symbol", &format!("{} {}", s.kind, s.name));
                if let Some(t) = &s.containing_type {
                    line("declared_in", t);
                }
                if s.locations.is_empty() {
                    let assembly = s.assembly.as_deref().unwrap_or("(unknown)");
                    line("defined_at", &format!("assembly {assembly}"));
                }
                for p in &s.locations {
                    line("defined_at", &format!("{}:{}", p.path, p.line));
                }
                if s.more_locations > 0 {
                    line("defined_at", &format!("(+{} more)", s.more_locations));
                }
            }
            None => line("symbol", "-"),
        }
        if let Some(e) = &a.error {
            line("error", e);
        }
    }
    Ok(res.render())
}

// ---------------------------------------------------------------- get_diagnostics

pub struct DiagnosticsQuery {
    pub path: String,
    pub limit: usize,
    pub wait_for_ready: Duration,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticsResult {
    diagnostics: Vec<FileDiagnostic>,
    total: usize,
    not_in_project: Vec<String>,
    guessed: Vec<GuessedFile>,
    failed_analyzers: Vec<String>,
    project_errors: Vec<String>,
    inactive_branches: usize,
    inactive_files: usize,
    #[serde(default)]
    reloading: bool,
}

#[derive(Debug, Deserialize)]
struct FileDiagnostic {
    path: String,
    line: usize,
    column: usize,
    id: String,
    message: String,
    projects: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct GuessedFile {
    project: String,
}

/// 調べる .cs のパス(ルートからの相対)。
fn diagnosed_files(ctx: &Context, path: &str) -> Result<Vec<String>, String> {
    let is_cs = |name: &str| name.to_ascii_lowercase().ends_with(".cs");
    let target = ctx.guard.resolve_read(path).map_err(|e| e.to_string())?;
    if ctx.is_dir(&target) {
        if ctx.guard.display(&target).is_empty() || target == ctx.guard.root() {
            return Err(
                "path must be a file or a folder below the project root, not the root itself"
                    .to_string(),
            );
        }
        let mut files = Vec::new();
        ctx.files_under(&target, &is_cs, &mut files);
        return Ok(files.iter().map(|f| ctx.guard.display(&f.path)).collect());
    }
    if !ctx.is_file(&target) {
        return Err(format!("not found: {path}"));
    }
    let display = ctx.guard.display(&target);
    if !is_cs(&display) {
        return Err(format!("not a .cs file: {path}"));
    }
    Ok(vec![display])
}

/// 読み込んだどのプロジェクトにもないので、調べていないファイル。
fn not_checked_header(res: &mut Response, files: &[String]) {
    if files.is_empty() {
        return;
    }
    let paths = files[..files.len().min(3)].join(", ");
    res.header(header(
        "WARN",
        "NOT_CHECKED",
        &[("files", files.len().to_string()), ("paths", paths)],
    ));
}

pub async fn get_diagnostics(ctx: Arc<Context>, q: DiagnosticsQuery) -> Result<String, String> {
    let limit = q.limit.clamp(1, MAX_LIMIT);
    let c = ctx.clone();
    let path = q.path.clone();
    let files = tokio::task::spawn_blocking(move || {
        let files = diagnosed_files(&c, &path)?;
        // .NET: 監視の取りこぼしを、聞く前に送る(Unity では何もしない)
        crate::watch::sweep(&c);
        Ok::<_, String>(files)
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut res = Response::with_limit(limit);
    if files.is_empty() {
        res.header(header("NOTE", "NO_FILES", &[("path", q.path)]));
        return Ok(res.render());
    }
    let answer = ask(
        &ctx,
        "getDiagnostics",
        json!({ "paths": files, "limit": limit }),
        &q.path,
        q.wait_for_ready,
    )
    .await?;
    let r: DiagnosticsResult = serde_json::from_value(answer.value)
        .map_err(|e| format!("unexpected reply from the C# worker: {e}"))?;
    let checked = files.len().saturating_sub(r.not_in_project.len());
    if checked == 0 {
        return Err(format!(
            "no answer from the semantic layer: {} is not in any loaded project",
            q.path
        ));
    }

    state_headers(&mut res, answer.degraded, r.reloading);
    let mut head = |kind: &str, code: &str, fields: &[(&str, String)]| {
        res.header(header(kind, code, fields));
    };
    if r.total == 0 {
        head("NOTE", "NO_ERRORS", &[("files", checked.to_string())]);
    }
    let shown = r.diagnostics.len();
    if r.total > shown {
        head(
            "NOTE",
            "TRUNCATED",
            &[("shown", shown.to_string()), ("total", r.total.to_string())],
        );
    }
    let mut guessed = BTreeMap::new();
    for g in r.guessed {
        *guessed.entry(g.project).or_insert(0) += 1;
    }
    for (project, files) in guessed {
        head(
            "NOTE",
            "PROJECT_GUESSED",
            &[("project", project), ("files", files.to_string())],
        );
    }
    not_checked_header(&mut res, &r.not_in_project);
    let mut head = |kind: &str, code: &str, fields: &[(&str, String)]| {
        res.header(header(kind, code, fields));
    };
    if !r.failed_analyzers.is_empty() {
        head(
            "WARN",
            "ANALYZER_FAILED",
            &[("names", r.failed_analyzers.join(", "))],
        );
    }
    if let Some(first) = r.project_errors.first() {
        // ソースジェネレーターは、文にスタックトレースを入れることがある
        let short: String = first.chars().take(200).collect();
        let more = if short.len() < first.len() { "..." } else { "" };
        head(
            "WARN",
            "PROJECT_ERRORS",
            &[
                ("count", r.project_errors.len().to_string()),
                ("first", short + more),
            ],
        );
    }
    if r.inactive_branches > 0 {
        head(
            "NOTE",
            "PREPROCESSOR",
            &[
                ("inactive_branches", r.inactive_branches.to_string()),
                ("files", r.inactive_files.to_string()),
            ],
        );
    }
    for d in r.diagnostics {
        let place = format!("[ERROR] {}:{}:{}", escape(&d.path), d.line, d.column);
        let mut columns = vec![place, d.id, escape(&d.message)];
        if let Some(p) = d.projects {
            columns.push(format!("projects={}", escape(&p.join(", "))));
        }
        res.line(row(&columns.iter().map(String::as_str).collect::<Vec<_>>()));
    }
    res.add_omitted(r.total.saturating_sub(shown));
    Ok(res.render())
}

// ---------------------------------------------------------------- find_unused_scripts

pub struct UnusedQuery {
    pub path: String,
    pub limit: usize,
    pub wait_for_ready: Duration,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnusedResult {
    checked: usize,
    in_assets: usize,
    in_code: usize,
    scripts: Vec<UnusedScript>,
    not_in_project: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct UnusedScript {
    path: String,
    line: usize,
    name: String,
    /// アセットの中の GUID が、このクラスを指すファイル。
    files: Vec<String>,
    /// 使われているかもしれないときの手がかりと、その場所。
    reason: Option<String>,
    at: Option<String>,
}

pub async fn find_unused_scripts(ctx: Arc<Context>, q: UnusedQuery) -> Result<String, String> {
    let c = ctx.clone();
    let path = q.path.clone();
    let (files, sources, used) = tokio::task::spawn_blocking(move || {
        let files = diagnosed_files(&c, &path)?;
        // ほかのフォルダのアセットは読まないので、使われていないと言えない
        if !files.iter().all(|f| is_in_assets_or_packages(f)) {
            return Err(format!("path must be under Assets or Packages: {path}"));
        }
        let mut used = assets::used_scripts(&c, &files);
        let sources = assets::sources(&c, &files, &mut used.missed);
        Ok((files, sources, used))
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut res = Response::with_limit(q.limit.clamp(1, MAX_LIMIT));
    if files.is_empty() {
        res.header(header("NOTE", "NO_FILES", &[("path", q.path)]));
        return Ok(res.render());
    }
    let answer = ask(
        &ctx,
        "findUnusedScripts",
        json!({ "files": files, "attached": used.files, "sources": sources, "scriptNames": used.names }),
        &q.path,
        q.wait_for_ready,
    )
    .await?;
    let r: UnusedResult = serde_json::from_value(answer.value)
        .map_err(|e| format!("unexpected reply from the C# worker: {e}"))?;
    if r.not_in_project.len() >= files.len() {
        return Err(format!(
            "no answer from the semantic layer: {} is not in any loaded project",
            q.path
        ));
    }
    state_headers(&mut res, answer.degraded, false);
    assets::missed_headers(&mut res, &used.missed);
    not_checked_header(&mut res, &r.not_in_project);
    tokio::task::spawn_blocking(move || format_unused(&ctx, res, r, &files, used.without_guid))
        .await
        .map_err(|e| e.to_string())
}

fn is_in_assets_or_packages(path: &str) -> bool {
    let top = path.split('/').next().unwrap_or("");
    top.eq_ignore_ascii_case("Assets") || top.eq_ignore_ascii_case("Packages")
}

fn format_unused(
    ctx: &Context,
    mut res: Response,
    r: UnusedResult,
    asked: &[String],
    mut without_guid: Vec<String>,
) -> String {
    // partial のクラスには、聞いた範囲の外のファイルもある。そのファイルをアセットが使っていないかも確かめる
    let others: Vec<String> = r
        .scripts
        .iter()
        .flat_map(|s| &s.files)
        .filter(|f| !asked.contains(f))
        .cloned()
        .collect();
    let mut used = Vec::new();
    if !others.is_empty() {
        let found = assets::used_scripts(ctx, &others);
        used = found.files;
        without_guid.extend(found.without_guid);
    }
    let (in_assets, mut rest): (Vec<_>, Vec<_>) = r
        .scripts
        .into_iter()
        .partition(|s| s.files.iter().any(|f| used.contains(f)));
    for s in rest.iter_mut().filter(|s| s.reason.is_none()) {
        if let Some(f) = s.files.iter().find(|f| without_guid.contains(f)) {
            s.at = Some(format!("{f}.meta"));
            s.reason = Some("no_meta".to_string());
        }
    }
    let (unused, check): (Vec<_>, Vec<_>) = rest.into_iter().partition(|s| s.reason.is_none());
    res.header(header(
        "NOTE",
        "SCRIPTS",
        &[
            ("checked", r.checked.to_string()),
            ("in_assets", (r.in_assets + in_assets.len()).to_string()),
            ("in_code", r.in_code.to_string()),
            ("unused", unused.len().to_string()),
            ("check", check.len().to_string()),
        ],
    ));
    for s in unused.iter().chain(&check) {
        if res.is_full() {
            res.add_omitted(1);
            continue;
        }
        let kind = if s.reason.is_some() {
            "CHECK"
        } else {
            "UNUSED"
        };
        let mut columns = vec![
            format!("[{kind}] {}:{}", escape(&s.path), s.line),
            escape(&type_anchor(ctx, s)),
        ];
        let at = s.at.as_deref().unwrap_or("-");
        let why = match s.reason.as_deref() {
            None => None,
            Some("string") => Some(format!("the name is in a string: {at}")),
            Some("inactive") => Some(format!("the name is in an inactive #if branch: {at}")),
            Some("not_in_project") => Some(format!(
                "the name is in a file outside the loaded projects: {at}"
            )),
            Some("no_meta") => Some(format!(
                "assets were not checked, its .meta file cannot be read: {at}"
            )),
            Some("unresolved") => Some(format!("the name could not be resolved: {at}")),
            Some("attribute") => Some(format!("code may find it by its attribute: {at}")),
            Some(other) => Some(format!("{other}: {at}")),
        };
        columns.extend(why.map(|w| escape(&w)));
        res.line(row(&columns.iter().map(String::as_str).collect::<Vec<_>>()));
    }
    res.render()
}

/// クラスのアンカー。ファイルを読めなければ、名前だけ。
fn type_anchor(ctx: &Context, s: &UnusedScript) -> String {
    let simple = s.name.rsplit('.').next().unwrap_or(&s.name);
    let simple = simple.split('<').next().unwrap_or(simple);
    let file = ctx.guard.resolve_read(&s.path).ok();
    let cached = file.and_then(|f| ctx.cache.get(ctx, &f).ok());
    cached
        .and_then(|c| {
            let found = c.symbols.symbols.iter().find(|t| {
                t.kind == SymbolKind::Type
                    && t.name == simple
                    && (t.start_line..=t.end_line).contains(&s.line)
            });
            found.map(|t| t.anchor())
        })
        .unwrap_or_else(|| s.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::refs::tests::{fake_worker, ready, sample};

    fn query() -> TypeQuery {
        TypeQuery {
            path: "Assets/Player.cs".to_string(),
            line: 7,
            column: 14, // `speed++;` の `++`。識別子でない位置も送る
            wait_for_ready: Duration::from_millis(50),
        }
    }

    fn answer() -> Value {
        json!({"result": {"answers": [
            {"expression": "list.Where(x)", "type": "IEnumerable<int>", "baseTypes": [],
             "symbol": {"name": "System.Linq.Enumerable.Where<int>(int)", "kind": "Method",
                        "containingType": "System.Linq.Enumerable", "assembly": "System.Linq", "locations": []},
             "projects": ["Lib(net8.0)"]},
            {"expression": "enemy", "type": "Enemy", "baseTypes": ["UnityEngine.Object", "object"],
             "symbol": {"name": "Player.enemy", "kind": "Field", "containingType": "Player",
                        "assembly": "Game", "locations": [{"path": "Assets/Player.cs", "line": 4, "column": 9}]},
             "error": "CS1061: a | b"}
        ]}})
    }

    #[tokio::test]
    async fn shows_the_type_and_where_the_symbol_is_defined() {
        let (d, mut ctx) = sample();
        let (w, seen) = fake_worker(ready(), |_| answer()).await;
        ctx.worker = Some(w);
        let out = get_type_info(Arc::new(ctx), query()).await.unwrap();
        assert_eq!(
            out,
            "expression | list.Where(x)\nprojects | Lib(net8.0)\ntype | IEnumerable<int>\nsymbol | Method System.Linq.Enumerable.Where<int>(int)\ndeclared_in | System.Linq.Enumerable\ndefined_at | assembly System.Linq\nexpression | enemy\ntype | Enemy\nbase_types | UnityEngine.Object, object\nsymbol | Field Player.enemy\ndeclared_in | Player\ndefined_at | Assets/Player.cs:4\nerror | CS1061: a \\| b\n"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0]["method"], "inspectExpression");
        // Unity でも送る。ワーカーは、これがあるときだけ本文が古くないかを確かめる
        let source = std::fs::read(d.path().join("Assets/Player.cs")).unwrap();
        let byte = byte_of(&source, 7, 14).unwrap();
        assert_eq!(
            seen[0]["params"],
            json!({"path":"Assets/Player.cs","line":7,"column":14,"byteOffset":byte})
        );
    }

    #[tokio::test]
    async fn degraded_load_is_reported() {
        let (_d, mut ctx) = sample();
        let status = json!({"state": "degraded", "unresolvedReferences": 3});
        let (w, _) = fake_worker(status, |_| answer()).await;
        ctx.worker = Some(w);
        let out = get_type_info(Arc::new(ctx), query()).await.unwrap();
        assert!(out.starts_with("[WARN:DEGRADED unresolved_refs=3"), "{out}");
    }

    /// 近似を返さず、理由の付いたエラーにする。
    #[tokio::test]
    async fn every_failure_is_an_error_with_the_reason() {
        let (_d, ctx) = sample();
        let e = get_type_info(Arc::new(ctx), query()).await.unwrap_err();
        assert!(e.contains("no C# worker"), "{e}");
        for (status, reply, reason) in [
            (json!({"state": "loading"}), json!({}), "still loading"),
            (
                json!({"state": "failed", "message": "boom"}),
                json!({}),
                "boom",
            ),
            (
                ready(),
                json!({"error": {"code": -32001, "message": "no expression here"}}),
                "no expression here",
            ),
            (
                ready(),
                json!({"error": {"code": -32002, "message": "x"}}),
                "still loading",
            ),
        ] {
            let (_d, mut ctx) = sample();
            let (w, _) = fake_worker(status, move |_| reply.clone()).await;
            ctx.worker = Some(w);
            let e = get_type_info(Arc::new(ctx), query()).await.unwrap_err();
            assert!(e.contains(reason), "{reason}: {e}");
        }
        // UTF-16 のファイルは、位置を数えられない
        let (d, ctx) = sample();
        std::fs::write(d.path().join("Assets/Player.cs"), b"\xFF\xFEc\0\n\0").unwrap();
        let q = TypeQuery {
            line: 1,
            column: 1,
            ..query()
        };
        let e = get_type_info(Arc::new(ctx), q).await.unwrap_err();
        assert!(e.contains("UTF-16"), "{e}");
        for (line, column) in [(0, 1), (1, 0), (999, 1), (7, 999)] {
            let (_d, ctx) = sample();
            let q = TypeQuery {
                line,
                column,
                ..query()
            };
            assert!(get_type_info(Arc::new(ctx), q).await.is_err());
        }
    }

    fn diagnostics(path: &str) -> DiagnosticsQuery {
        DiagnosticsQuery {
            path: path.to_string(),
            limit: 50,
            wait_for_ready: Duration::from_millis(50),
        }
    }

    fn no_errors() -> Value {
        json!({"result": {"diagnostics": [], "total": 0, "notInProject": [], "guessed": [],
                          "failedAnalyzers": [], "projectErrors": [], "inactiveBranches": 0, "inactiveFiles": 0}})
    }

    async fn diagnose(
        status: Value,
        reply: Value,
        path: &str,
    ) -> (Result<String, String>, Vec<Value>) {
        let (d, mut ctx) = sample();
        for path in reply["result"]["notInProject"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let file = d.path().join(path.as_str().unwrap());
            if !file.exists() {
                std::fs::write(file, "").unwrap();
            }
        }
        let (w, seen) = fake_worker(status, move |_| reply.clone()).await;
        ctx.worker = Some(w);
        let out = get_diagnostics(Arc::new(ctx), diagnostics(path)).await;
        let seen = seen.lock().unwrap().clone();
        (out, seen)
    }

    #[tokio::test]
    async fn diagnostics_of_a_folder_are_one_line_each_with_headers() {
        let reply = json!({"result": {
            "diagnostics": [
                {"path": "Assets/Other.cs", "line": 3, "column": 9, "id": "CS1061", "message": "a | b"},
                {"path": "Assets/Player.cs", "line": 1, "column": 2, "id": "CS0103", "message": "no", "projects": ["Lib(net48)", "Lib(net8.0)"]}
            ],
            "total": 5, "notInProject": ["Assets/N1.cs", "Assets/N2.cs", "Assets/N3.cs", "Assets/N4.cs"],
            "guessed": [{"path": "Assets/Player.cs", "project": "Game"}, {"path": "Assets/Other.cs", "project": "Assembly-CSharp"},
                        {"path": "Assets/Z.cs", "project": "Game"}],
            "failedAnalyzers": ["X.dll", "Y"], "projectErrors": [format!("CS0006: {}", "x".repeat(300)), "CS5001: main"],
            "inactiveBranches": 3, "inactiveFiles": 2, "reloading": true
        }});
        let (out, seen) = diagnose(
            json!({"state": "degraded", "unresolvedReferences": 3}),
            reply,
            "Assets",
        )
        .await;
        assert_eq!(
            out.unwrap().lines().collect::<Vec<_>>(),
            [
                "[WARN:DEGRADED unresolved_refs=3 note=\"results may be incomplete\"]",
                "[NOTE:RELOADING note=\"the projects are being reloaded; answered from the previous load (file edits are applied)\"]",
                "[NOTE:TRUNCATED shown=2 total=5]",
                "[NOTE:PROJECT_GUESSED project=Assembly-CSharp files=1]",
                "[NOTE:PROJECT_GUESSED project=Game files=2]",
                "[WARN:NOT_CHECKED files=4 paths=\"Assets/N1.cs, Assets/N2.cs, Assets/N3.cs\"]",
                "[WARN:ANALYZER_FAILED names=\"X.dll, Y\"]",
                &format!(
                    "[WARN:PROJECT_ERRORS count=2 first=\"CS0006: {}...\"]",
                    "x".repeat(192)
                ),
                "[NOTE:PREPROCESSOR inactive_branches=3 files=2]",
                "[ERROR] Assets/Other.cs:3:9 | CS1061 | a \\| b",
                "[ERROR] Assets/Player.cs:1:2 | CS0103 | no | projects=Lib(net48), Lib(net8.0)",
                "... (+3 more items omitted; refine filter or raise limit)",
            ]
        );
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["method"], "getDiagnostics");
        assert_eq!(
            seen[0]["params"],
            json!({"paths": ["Assets/N1.cs", "Assets/N2.cs", "Assets/N3.cs", "Assets/N4.cs", "Assets/Other.cs", "Assets/Player.cs"], "limit": 50})
        );
    }

    #[tokio::test]
    async fn no_errors_is_stated_with_the_number_of_checked_files() {
        let (out, seen) = diagnose(ready(), no_errors(), "Assets/Player.cs").await;
        assert_eq!(out.unwrap(), "[NOTE:NO_ERRORS files=1]\n");
        assert_eq!(seen[0]["params"]["paths"], json!(["Assets/Player.cs"]));

        let mut one_skipped = no_errors();
        one_skipped["result"]["notInProject"] = json!(["Assets/Other.cs"]);
        let (out, _) = diagnose(ready(), one_skipped, "Assets").await;
        assert!(
            out.unwrap()
                .starts_with("[NOTE:NO_ERRORS files=1]\n[WARN:NOT_CHECKED files=1 ")
        );
    }

    #[tokio::test]
    async fn files_outside_every_project_are_an_error() {
        let mut none = no_errors();
        none["result"]["notInProject"] = json!(["Assets/Other.cs", "Assets/Player.cs"]);
        let (out, _) = diagnose(ready(), none, "Assets").await;
        let e = out.unwrap_err();
        assert!(e.starts_with("no answer from the semantic layer: "), "{e}");
        assert!(e.contains("not in any loaded project"), "{e}");
    }

    #[tokio::test]
    async fn invalid_targets_are_refused_without_asking_the_worker() {
        for path in [
            ".",
            "",
            "Assets/..",
            "Assets/Nope.cs",
            "Assets/note.txt",
            "../x.cs",
        ] {
            let (d, mut ctx) = sample();
            std::fs::write(d.path().join("Assets/note.txt"), "x").unwrap();
            let (w, seen) = fake_worker(ready(), |_| no_errors()).await;
            ctx.worker = Some(w);
            let out = get_diagnostics(Arc::new(ctx), diagnostics(path)).await;
            assert!(out.is_err(), "{path}: {out:?}");
            assert!(seen.lock().unwrap().is_empty(), "{path}");
        }
        let (d, ctx) = sample();
        std::fs::create_dir(d.path().join("Assets/Empty")).unwrap();
        let out = get_diagnostics(Arc::new(ctx), diagnostics("Assets/Empty")).await;
        assert_eq!(out.unwrap(), "[NOTE:NO_FILES path=\"Assets/Empty\"]\n");
    }

    #[tokio::test]
    async fn diagnostics_never_fall_back_to_a_guess() {
        let (_d, ctx) = sample();
        let e = get_diagnostics(Arc::new(ctx), diagnostics("Assets"))
            .await
            .unwrap_err();
        assert!(e.contains("no C# worker"), "{e}");
        for (status, reply, reason) in [
            (json!({"state": "loading"}), no_errors(), "still loading"),
            (
                json!({"state": "failed", "message": "boom"}),
                no_errors(),
                "boom",
            ),
            (
                ready(),
                json!({"error": {"code": -32001, "message": "cannot read a file"}}),
                "cannot read a file",
            ),
            (ready(), json!({"result": {}}), "unexpected reply"),
        ] {
            let (out, _) = diagnose(status, reply, "Assets").await;
            let e = out.unwrap_err();
            assert!(e.contains(reason), "{reason}: {e}");
        }
    }

    #[tokio::test]
    async fn the_limit_is_at_most_200() {
        for (limit, sent) in [(0, 1), (999, 200)] {
            let (_d, mut ctx) = sample();
            let (w, seen) = fake_worker(ready(), |_| no_errors()).await;
            ctx.worker = Some(w);
            let q = DiagnosticsQuery {
                limit,
                ..diagnostics("Assets")
            };
            get_diagnostics(Arc::new(ctx), q).await.unwrap();
            assert_eq!(seen.lock().unwrap()[0]["params"]["limit"], sent);
        }
    }

    fn unused(path: &str, limit: usize) -> UnusedQuery {
        UnusedQuery {
            path: path.to_string(),
            limit,
            wait_for_ready: Duration::from_millis(50),
        }
    }

    const PLAYER_GUID: &str = "0123456789abcdef0123456789abcdef";

    /// Player だけがプレハブに付いているプロジェクト。
    fn project_with_a_prefab() -> (tempfile::TempDir, Context) {
        let (d, ctx) = sample();
        for (path, text) in [
            ("Player.cs.meta", format!("guid: {PLAYER_GUID}\n")),
            ("Other.cs.meta", format!("guid: {}\n", "f".repeat(32))),
            (
                "P.prefab",
                format!(
                    "%YAML 1.1\n--- !u!114 &1\nMonoBehaviour:\n  m_Script: {{fileID: 11500000, guid: {PLAYER_GUID}, type: 3}}\n"
                ),
            ),
            ("Binary.asset", "\0".to_string()),
            (
                "ByName.asset",
                "%YAML 1.1\n--- !u!114 &1\nMonoBehaviour:\n  m_Script: {fileID: 0}\n  m_Name: \n  m_EditorClassIdentifier: Game::Game.ByName\n".to_string(),
            ),
        ] {
            std::fs::write(d.path().join("Assets").join(path), text).unwrap();
        }
        (d, ctx)
    }

    #[tokio::test]
    async fn unused_scripts_are_listed_before_the_ones_to_check() {
        let script = |line, name: &str, reason: Value, at: &str| {
            json!({"path": "Assets/Other.cs", "line": line, "name": name,
                   "files": ["Assets/Other.cs"], "reason": reason, "at": at})
        };
        let reply = json!({"result": {
            "checked": 10, "inAssets": 1, "inCode": 3, "notInProject": ["Assets/New.cs"],
            "scripts": [
                script(1, "Game.Other", json!("string"), "Assets/A.cs:2"),
                script(1, "Other", json!("inactive"), "Assets/A|B.cs:3"),
                script(1, "Other", json!("unresolved"), "Assets/A.cs:4"),
                script(1, "Other", json!("attribute"), "Lib.Register"),
                script(1, "Other", json!("not_in_project"), "Assets/B.cs:5"),
                script(1, "Other", json!(null), ""),
            ]
        }});
        let (_d, mut ctx) = project_with_a_prefab();
        let (w, seen) = fake_worker(ready(), move |_| reply.clone()).await;
        ctx.worker = Some(w);
        let ctx = Arc::new(ctx);
        let out = find_unused_scripts(ctx.clone(), unused("Assets", 50))
            .await
            .unwrap();
        let place = "Assets/Other.cs:1 | T:Other#";
        let lines: Vec<String> = out
            .lines()
            .map(|l| match l.split_once(place) {
                // ハッシュの 6 桁は比べない
                Some((head, rest)) => format!("{head}{place}{}", &rest[6..]),
                None => l.to_string(),
            })
            .collect();
        assert_eq!(
            lines,
            [
                "[NOTE:ASSETS_NOT_READ count=1 paths=\"Assets/Binary.asset\" note=\"not saved as text, so scripts used there are not known\"]".to_string(),
                "[WARN:NOT_CHECKED files=1 paths=\"Assets/New.cs\"]".to_string(),
                "[NOTE:SCRIPTS checked=10 in_assets=1 in_code=3 unused=1 check=5]".to_string(),
                format!("[UNUSED] {place}"),
                format!("[CHECK] {place} | the name is in a string: Assets/A.cs:2"),
                format!("[CHECK] {place} | the name is in an inactive #if branch: Assets/A\\|B.cs:3"),
                format!("[CHECK] {place} | the name could not be resolved: Assets/A.cs:4"),
                format!("[CHECK] {place} | code may find it by its attribute: Lib.Register"),
                format!("[CHECK] {place} | the name is in a file outside the loaded projects: Assets/B.cs:5"),
            ]
        );
        assert_eq!(seen.lock().unwrap()[0]["method"], "findUnusedScripts");
        assert_eq!(
            seen.lock().unwrap()[0]["params"],
            json!({"files": ["Assets/Other.cs", "Assets/Player.cs"], "attached": ["Assets/Player.cs"],
                   "sources": ["Assets/Other.cs", "Assets/Player.cs"], "scriptNames": ["Game.ByName"]})
        );
        let out = find_unused_scripts(ctx, unused("Assets", 1)).await.unwrap();
        assert!(out.contains("unused=1 check=5]"), "{out}");
        assert!(out.contains("(+5 more items omitted"), "{out}");
    }

    /// 使っている場所を探すファイルと、アセットが使うスクリプト。
    async fn searched(path: &str) -> (Value, Value) {
        let (d, mut ctx) = sample();
        let guid = |c: &str| c.repeat(32);
        for (path, text) in [
            ("Assets/Plugins/bin/New.cs", String::new()),
            ("Assets/Samples~/Sample.cs", String::new()),
            ("Packages/com.me.core/Core.cs", String::new()),
            (
                "Packages/com.me.core/Core.cs.meta",
                format!("guid: {}\n", guid("a")),
            ),
            ("Packages/com.me.core/View.cs", String::new()),
            (
                "Packages/com.me.core/View.cs.meta",
                format!("guid: {}\n", guid("b")),
            ),
            ("Library/PackageCache/com.you.ui@1.0.0/Ui.cs", String::new()),
            (
                "Library/PackageCache/com.you.ui@1.0.0/Ui.prefab",
                format!(
                    "%YAML 1.1\n--- !u!114 &1\nMonoBehaviour:\n  m_Script: {{fileID: 11500000, guid: {}, type: 3}}\n",
                    guid("b")
                ),
            ),
        ] {
            let full = d.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        let (w, seen) = fake_worker(ready(), |_| {
            json!({"result": {"checked": 0, "inAssets": 0, "inCode": 0, "scripts": [], "notInProject": []}})
        })
        .await;
        ctx.worker = Some(w);
        find_unused_scripts(Arc::new(ctx), unused(path, 50))
            .await
            .unwrap();
        let params = seen.lock().unwrap()[0]["params"].clone();
        (params["sources"].clone(), params["attached"].clone())
    }

    #[tokio::test]
    async fn uses_are_searched_in_folders_that_other_tools_skip() {
        let (sources, _) = searched("Assets").await;
        assert_eq!(
            sources,
            json!([
                "Assets/Other.cs",
                "Assets/Player.cs",
                "Assets/Plugins/bin/New.cs",
                "Packages/com.me.core/Core.cs",
                "Packages/com.me.core/View.cs",
            ])
        );
    }

    /// パッケージは、ほかのパッケージのスクリプトを使える。
    #[tokio::test]
    async fn uses_of_a_package_are_searched_in_the_package_cache() {
        let (sources, attached) = searched("Packages").await;
        assert!(
            sources
                .as_array()
                .unwrap()
                .contains(&json!("Library/PackageCache/com.you.ui@1.0.0/Ui.cs")),
            "{sources}"
        );
        assert_eq!(attached, json!(["Packages/com.me.core/View.cs"]));
    }

    /// partial のクラスの、聞かれていないほうのファイルがアセットで使われている。
    #[tokio::test]
    async fn a_script_used_through_a_file_that_was_not_asked_for_is_not_unused() {
        let reply = json!({"result": {
            "checked": 1, "inAssets": 0, "inCode": 0, "notInProject": [],
            "scripts": [{"path": "Assets/Other.cs", "line": 1, "name": "Player",
                         "files": ["Assets/player.cs", "Assets/Other.cs"]}]
        }});
        let (_d, mut ctx) = project_with_a_prefab();
        std::fs::remove_file(_d.path().join("Assets/Binary.asset")).unwrap();
        let (w, _) = fake_worker(ready(), move |_| {
            let mut r = reply.clone();
            r["result"]["scripts"][0]["files"][0] = "Assets/Player.cs".into();
            r
        })
        .await;
        ctx.worker = Some(w);
        let out = find_unused_scripts(Arc::new(ctx), unused("Assets/Other.cs", 50))
            .await
            .unwrap();
        assert_eq!(
            out,
            "[NOTE:SCRIPTS checked=1 in_assets=1 in_code=0 unused=0 check=0]\n"
        );
    }

    #[tokio::test]
    async fn a_script_without_a_meta_file_is_only_a_script_to_check() {
        let (d, mut ctx) = project_with_a_prefab();
        std::fs::remove_file(d.path().join("Assets/Binary.asset")).unwrap();
        std::fs::remove_file(d.path().join("Assets/Other.cs.meta")).unwrap();
        let (w, _) = fake_worker(ready(), |_| {
            json!({"result": {"checked": 1, "inAssets": 0, "inCode": 0, "notInProject": [],
                "scripts": [{"path": "Assets/Other.cs", "line": 1, "name": "Other", "files": ["Assets/Other.cs"]}]}})
        })
        .await;
        ctx.worker = Some(w);
        let out = find_unused_scripts(Arc::new(ctx), unused("Assets", 50))
            .await
            .unwrap();
        assert!(out.contains(" unused=0 check=1]"), "{out}");
        assert!(
            out.contains(
                " | assets were not checked, its .meta file cannot be read: Assets/Other.cs.meta\n"
            ),
            "{out}"
        );
    }

    #[tokio::test]
    async fn scripts_of_packages_whose_assets_are_not_read_are_refused() {
        let (d, ctx) = sample();
        let folder = d.path().join("Library/PackageCache/com.example.y@1.0.0");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Y.cs"), "class Y {}").unwrap();
        let q = unused("Library/PackageCache/com.example.y@1.0.0", 50);
        let e = find_unused_scripts(Arc::new(ctx), q).await.unwrap_err();
        assert!(e.contains("must be under Assets or Packages"), "{e}");
    }

    #[tokio::test]
    async fn unused_scripts_are_never_a_guess() {
        let (_d, ctx) = sample();
        let e = find_unused_scripts(Arc::new(ctx), unused("Assets", 50))
            .await
            .unwrap_err();
        assert!(e.contains("no C# worker"), "{e}");
        let (_d, mut ctx) = sample();
        let (w, _) = fake_worker(ready(), |_| {
            json!({"result": {"checked": 0, "inAssets": 0, "inCode": 0, "scripts": [],
                              "notInProject": ["Assets/Other.cs", "Assets/Player.cs"]}})
        })
        .await;
        ctx.worker = Some(w);
        let e = find_unused_scripts(Arc::new(ctx), unused("Assets", 50))
            .await
            .unwrap_err();
        assert!(e.contains("not in any loaded project"), "{e}");
    }
}

//! 近似で答えない、第2層のツール。答えられないときは、理由を付けてエラーにする。

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::format::{Response, escape, header, row};
use crate::refs::byte_of;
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
}

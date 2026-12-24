//! MCP サーバー（rmcp）。ツールの引数を受け取り、`tools` を呼んで文字列を返す。

use std::sync::Arc;
use std::sync::atomic::Ordering;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;

use crate::edit::{self, EditAction, EditRequest};
use crate::format::header;
use crate::refs;
use crate::roots::Roots;
use crate::search::{self, KindFilter, PatternQuery, SymbolQuery};
use crate::semantic;
use crate::tools::{self, Context, OutlineOptions, VisibilityFilter};
use crate::workspace::Workspace;

#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
pub struct OutlineParams {
    /// File or folder, relative to the project root (e.g. "Assets/Scripts/Player.cs" or "Assets/Scripts").
    pub path: String,
    /// Include fields and enum members (default true).
    pub include_fields: Option<bool>,
    /// "all" (default), "public" or "non_private".
    pub visibility: Option<String>,
    /// Maximum nesting depth to show; 1 = top-level types only (default 3).
    pub max_depth: Option<usize>,
    /// Maximum number of lines (default 200).
    pub limit: Option<usize>,
    /// Read another project instead: its folder, under one given with --allow-root. path and path_glob are then relative to that project.
    pub root: Option<String>,
    /// Read this git commit (hash, branch or tag) instead of the working tree.
    pub rev: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
pub struct BodyParams {
    /// File relative to the project root.
    pub path: String,
    /// Up to 10 anchors from get_outline. A simple name (e.g. "Move") is accepted when it is unique in the file.
    pub anchors: Vec<String>,
    /// Also return the file's using directives and the fields of the containing type (default false).
    pub include_context: Option<bool>,
    /// Read another project instead: its folder, under one given with --allow-root. path and path_glob are then relative to that project.
    pub root: Option<String>,
    /// Read this git commit (hash, branch or tag) instead of the working tree.
    pub rev: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
pub struct SearchSymbolsParams {
    /// Symbol name, case-insensitive. Substring match, or wildcards (* and ?). A dotted query such as "Player.Move" matches qualified names.
    pub query: String,
    /// "all" (default), "type", "method", "property", "field" or "event".
    pub kind: Option<String>,
    /// Glob on the path relative to the project root, e.g. "Assets/Scripts/**" (default: every .cs file).
    pub path_glob: Option<String>,
    /// Maximum number of results (default 50, max 200).
    pub limit: Option<usize>,
    /// Read another project instead: its folder, under one given with --allow-root. path and path_glob are then relative to that project.
    pub root: Option<String>,
    /// Read this git commit (hash, branch or tag) instead of the working tree.
    pub rev: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
pub struct SearchPatternParams {
    /// Regular expression (Rust regex syntax), matched line by line.
    pub pattern: String,
    /// Glob on the path relative to the project root (default "**/*.cs"). Use e.g. "**/*.asmdef" to search other text files.
    pub path_glob: Option<String>,
    /// Case-sensitive match (default false).
    pub case_sensitive: Option<bool>,
    /// Lines of context before and after each match (default 0, max 5).
    pub context_lines: Option<usize>,
    /// Maximum number of matching lines (default 50, max 200).
    pub limit: Option<usize>,
    /// Read another project instead: its folder, under one given with --allow-root. path and path_glob are then relative to that project.
    pub root: Option<String>,
    /// Read this git commit (hash, branch or tag) instead of the working tree.
    pub rev: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct EditParams {
    /// .cs file relative to the project root. Writable: Assets/ in Unity projects, the whole root in .NET projects, and folders given with --allow-write.
    pub path: String,
    /// "replace_body", "replace_member", "insert_after", "insert_before", "delete_member" or "add_usings".
    pub action: String,
    /// Anchor of the target member from get_outline / search_symbols (not needed for add_usings).
    pub anchor: Option<String>,
    /// Optimistic lock: the 6-hex hash at the end of the anchor; may be left out when the anchor ends with #hash.
    /// After an edit, use the hash= (or new_anchor=) it returned.
    /// For add_usings, the file_hash from get_outline (required).
    pub expected_hash: Option<String>,
    /// Code to insert or replace with. For replace_body, the statements without braces (or a full { } block).
    /// For add_usings, namespaces separated by newlines or commas. Not needed for delete_member.
    pub new_code: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FindReferencesParams {
    /// File that contains the symbol, relative to the project root.
    pub path: String,
    /// Anchor of the symbol from get_outline / search_symbols (or a simple name unique in the file).
    pub anchor: Option<String>,
    /// 1-based line, used with column instead of anchor.
    pub line: Option<usize>,
    /// 1-based column (UTF-16 code units), used with line instead of anchor.
    pub column: Option<usize>,
    /// "all" (default), "implementations", "calls" or "writes".
    pub kind: Option<String>,
    /// Maximum number of results (default 50, max 200).
    pub limit: Option<usize>,
    /// How long to wait for the semantic layer to finish loading (default 2500, max 30000).
    /// After that, approximate identifier matches are returned instead.
    pub wait_for_ready_ms: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TypeInfoParams {
    /// .cs file relative to the project root.
    pub path: String,
    /// 1-based line.
    pub line: usize,
    /// 1-based column (UTF-16 code units).
    pub column: usize,
    /// How long to wait for the semantic layer to finish loading (default 2500, max 30000).
    pub wait_for_ready_ms: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DiagnosticsParams {
    /// .cs file or folder, relative to the project root. The root itself is refused.
    pub path: String,
    /// Maximum number of errors (default 50, max 200).
    pub limit: Option<usize>,
    /// How long to wait for the semantic layer to finish loading (default 2500, max 30000).
    pub wait_for_ready_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct UnusedScriptsParams {
    /// .cs file or folder to check, under Assets or Packages (default "Assets"). The whole project is always searched for uses.
    pub path: Option<String>,
    /// Maximum number of scripts (default 50, max 200).
    pub limit: Option<usize>,
    /// How long to wait for the semantic layer to finish loading (default 2500, max 30000).
    pub wait_for_ready_ms: Option<u64>,
}

fn wait_for_ready(ms: Option<u64>) -> std::time::Duration {
    std::time::Duration::from_millis(ms.unwrap_or(2500).min(refs::MAX_WAIT_FOR_READY_MS))
}

/// 第1層のツールの呼び出し。MCP と 1 回だけ実行するコマンドの両方が使う。
#[derive(Debug, PartialEq, Eq)]
pub enum LayerOneCall {
    Outline(OutlineParams),
    Body(BodyParams),
    SearchSymbols(SearchSymbolsParams),
    SearchPattern(SearchPatternParams),
}

impl LayerOneCall {
    fn root(&self) -> Option<&str> {
        match self {
            Self::Outline(p) => p.root.as_deref(),
            Self::Body(p) => p.root.as_deref(),
            Self::SearchSymbols(p) => p.root.as_deref(),
            Self::SearchPattern(p) => p.root.as_deref(),
        }
    }

    fn rev(&self) -> Option<&str> {
        match self {
            Self::Outline(p) => p.rev.as_deref(),
            Self::Body(p) => p.rev.as_deref(),
            Self::SearchSymbols(p) => p.rev.as_deref(),
            Self::SearchPattern(p) => p.rev.as_deref(),
        }
    }

    pub fn run(self, ctx: &Context) -> Result<String, String> {
        let Some(rev) = self.rev() else {
            return self.run_in(ctx);
        };
        let ctx = ctx.at_commit(rev)?;
        let out = self.run_in(&ctx)?;
        let commit = ctx.commit.as_ref().expect("at_commit sets it");
        if let Some(e) = commit.failure() {
            return Err(e);
        }
        let mut fields = vec![("sha", commit.tree.sha.clone())];
        if commit.tree.submodules > 0 {
            fields.push(("submodules_not_read", commit.tree.submodules.to_string()));
        }
        fields.push((
            "note",
            "read from this commit; #if uses the symbols of the current project files, and Library/PackageCache is not included".to_string(),
        ));
        let note = header("NOTE", "COMMIT", &fields);
        Ok(format!("{note}\n{out}"))
    }

    fn run_in(self, ctx: &Context) -> Result<String, String> {
        match self {
            Self::Outline(p) => {
                let opt = OutlineOptions {
                    include_fields: p.include_fields.unwrap_or(true),
                    visibility: VisibilityFilter::parse(p.visibility.as_deref())?,
                    max_depth: p.max_depth.unwrap_or(3),
                    limit: p.limit.unwrap_or(200).max(1),
                };
                tools::get_outline(ctx, &p.path, &opt)
            }
            Self::Body(p) => {
                tools::get_symbol_body(ctx, &p.path, &p.anchors, p.include_context.unwrap_or(false))
            }
            Self::SearchSymbols(p) => {
                let q = SymbolQuery {
                    query: p.query,
                    kind: KindFilter::parse(p.kind.as_deref())?,
                    path_glob: p.path_glob,
                    limit: p.limit.unwrap_or(50),
                };
                search::search_symbols(ctx, &q)
            }
            Self::SearchPattern(p) => {
                let q = PatternQuery {
                    pattern: p.pattern,
                    path_glob: p.path_glob,
                    case_sensitive: p.case_sensitive.unwrap_or(false),
                    context_lines: p.context_lines.unwrap_or(0),
                    limit: p.limit.unwrap_or(50),
                };
                search::search_pattern(ctx, &q)
            }
        }
    }
}

/// 応答の先頭に付ける起動時の注意。`first` は最初の応答か。
/// `entries_every_time` なら、.NET の入口の決め方の見出し行を毎回付ける(`find_references` 用)。
fn notes(ws: &Workspace, first: bool, entries_every_time: bool) -> String {
    let mut head = String::new();
    if first || entries_every_time {
        for h in &ws.entry_headers {
            head.push_str(h);
            head.push('\n');
        }
    }
    if !first {
        return head;
    }
    if let Some(n) = &ws.root_note {
        head.push_str(n);
        head.push('\n');
    }
    for w in &ws.warnings {
        let code = if ws.projects.is_empty() {
            "NO_CSPROJ"
        } else {
            "CSPROJ"
        };
        head.push_str(&header("WARN", code, &[("note", w.clone())]));
        head.push('\n');
    }
    head
}

/// そのプロジェクトの起動時の注意を、最初に成功した応答の先頭に付ける。
fn with_notes(ctx: &Context, body: String, entries_every_time: bool) -> String {
    let first = !ctx.notes_reported.swap(true, Ordering::Relaxed);
    notes(&ctx.workspace(), first, entries_every_time) + &body
}

/// MCP を通さずに 1 回だけ実行する。答えは、MCP の最初の応答と同じ文字列になる。
pub fn run_once(ctx: &Context, call: LayerOneCall) -> Result<String, String> {
    Ok(with_notes(ctx, call.run(ctx)?, false))
}

#[derive(Clone)]
pub struct Server {
    ctx: Arc<Context>,
    roots: Arc<Roots>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl Server {
    pub fn new(ctx: Context, roots: Roots) -> Self {
        let mut tool_router = Self::tool_router();
        if ctx.guard.read_only() {
            // 必ず拒否するツールを見せると、AI が呼んで失敗する往復と、説明を読む分が無駄になる
            tool_router.remove_route("edit_symbol");
        }
        if !ctx.workspace().is_unity {
            tool_router.remove_route("find_unused_scripts");
        }
        if roots.is_empty() {
            // 使えない引数の説明を、AI に毎回読ませない
            for route in tool_router.map.values_mut() {
                let schema = Arc::make_mut(&mut route.attr.input_schema);
                if let Some(p) = schema.get_mut("properties").and_then(|p| p.as_object_mut()) {
                    p.remove("root");
                }
            }
        }
        Self {
            ctx: Arc::new(ctx),
            roots: Arc::new(roots),
            tool_router,
        }
    }

    pub fn context(&self) -> Arc<Context> {
        self.ctx.clone()
    }

    async fn layer_one(&self, call: LayerOneCall) -> Result<String, String> {
        let (main, roots) = (self.ctx.clone(), self.roots.clone());
        tokio::task::spawn_blocking(move || {
            let ctx = match call.root() {
                Some(root) => roots.get(&main, root)?,
                None => main,
            };
            Ok(with_notes(&ctx, call.run(&ctx)?, false))
        })
        .await
        .map_err(|e| e.to_string())?
    }

    #[tool(
        name = "get_outline",
        description = "List types and members (with line ranges, anchors and one-line signatures) of a C# file or of every .cs file under a folder. Library/Temp/obj and similar folders are skipped."
    )]
    async fn get_outline(
        &self,
        Parameters(p): Parameters<OutlineParams>,
    ) -> Result<String, String> {
        self.layer_one(LayerOneCall::Outline(p)).await
    }

    #[tool(
        name = "get_symbol_body",
        description = "Return the source text of up to 10 members or types of one file, selected by anchor from get_outline. A stale anchor (the declaration changed) is reported with the current anchor."
    )]
    async fn get_symbol_body(
        &self,
        Parameters(p): Parameters<BodyParams>,
    ) -> Result<String, String> {
        self.layer_one(LayerOneCall::Body(p)).await
    }

    #[tool(
        name = "search_symbols",
        description = "Find types and members by name across the project. Results are ranked exact > prefix > substring, then Assets/ first in Unity projects, and each line gives path:line, the anchor and the one-line declaration."
    )]
    async fn search_symbols(
        &self,
        Parameters(p): Parameters<SearchSymbolsParams>,
    ) -> Result<String, String> {
        self.layer_one(LayerOneCall::SearchSymbols(p)).await
    }

    #[tool(
        name = "search_pattern",
        description = "Search file contents with a regular expression (like grep). Each matching line gives path:line, the anchor of the member that contains it (or -) and the line text. Use for string literals, comments, or code that is not a declaration."
    )]
    async fn search_pattern(
        &self,
        Parameters(p): Parameters<SearchPatternParams>,
    ) -> Result<String, String> {
        self.layer_one(LayerOneCall::SearchPattern(p)).await
    }

    #[tool(
        name = "edit_symbol",
        description = "Edit one member safely: replace its body or the whole declaration, insert a member before/after it, delete it, or add using directives. Line endings, BOM and indentation follow the file. The edit is refused if expected_hash is stale or if it would add a syntax error, and the file is then left untouched. Success returns hash=<new hash> for the next edit of the same member, or new_anchor= when the name, kind or parameters changed or a member was inserted."
    )]
    async fn edit_symbol(&self, Parameters(p): Parameters<EditParams>) -> Result<String, String> {
        let req = EditRequest {
            path: p.path,
            action: EditAction::parse(&p.action)?,
            anchor: p.anchor,
            expected_hash: p.expected_hash,
            new_code: p.new_code,
        };
        let ctx = self.ctx.clone();
        let path = req.path.clone();
        let out = tokio::task::spawn_blocking(move || edit::edit_symbol(&ctx, &req))
            .await
            .map_err(|e| e.to_string())??;
        // 第2層にも書き換えを知らせる（ファイル監視を待たずに参照検索へ反映する）。
        if let Some(w) = &self.ctx.worker
            && let Ok(abs) = self.ctx.guard.resolve_read(&path)
        {
            let display = self.ctx.guard.display(&abs);
            w.notify("filesChanged", serde_json::json!({ "paths": [display] }));
            self.ctx.refresh_baseline([abs]);
        }
        Ok(with_notes(&self.ctx, out, false))
    }

    #[tool(
        name = "find_references",
        description = "Find references to a symbol across the project with the semantic (Roslyn) layer: definitions, reads, writes, calls and implementations. Use it rather than a text search to find usages: it tells apart overloads and same-named members, and follows interfaces and overrides. Each line gives [KIND] path:line, the anchor of the containing member and the line text. For Unity scripts, [ASSET] lines give the prefabs, scenes and assets that use the class, or that call the method from a UnityEvent or animation event. Unity message methods and serialized fields get a note, since Unity can use them without code references. Code in inactive #if branches cannot be resolved, so lines there that contain the name come last as [INACTIVE]; check them before renaming or changing a signature. While the semantic layer is loading, approximate identifier matches are returned with a [STATUS:LOADING_FALLBACK] header."
    )]
    async fn find_references(
        &self,
        Parameters(p): Parameters<FindReferencesParams>,
    ) -> Result<String, String> {
        let q = refs::RefQuery {
            path: p.path,
            anchor: p.anchor,
            line: p.line,
            column: p.column,
            kind: refs::RefKind::parse(p.kind.as_deref())?,
            limit: p.limit.unwrap_or(50),
            wait_for_ready: wait_for_ready(p.wait_for_ready_ms),
        };
        let out = refs::find_references(self.ctx.clone(), q).await?;
        Ok(with_notes(&self.ctx, out, true))
    }

    #[tool(
        name = "get_type_info",
        description = "Type of the expression at a position (e.g. what var is) with its base types, and what a name or call there resolves to: full name, declaring type (e.g. System.Linq.Enumerable) and source location or assembly. On ?. or ??, the type of the left side. Semantic layer only: an error, never a guess, when it cannot answer."
    )]
    async fn get_type_info(
        &self,
        Parameters(p): Parameters<TypeInfoParams>,
    ) -> Result<String, String> {
        let q = semantic::TypeQuery {
            path: p.path,
            line: p.line,
            column: p.column,
            wait_for_ready: wait_for_ready(p.wait_for_ready_ms),
        };
        let out = semantic::get_type_info(self.ctx.clone(), q).await?;
        Ok(with_notes(&self.ctx, out, true))
    }

    #[tool(
        name = "get_diagnostics",
        description = "Compile errors of a C# file, or of every .cs file under a folder, without building: errors from the compiler, the project's analyzers and source generators (no warnings). Call it after a set of edits; pass a folder to see errors in other files, e.g. callers of a changed method. [NOTE:NO_ERRORS] means the files were checked. Semantic layer only: an error, never a guess, when it cannot answer."
    )]
    async fn get_diagnostics(
        &self,
        Parameters(p): Parameters<DiagnosticsParams>,
    ) -> Result<String, String> {
        let q = semantic::DiagnosticsQuery {
            path: p.path,
            limit: p.limit.unwrap_or(50),
            wait_for_ready: wait_for_ready(p.wait_for_ready_ms),
        };
        let out = semantic::get_diagnostics(self.ctx.clone(), q).await?;
        Ok(with_notes(&self.ctx, out, true))
    }

    #[tool(
        name = "find_unused_scripts",
        description = "Unity scripts (MonoBehaviour and ScriptableObject classes) that no prefab, scene or other asset has and no code refers to. Deletes nothing. [UNUSED]: no use was found. [CHECK]: no use was found, but the script may be used by name or attribute, or assets could not be checked; the line says where to look. Not seen, so check before deleting: reflection over a base class or interface (GetTypes, IsSubclassOf), names inside asset data (visual scripting), and other projects that use this one as a package. Semantic layer only: an error, never a guess, when it cannot answer."
    )]
    async fn find_unused_scripts(
        &self,
        Parameters(p): Parameters<UnusedScriptsParams>,
    ) -> Result<String, String> {
        let q = semantic::UnusedQuery {
            path: p.path.unwrap_or_else(|| "Assets".to_string()),
            limit: p.limit.unwrap_or(50),
            wait_for_ready: wait_for_ready(p.wait_for_ready_ms),
        };
        let out = semantic::find_unused_scripts(self.ctx.clone(), q).await?;
        Ok(with_notes(&self.ctx, out, true))
    }
}

/// AI に渡す使い方の流れ。
fn instructions(read_only: bool, unity: bool) -> String {
    let edit = if read_only {
        ""
    } else {
        ", and edit_symbol to change one member using its anchor and hash"
    };
    let unused = if unity {
        " Use find_unused_scripts to find Unity scripts that no asset and no code uses."
    } else {
        ""
    };
    format!(
        "Fast, token-light C# code navigation for Unity and .NET projects. Use search_symbols to find a type or member by name, search_pattern for text such as string literals and comments, get_outline to list the types and members of a file or folder with their anchors (e.g. M:Game.Player.Move(Vector2)#a1b2c3), then get_symbol_body to read only the members you need{edit}. Use find_references, not a text search, to find callers, writes and implementations of a symbol, get_type_info for the type or resolved symbol at a position, and get_diagnostics for the compile errors of a file or folder.{unused} Output is one entry per line; lines starting with [WARN:...], [NOTE:...] or [STATUS:...] describe problems or caveats."
    )
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {
    // マクロの instructions は固定の文字列しか受け取らないので、自分で組み立てる
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "csharp-agent-tools",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(instructions(
                self.ctx.guard.read_only(),
                self.ctx.workspace().is_unity,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::PathGuard;

    /// 使えないツールの説明を、AI に毎回読ませない。
    #[test]
    fn unity_tools_are_listed_only_for_unity_projects() {
        for unity in [true, false] {
            let d = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(d.path().join("Assets")).unwrap();
            let marker = match unity {
                true => "ProjectSettings/ProjectVersion.txt",
                false => "App/App.csproj",
            };
            std::fs::create_dir_all(d.path().join(marker).parent().unwrap()).unwrap();
            std::fs::write(d.path().join(marker), "<Project />").unwrap();
            let guard = PathGuard::new(d.path(), &[], false).unwrap();
            let workspace = Workspace::load(guard.root(), None);
            let server = Server::new(Context::new(guard, workspace), Roots::default());
            let tools = server.tool_router.list_all();
            let listed = tools.iter().any(|t| t.name == "find_unused_scripts");
            assert_eq!(listed, unity);
            let info = server.get_info();
            let guide = info.instructions.unwrap();
            assert_eq!(guide.contains("find_unused_scripts"), unity, "{guide}");
        }
    }
}

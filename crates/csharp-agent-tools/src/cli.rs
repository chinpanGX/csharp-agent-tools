//! コマンドライン引数（仕様 2.1）。依存を増やさないよう手書きで解析する。

use std::path::PathBuf;

use crate::server::{
    BodyParams, LayerOneCall, OutlineParams, SearchPatternParams, SearchSymbolsParams,
};

pub const USAGE: &str = "\
csharp-agent-tools: MCP server for searching and editing C# code in Unity projects (stdio)

USAGE:
    csharp-agent-tools [OPTIONS]                 Run the MCP server on stdin/stdout
    csharp-agent-tools <COMMAND> ... [OPTIONS]   Run one tool, print its answer and exit

COMMANDS (syntax layer only; --root and --solution also apply):
    outline <PATH>               [--no-fields] [--visibility all|public|non_private]
                                 [--max-depth N] [--limit N]
    symbol-body <FILE> <ANCHOR>...  [--include-context]
    search-symbols <QUERY>       [--kind KIND] [--path-glob GLOB] [--limit N]
    search-pattern <REGEX>       [--path-glob GLOB] [--case-sensitive] [--context-lines N] [--limit N]
    --rev <COMMIT> reads a git commit instead of the working tree.
    Put -- before an argument that starts with -. Exit code: 0 = done (also when nothing matched),
    2 = error.

OPTIONS:
    --root <DIR>          Project root (default: current directory, or the only Unity project up to
                          3 folders below it when the current directory has no solution or .csproj)
    --solution <PATH>     .csproj, .sln, .slnx or .slnf to load (relative to root). Unity projects
                          use it for preprocessor symbols only
    --read-only           Reject every write and do not list edit_symbol
    --allow-write <DIR>   Also allow writes under DIR (repeatable; default writable area is Assets/
                          in Unity projects and the whole root in .NET projects)
    --allow-root <DIR>    Let the syntax tools read other projects under DIR with their root argument
                          (repeatable; read only)
    --no-semantic         Do not start the C# worker (syntax layer only). In .NET projects the
                          worker runs the repository's MSBuild code to load the projects
    --worker <PATH>       C# worker for semantic tools (default: $CSHARP_AGENT_TOOLS_WORKER, then
                          csharp-agent-tools-worker next to this executable)
    -h, --help            Print this help
    -V, --version         Print version
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// 書かれていなければ None（`workspace::choose_root` で決める）。
    pub root: Option<PathBuf>,
    pub solution: Option<PathBuf>,
    pub read_only: bool,
    pub allow_write: Vec<PathBuf>,
    pub allow_root: Vec<PathBuf>,
    pub worker: Option<PathBuf>,
    pub no_semantic: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Once {
    pub root: Option<PathBuf>,
    pub solution: Option<PathBuf>,
    pub call: LayerOneCall,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Run(Options),
    /// 1 回だけ実行して終わる。
    Once(Once),
    Help,
    Version,
}

impl Options {
    /// 書き込みを許可する領域（ルートからの相対）。既定は Unity なら `Assets/`、.NET ならルート全体。
    pub fn write_roots(&self, unity: bool) -> Vec<PathBuf> {
        let mut v = vec![PathBuf::from(if unity { "Assets" } else { "." })];
        v.extend(self.allow_write.iter().cloned());
        v
    }
}

const SUBCOMMANDS: &[&str] = &["outline", "symbol-body", "search-symbols", "search-pattern"];

/// サブコマンドの引数。`name` は `SUBCOMMANDS` のどれか。
fn parse_once(name: &str, args: impl Iterator<Item = String>) -> Result<Command, String> {
    let (mut root, mut solution, mut rev) = (None, None, None);
    let mut positional = Vec::new();
    let (mut no_fields, mut include_context, mut case_sensitive) = (false, false, false);
    let (mut visibility, mut kind, mut path_glob) = (None, None, None);
    let (mut max_depth, mut context_lines, mut limit) = (None, None, None);

    let mut it = args;
    while let Some(arg) = it.next() {
        if arg == "--" {
            positional.extend(it);
            break;
        }
        if arg == "-h" || arg == "--help" {
            return Ok(Command::Help);
        }
        if !arg.starts_with('-') {
            positional.push(arg);
            continue;
        }
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (arg.clone(), None),
        };
        let flag = inline.is_none();
        let mut value = || -> Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{key} needs a value"))
        };
        let number = |v: String| -> Result<usize, String> {
            v.parse()
                .map_err(|_| format!("{key} needs a number (got {v})"))
        };
        match (name, key.as_str()) {
            (_, "--root") => root = Some(PathBuf::from(value()?)),
            (_, "--solution") => solution = Some(PathBuf::from(value()?)),
            (_, "--rev") => rev = Some(value()?),
            ("outline", "--no-fields") if flag => no_fields = true,
            ("outline", "--visibility") => visibility = Some(value()?),
            ("outline", "--max-depth") => max_depth = Some(number(value()?)?),
            ("symbol-body", "--include-context") if flag => include_context = true,
            ("search-symbols", "--kind") => kind = Some(value()?),
            ("search-pattern", "--case-sensitive") if flag => case_sensitive = true,
            ("search-pattern", "--context-lines") => context_lines = Some(number(value()?)?),
            ("search-symbols" | "search-pattern", "--path-glob") => path_glob = Some(value()?),
            ("outline" | "search-symbols" | "search-pattern", "--limit") => {
                limit = Some(number(value()?)?)
            }
            _ => return Err(format!("unknown argument for {name}: {arg}\n\n{USAGE}")),
        }
    }

    let mut positional = positional.into_iter();
    let first = positional
        .next()
        .ok_or_else(|| format!("{name} needs an argument\n\n{USAGE}"))?;
    let rest: Vec<String> = positional.collect();
    if name != "symbol-body"
        && let Some(extra) = rest.first()
    {
        return Err(format!("unexpected argument for {name}: {extra}"));
    }
    let call = match name {
        "outline" => LayerOneCall::Outline(OutlineParams {
            root: None,
            rev: rev.clone(),
            path: first,
            include_fields: Some(!no_fields),
            visibility,
            max_depth,
            limit,
        }),
        "symbol-body" => LayerOneCall::Body(BodyParams {
            root: None,
            rev: rev.clone(),
            path: first,
            anchors: rest,
            include_context: Some(include_context),
        }),
        "search-symbols" => LayerOneCall::SearchSymbols(SearchSymbolsParams {
            root: None,
            rev: rev.clone(),
            query: first,
            kind,
            path_glob,
            limit,
        }),
        _ => LayerOneCall::SearchPattern(SearchPatternParams {
            root: None,
            rev: rev.clone(),
            pattern: first,
            path_glob,
            case_sensitive: Some(case_sensitive),
            context_lines,
            limit,
        }),
    };
    Ok(Command::Once(Once {
        root,
        solution,
        call,
    }))
}

pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Command, String> {
    let mut opts = Options {
        root: None,
        solution: None,
        read_only: false,
        allow_write: Vec::new(),
        allow_root: Vec::new(),
        worker: None,
        no_semantic: false,
    };
    let mut it = args.into_iter().peekable();
    if let Some(name) = it.next_if(|a| SUBCOMMANDS.contains(&a.as_str())) {
        return parse_once(&name, it);
    }
    while let Some(arg) = it.next() {
        // `--key=value` も受け付ける。
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next())
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match key.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "-V" | "--version" => return Ok(Command::Version),
            "--root" => opts.root = Some(PathBuf::from(value("--root")?)),
            "--solution" => opts.solution = Some(PathBuf::from(value("--solution")?)),
            "--allow-write" => opts
                .allow_write
                .push(PathBuf::from(value("--allow-write")?)),
            "--allow-root" => opts.allow_root.push(PathBuf::from(value("--allow-root")?)),
            "--worker" => opts.worker = Some(PathBuf::from(value("--worker")?)),
            "--read-only" if inline.is_none() => opts.read_only = true,
            "--no-semantic" if inline.is_none() => opts.no_semantic = true,
            other => return Err(format!("unknown argument: {other}\n\n{USAGE}")),
        }
    }
    Ok(Command::Run(opts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn defaults() {
        let Command::Run(o) = parse(args(&[])).unwrap() else {
            panic!()
        };
        assert_eq!(o.root, None);
        assert!(!o.read_only);
        assert_eq!(o.write_roots(true), vec![PathBuf::from("Assets")]);
        assert_eq!(o.write_roots(false), vec![PathBuf::from(".")]);
        assert!(!o.no_semantic);
    }

    #[test]
    fn no_semantic_flag() {
        let Command::Run(o) = parse(args(&["--no-semantic"])).unwrap() else {
            panic!()
        };
        assert!(o.no_semantic);
        assert!(parse(args(&["--no-semantic=1"])).is_err());
    }

    #[test]
    fn all_options() {
        let Command::Run(o) = parse(args(&[
            "--root",
            "/p",
            "--solution=Game.sln",
            "--read-only",
            "--allow-write",
            "Packages/com.example",
            "--allow-write=Tools",
            "--worker",
            "/w/csharp-agent-tools-worker",
        ]))
        .unwrap() else {
            panic!()
        };
        assert_eq!(o.root, Some(PathBuf::from("/p")));
        assert_eq!(o.solution, Some(PathBuf::from("Game.sln")));
        assert!(o.read_only);
        assert_eq!(o.write_roots(true).len(), 3);
        assert_eq!(
            o.worker,
            Some(PathBuf::from("/w/csharp-agent-tools-worker"))
        );
    }

    #[test]
    fn worker_is_unset_by_default() {
        let Command::Run(o) = parse(args(&[])).unwrap() else {
            panic!()
        };
        assert_eq!(o.worker, None);
        assert!(parse(args(&["--worker"])).is_err());
    }

    #[test]
    fn errors_and_flags() {
        assert!(parse(args(&["--root"])).is_err());
        assert!(parse(args(&["--bogus"])).is_err());
        assert!(parse(args(&["--read-only=false"])).is_err());
        assert_eq!(parse(args(&["--help"])).unwrap(), Command::Help);
        assert_eq!(parse(args(&["-V"])).unwrap(), Command::Version);
    }
}

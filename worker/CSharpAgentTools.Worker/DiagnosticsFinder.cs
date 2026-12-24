using System.Collections.Concurrent;
using System.Collections.Immutable;
using System.Globalization;
using System.Runtime.CompilerServices;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.Diagnostics;

namespace CSharpAgentTools.Worker;

/// <param name="Line">1 始まり。</param>
/// <param name="Column">1 始まり（UTF-16 のコード単位）。</param>
/// <param name="Projects">エラーが出たプロジェクト。そのファイルが入るすべてのプロジェクトで出たなら null。</param>
public sealed record FileDiagnostic(string Path, int Line, int Column, string Id, string Message, IReadOnlyList<string>? Projects);

/// <summary>csproj に載っていないので、推測したプロジェクトで調べたファイル。</summary>
public sealed record GuessedFile(string Path, string Project);

/// <param name="Total">まとめたあとの、打ち切る前の件数。</param>
/// <param name="NotInProject">どのプロジェクトにも入っていないので、調べていないファイル。</param>
/// <param name="FailedAnalyzers">読み込めないか、例外で止まったアナライザーとソースジェネレーター。</param>
/// <param name="ProjectErrors">対象のプロジェクトのエラーのうち、どの .cs を指定しても返せないもの（場所がない、生成されたコードの中、など）。</param>
/// <param name="InactiveBranches">どのプロジェクトでも無効な <c>#if</c> の分岐の数。</param>
/// <param name="InactiveFiles">その分岐があるファイルの数。</param>
/// <param name="Reloading">.NET で、読み直しの組み立て中なので前の中身で答えたなら true。そうでなければ null。</param>
public sealed record DiagnosticsResult(
    IReadOnlyList<FileDiagnostic> Diagnostics,
    int Total,
    IReadOnlyList<string> NotInProject,
    IReadOnlyList<GuessedFile> Guessed,
    IReadOnlyList<string> FailedAnalyzers,
    IReadOnlyList<string> ProjectErrors,
    int InactiveBranches,
    int InactiveFiles,
    bool? Reloading = null);

/// <summary>コンパイラ、アナライザー、ソースジェネレーターのエラーを集める。</summary>
internal static class DiagnosticsFinder
{
    /// <summary>ソースジェネレーターを動かした結果。</summary>
    /// <param name="Options">動かしたときの追加ファイルと設定。これが変わっても、生成物が同じなら Compilation は変わらない。</param>
    sealed record GeneratorRun(AnalyzerOptions Options, ImmutableArray<Diagnostic> Diagnostics, IReadOnlyList<string> Failed, IReadOnlyDictionary<SyntaxTree, string> Trees);

    /// <summary>読み込めなかった DLL。Roslyn は最初に読み込んだときの 1 回しか知らせないので、覚えておく。</summary>
    static readonly ConditionalWeakTable<AnalyzerReference, ConcurrentDictionary<string, bool>> s_loadFailures = [];

    static readonly ConditionalWeakTable<Compilation, GeneratorRun> s_generatorRuns = [];

    /// <summary>アナライザーの読み込みの失敗を覚え始める。ソースジェネレーターを動かす前に呼ぶ。</summary>
    public static void WatchLoadFailures(AnalyzerReference reference)
    {
        if (reference is not AnalyzerFileReference file || !s_loadFailures.TryAdd(file, []))
        {
            return;
        }
        file.AnalyzerLoadFailed += (_, e) =>
        {
            // アナライザーの依存 DLL も Analyzer に並ぶ。アナライザーが入っていないのは失敗ではない
            if (e.ErrorCode != AnalyzerLoadFailureEventArgs.FailureErrorCode.NoAnalyzers && s_loadFailures.TryGetValue(file, out var names))
            {
                names[e.TypeName ?? Path.GetFileName(file.FullPath)] = true;
            }
        };
    }

    /// <param name="targets">調べるドキュメントと、答えに書くパス。</param>
    public static async Task<DiagnosticsResult> FindAsync(
        string root, Solution solution, IReadOnlyDictionary<DocumentId, string> targets, int limit, bool dotnet, CancellationToken ct)
    {
        var projects = targets.Keys.Select(d => d.ProjectId).Distinct().Select(id => solution.GetProject(id)!).ToList();
        await Precompiler.CompileAsync(solution, projects.Select(p => p.Id), ct);

        var found = new ConcurrentBag<(FileDiagnostic Diagnostic, int End, string Project)>();
        var projectErrors = new ConcurrentDictionary<string, bool>();
        var failed = new ConcurrentDictionary<string, bool>();
        await Parallel.ForEachAsync(projects, ct, async (project, token) =>
        {
            var compilation = await project.GetCompilationAsync(token)
                ?? throw new RpcException(RpcException.RequestFailed, $"{project.Name} cannot be compiled");
            var generators = await RunGeneratorsAsync(project, compilation, token);
            var diagnostics = await AnalyzeAsync(project, compilation, failed, token);
            foreach (var name in generators.Failed.Concat(project.AnalyzerReferences.SelectMany(LoadFailures)))
            {
                failed[name] = true;
            }
            foreach (var (d, source) in diagnostics.Select(d => (d, "")).Concat(generators.Diagnostics.Select(d => (d, " (from a source generator)"))))
            {
                if (d.Severity != DiagnosticSeverity.Error || d.IsSuppressed)
                {
                    continue;
                }
                var message = d.GetMessage(CultureInfo.InvariantCulture);
                if (Elsewhere(root, dotnet, solution, d.Location, generators.Trees) is { } place)
                {
                    projectErrors[$"{d.Id}{source}: {message}{place}"] = true;
                }
                else if (solution.GetDocumentId(d.Location.SourceTree) is { } id && targets.TryGetValue(id, out var path))
                {
                    var start = d.Location.GetLineSpan().StartLinePosition;
                    found.Add((new FileDiagnostic(path, start.Line + 1, start.Character + 1, d.Id, message, null), d.Location.SourceSpan.End, project.Name));
                }
            }
        });

        var owners = targets
            .GroupBy(t => t.Value, StringComparer.Ordinal)
            .ToDictionary(g => g.Key, g => g.Select(t => t.Key.ProjectId).Distinct().Count(), StringComparer.Ordinal);
        var all = found
            .GroupBy(f => (f.Diagnostic, f.End))
            .Select(g => (g.Key.Diagnostic, g.Key.End, Projects: g.Select(f => f.Project).Distinct().Order(StringComparer.Ordinal).ToList()))
            .OrderBy(g => g.Diagnostic.Path, StringComparer.Ordinal)
            .ThenBy(g => g.Diagnostic.Line)
            .ThenBy(g => g.Diagnostic.Column)
            .ThenBy(g => g.Diagnostic.Id, StringComparer.Ordinal)
            .ThenBy(g => g.Diagnostic.Message, StringComparer.Ordinal)
            .ThenBy(g => g.End)
            .ToList();
        var inactive = await InactiveBranchesAsync(solution, targets, ct);
        return new DiagnosticsResult(
            [.. all.Take(limit).Select(g => g.Projects.Count == owners[g.Diagnostic.Path] ? g.Diagnostic : g.Diagnostic with { Projects = g.Projects })],
            all.Count,
            [],
            [],
            [.. failed.Keys.Order(StringComparer.Ordinal)],
            [.. projectErrors.Keys.Order(StringComparer.Ordinal)],
            inactive.Sum(),
            inactive.Count);
    }

    /// <summary>
    /// コンパイラとアナライザーの診断。対象のファイルだけで動かすと、コンパイルの最後に報告するアナライザーのエラーが欠けるので、
    /// プロジェクトの全体で動かす。
    /// </summary>
    static async Task<ImmutableArray<Diagnostic>> AnalyzeAsync(
        Project project, Compilation compilation, ConcurrentDictionary<string, bool> failed, CancellationToken ct)
    {
        var analyzers = project.AnalyzerReferences.SelectMany(r => r.GetAnalyzers(project.Language)).ToImmutableArray();
        if (analyzers.IsEmpty)
        {
            return compilation.GetDiagnostics(ct);
        }
        var options = new CompilationWithAnalyzersOptions(
            project.AnalyzerOptions,
            onAnalyzerException: (e, analyzer, _) =>
            {
                if (failed.TryAdd(analyzer.GetType().Name, true))
                {
                    Console.Error.WriteLine($"csharp-agent-tools-worker: analyzer {analyzer.GetType().FullName} failed: {e}");
                }
            },
            concurrentAnalysis: true,
            logAnalyzerExecutionTime: false,
            reportSuppressedDiagnostics: false);
        return await compilation.WithAnalyzers(analyzers, options).GetAllDiagnosticsAsync(ct);
    }

    /// <summary>
    /// ソースジェネレーターのエラーと例外。Workspace はジェネレーターを動かすが、その診断を公開していないので、もう一度動かす。
    /// 結果は、コンパイルか追加ファイルか設定が変わるまで使い回す。
    /// </summary>
    static async Task<GeneratorRun> RunGeneratorsAsync(Project project, Compilation compilation, CancellationToken ct)
    {
        var options = project.AnalyzerOptions;
        if (s_generatorRuns.TryGetValue(compilation, out var known) && ReferenceEquals(known.Options, options))
        {
            return known;
        }
        var trees = new Dictionary<SyntaxTree, string>();
        foreach (var document in await project.GetSourceGeneratedDocumentsAsync(ct))
        {
            if (await document.GetSyntaxTreeAsync(ct) is { } tree)
            {
                trees[tree] = document.HintName;
            }
        }
        var generators = project.AnalyzerReferences.SelectMany(r => r.GetGenerators(project.Language)).ToList();
        var run = new GeneratorRun(options, [], [], trees);
        if (generators.Count > 0)
        {
            var driver = CSharpGeneratorDriver.Create(
                generators,
                options.AdditionalFiles,
                (CSharpParseOptions?)project.ParseOptions,
                options.AnalyzerConfigOptionsProvider);
            var result = driver
                .RunGeneratorsAndUpdateCompilation(compilation.RemoveSyntaxTrees(trees.Keys), out _, out var diagnostics, ct)
                .GetRunResult();
            foreach (var r in result.Results.Where(r => r.Exception is not null))
            {
                Console.Error.WriteLine($"csharp-agent-tools-worker: generator {r.Generator.GetGeneratorType().FullName} failed: {r.Exception}");
            }
            run = new GeneratorRun(
                options,
                diagnostics,
                [.. result.Results.Where(r => r.Exception is not null).Select(r => r.Generator.GetGeneratorType().Name)],
                trees);
        }
        s_generatorRuns.AddOrUpdate(compilation, run);
        return run;
    }

    static IEnumerable<string> LoadFailures(AnalyzerReference reference) => reference switch
    {
        UnresolvedAnalyzerReference => [Path.GetFileName(reference.FullPath ?? reference.Display ?? "(unknown)")],
        _ => s_loadFailures.TryGetValue(reference, out var names) ? names.Keys : [],
    };

    /// <summary>
    /// どの .cs を指定しても返せない場所なら、その説明(場所がなければ空)。指定すれば返せる場所なら null。
    /// </summary>
    static string? Elsewhere(string root, bool dotnet, Solution solution, Location location, IReadOnlyDictionary<SyntaxTree, string> generated)
    {
        if (location.SourceTree is { } tree)
        {
            if (generated.TryGetValue(tree, out var hint))
            {
                return $" (in {hint})";
            }
            // .NET の obj/ の中のソース(GlobalUsings.g.cs など)は、フォルダを指定しても見ない
            return solution.GetDocumentId(tree) is null || (dotnet && DotnetLayout.IsExcludedUnder(root, tree.FilePath))
                ? $" (in {WorkspaceHost.RelativePath(root, tree.FilePath) ?? tree.FilePath})"
                : null;
        }
        var path = location.GetLineSpan().Path;
        return string.IsNullOrEmpty(path) ? "" : $" (in {WorkspaceHost.RelativePath(root, path) ?? path})";
    }

    /// <summary>ファイルごとの、どのプロジェクトでも無効な <c>#if</c> の分岐の数(0 のファイルは入れない)。</summary>
    static async Task<List<int>> InactiveBranchesAsync(Solution solution, IReadOnlyDictionary<DocumentId, string> targets, CancellationToken ct)
    {
        var counts = new List<int>();
        foreach (var file in targets.GroupBy(t => t.Value, StringComparer.Ordinal))
        {
            var (taken, skipped) = (new HashSet<int>(), new HashSet<int>());
            foreach (var (id, _) in file)
            {
                if (await solution.GetDocument(id)!.GetSyntaxRootAsync(ct) is not CompilationUnitSyntax { ContainsDirectives: true } unit)
                {
                    continue;
                }
                for (var d = unit.GetFirstDirective(); d is not null; d = d.GetNextDirective())
                {
                    if (d is BranchingDirectiveTriviaSyntax branch)
                    {
                        (branch.BranchTaken ? taken : skipped).Add(branch.SpanStart);
                    }
                }
            }
            skipped.ExceptWith(taken);
            if (skipped.Count > 0)
            {
                counts.Add(skipped.Count);
            }
        }
        return counts;
    }
}

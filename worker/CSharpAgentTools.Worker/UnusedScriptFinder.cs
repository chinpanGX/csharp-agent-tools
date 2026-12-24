using System.Collections.Concurrent;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.Text;

namespace CSharpAgentTools.Worker;

/// <param name="Path">宣言のファイル。聞かれたファイルのうちの 1 つ。</param>
/// <param name="Line">クラスの名前の行(1 始まり)。</param>
/// <param name="Files">アセットの中の GUID が、このクラスを指すファイル。聞かれていないファイルも入る。</param>
/// <param name="Reason">使われているかもしれないときの手がかり。string、inactive、unresolved、not_in_project、attribute のどれか。なければ null。</param>
/// <param name="At">手がかりの場所(<c>ファイル:行</c>)。attribute では属性の名前。</param>
public sealed record UnusedScript(
    string Path, int Line, string Name, IReadOnlyList<string> Files, string? Reason = null, string? At = null);

/// <param name="Files">調べるファイル(ルートからの相対)。</param>
/// <param name="Attached">そのうち、アセットが GUID で使っているもの。</param>
/// <param name="Sources">使っている場所を探す、プロジェクト全体の .cs。</param>
/// <param name="ScriptNames">アセットが名前で使っているクラス(<c>Game.Outer+Inner</c>)。</param>
public sealed record UnusedScriptsQuery(
    IReadOnlyList<string> Files, IReadOnlyCollection<string> Attached, IReadOnlyList<string> Sources, IReadOnlyCollection<string> ScriptNames);

/// <param name="Checked">調べたスクリプトの数。</param>
/// <param name="InAssets">アセットが使っているスクリプトの数。</param>
/// <param name="InCode">アセットは使っていないが、コードが使っているスクリプトの数。</param>
public sealed record UnusedScriptsResult(
    int Checked, int InAssets, int InCode, IReadOnlyList<UnusedScript> Scripts, IReadOnlyList<string> NotInProject);

/// <summary>
/// アセットからもコードからも使われていない Unity のスクリプトを探す。クラスごとに参照を検索すると、クラスの数だけ
/// 全ファイルを調べることになるので、全クラスの名前で 1 回だけ調べる。
/// </summary>
internal static class UnusedScriptFinder
{
    sealed class Script(INamedTypeSymbol type, string path, int line, IReadOnlyList<string> files)
    {
        public INamedTypeSymbol Type => type;
        public string Path => path;
        public int Line => line;
        public IReadOnlyList<string> Files => files;
        public (string?, string?) Key { get; } = KeyOf(type);
        public volatile bool Used;
        public ConcurrentBag<(string Reason, string Path, int Line)> Hints { get; } = [];

        readonly List<(string Path, TextSpan Span)> _declarations =
            [.. type.DeclaringSyntaxReferences.Select(r => (r.SyntaxTree.FilePath, r.Span))];

        /// <summary>自分の宣言の中か。シングルトンの変数など、自分だけが使っていても、使われているとはみなさない。</summary>
        public bool Declares(string file, int position) => _declarations.Any(d => d.Path == file && d.Span.Contains(position));
    }

    public static async Task<UnusedScriptsResult> FindAsync(string root, Solution solution, UnusedScriptsQuery query, CancellationToken ct)
    {
        var documents = new List<(string Path, Document Document)>();
        var notInProject = new List<string>();
        foreach (var path in query.Files.Distinct(StringComparer.Ordinal))
        {
            var ids = WorkspaceHost.DocumentIds(solution, WorkspaceHost.FullPath(root, path));
            if (ids.Count == 0)
            {
                notInProject.Add(path);
            }
            else
            {
                documents.Add((path, solution.GetDocument(ids[0])!));
            }
        }
        var projects = documents.Select(d => d.Document.Project).DistinctBy(p => p.Id).ToList();
        await Precompiler.CompileAsync(solution, projects.Select(p => p.Id), ct);

        var scripts = await ScriptsAsync(root, solution, documents, ct);
        var attached = query.Attached.ToHashSet(StringComparer.OrdinalIgnoreCase);
        var named = query.ScriptNames.ToHashSet(StringComparer.Ordinal);
        var inAssets = scripts.RemoveAll(s => s.Files.Any(attached.Contains) || named.Contains(UnityScripts.MetadataName(s.Type)));
        foreach (var s in scripts)
        {
            s.Used = RunsByAttribute(s.Type);
        }
        var searched = solution.Projects.SelectMany(p => p.Documents).ToList();
        foreach (var project in projects)
        {
            // 属性の付いたクラスを登録するコードなどを、ジェネレーターが作ることがある。ほかのプロジェクトの分は、
            // すべてのプロジェクトのコンパイルが要るので調べない(ほかのプロジェクトのクラスを使うことは少ない)
            searched.AddRange(await project.GetSourceGeneratedDocumentsAsync(ct));
        }
        await SearchAsync(root, solution, scripts, searched, ct);
        await SearchOutsideProjectsAsync(root, solution, scripts, query.Sources, ct);

        var unused = scripts.Where(s => !s.Used)
            .OrderBy(s => s.Path, StringComparer.OrdinalIgnoreCase)
            .ThenBy(s => s.Path, StringComparer.Ordinal)
            .ThenBy(s => s.Line)
            .Select(ToResult)
            .ToList();
        return new UnusedScriptsResult(scripts.Count + inAssets, inAssets, scripts.Count - unused.Count, unused, notInProject);
    }

    /// <summary>
    /// 同じクラスかを比べるためのキー。ほかのプロジェクトをコンパイル済みの DLL で参照するプロジェクトもあるので、
    /// ソースの型と DLL の型を、<see cref="ReferenceFinder.Key"/> のようには区別しない。
    /// </summary>
    static (string? Assembly, string? Id) KeyOf(ISymbol symbol) =>
        (symbol.ContainingAssembly?.Name, symbol.OriginalDefinition.GetDocumentationCommentId());

    static async Task<List<Script>> ScriptsAsync(
        string root, Solution solution, List<(string Path, Document Document)> documents, CancellationToken ct)
    {
        var declared = new ConcurrentBag<(INamedTypeSymbol Type, string Path, int Line)>();
        await Parallel.ForEachAsync(documents, ct, async (d, token) =>
        {
            var tree = (await d.Document.GetSyntaxRootAsync(token))!;
            // 基底クラスは、partial の別の宣言に書いてあることがある
            foreach (var c in UnityScripts.Classes(tree).Where(c => c.BaseList is not null || c.Modifiers.Any(SyntaxKind.PartialKeyword)))
            {
                var model = await d.Document.GetSemanticModelAsync(token);
                if (model!.GetDeclaredSymbol(c, token) is { } type && UnityScripts.IsScript(type) && !IsForEditor(type))
                {
                    declared.Add((type, d.Path, c.Identifier.GetLocation().GetLineSpan().StartLinePosition.Line + 1));
                }
            }
        });
        var scripts = new List<Script>();
        foreach (var group in declared.GroupBy(d => KeyOf(d.Type)))
        {
            var (type, path, line) = group
                .OrderBy(d => !UnityScripts.HasNameOf(d.Path, d.Type))
                .ThenBy(d => d.Path, StringComparer.Ordinal)
                .ThenBy(d => d.Line)
                .First();
            scripts.Add(new Script(type, path, line, await UnityScripts.FilesAsync(root, solution, type, ct)));
        }
        return scripts;
    }

    /// <summary>EditorWindow などの派生クラスか。エディターが型や属性で見つけるので、使われていないかは決められない。</summary>
    static bool IsForEditor(INamedTypeSymbol type)
    {
        for (var t = type.BaseType; t is not null; t = t.BaseType)
        {
            if (IsIn(t, "UnityEditor"))
            {
                return true;
            }
        }
        return false;
    }

    static bool IsIn(INamedTypeSymbol? type, string outer) =>
        type?.ContainingNamespace?.ToDisplayString() is { } name && (name == outer || name.StartsWith(outer + ".", StringComparison.Ordinal));

    /// <summary>Unity が属性で見つけて実行するクラスか(起動時に呼ぶメソッド、メニューのメソッドなど)。</summary>
    static bool RunsByAttribute(INamedTypeSymbol type) =>
        type.GetAttributes().Any(a => IsIn(a.AttributeClass, "UnityEditor"))
        || type.GetMembers().OfType<IMethodSymbol>().SelectMany(m => m.GetAttributes()).Any(a =>
            IsIn(a.AttributeClass, "UnityEditor") || a.AttributeClass?.ToDisplayString() == "UnityEngine.RuntimeInitializeOnLoadMethodAttribute");

    static bool IsUnfamiliar(AttributeData a) =>
        !IsIn(a.AttributeClass, "System") && !IsIn(a.AttributeClass, "UnityEngine") && !IsIn(a.AttributeClass, "UnityEditor");

    static bool IsPreserve(AttributeData a) => a.AttributeClass?.Name == "PreserveAttribute";

    static UnusedScript ToResult(Script s)
    {
        var name = s.Type.ToDisplayString();
        // 属性を手がかりにクラスや static のメンバーを探して使う仕組みがある。Preserve は、リフレクションで使うという印
        var attribute = s.Type.GetAttributes().Where(a => IsUnfamiliar(a) || IsPreserve(a))
            .Concat(s.Type.GetMembers().SelectMany(m => m.GetAttributes().Where(a => IsPreserve(a) || (m.IsStatic && IsUnfamiliar(a)))))
            .FirstOrDefault()?.AttributeClass;
        if (attribute is not null)
        {
            return new UnusedScript(s.Path, s.Line, name, s.Files, "attribute", attribute.ToDisplayString());
        }
        if (s.Hints.IsEmpty)
        {
            return new UnusedScript(s.Path, s.Line, name, s.Files);
        }
        var hint = s.Hints.OrderBy(h => h.Path, StringComparer.Ordinal).ThenBy(h => h.Line).ThenBy(h => h.Reason, StringComparer.Ordinal).First();
        return new UnusedScript(s.Path, s.Line, name, s.Files, hint.Reason, $"{hint.Path}:{hint.Line}");
    }

    static async Task SearchAsync(string root, Solution solution, List<Script> scripts, List<Document> documents, CancellationToken ct)
    {
        var byName = scripts.Where(s => !s.Used).GroupBy(s => s.Type.Name).ToDictionary(g => g.Key, g => g.ToList(), StringComparer.Ordinal);
        var lookup = byName.GetAlternateLookup<ReadOnlySpan<char>>();

        // 先に構文だけで名前を探し、名前があるファイルのプロジェクトだけをコンパイルする
        var found = new ConcurrentBag<(Document Document, List<(SimpleNameSyntax Name, List<Script> Scripts)> Names)>();
        await Parallel.ForEachAsync(documents, ct, async (document, token) =>
        {
            var source = await document.GetTextAsync(token);
            var text = source.ToString();
            var path = document.FilePath ?? document.Name;
            if (!HasAny(text, lookup))
            {
                return;
            }
            void Hint(string words, int start, Func<int, int> line, string reason)
            {
                foreach (var word in Words(words))
                {
                    var at = word.Start.Value;
                    foreach (var s in byName.GetValueOrDefault(words[word]) ?? [])
                    {
                        if (!s.Declares(path, start + at))
                        {
                            s.Hints.Add((reason, WorkspaceHost.RelativePath(root, path) ?? document.Name, line(at)));
                        }
                    }
                }
            }
            var names = new List<(SimpleNameSyntax, List<Script>)>();
            var tree = (await document.GetSyntaxRootAsync(token))!;
            foreach (var t in tree.DescendantTokens())
            {
                switch (t.Kind())
                {
                    case SyntaxKind.IdentifierToken when t.Parent is SimpleNameSyntax name && byName.TryGetValue(t.ValueText, out var named):
                        if (named.Where(s => !s.Declares(path, t.SpanStart)).ToList() is { Count: > 0 } outside)
                        {
                            names.Add((name, outside));
                        }
                        break;
                    case SyntaxKind.StringLiteralToken or SyntaxKind.InterpolatedStringTextToken
                        or SyntaxKind.SingleLineRawStringLiteralToken or SyntaxKind.MultiLineRawStringLiteralToken:
                        Hint(t.ValueText, t.SpanStart, _ => source.Lines.GetLineFromPosition(t.SpanStart).LineNumber + 1, "string");
                        break;
                }
            }
            foreach (var trivia in tree.DescendantTrivia(n => n.ContainsDirectives).Where(t => t.IsKind(SyntaxKind.DisabledTextTrivia)))
            {
                Hint(trivia.ToString(), trivia.SpanStart, at => source.Lines.GetLineFromPosition(trivia.SpanStart + at).LineNumber + 1, "inactive");
            }
            if (names.Count > 0)
            {
                found.Add((document, names));
            }
        });

        await Precompiler.CompileAsync(solution, found.Select(f => f.Document.Project.Id).Distinct(), ct);
        await Parallel.ForEachAsync(found, ct, async (f, token) =>
        {
            foreach (var (name, named) in f.Names)
            {
                if (named.All(s => s.Used))
                {
                    continue;
                }
                var info = (await f.Document.GetSemanticModelAsync(token))!.GetSymbolInfo(name, token);
                // 引数の型が合わないときなどは Symbol がなく、候補だけがある
                var symbols = info.Symbol is { } symbol ? [symbol] : info.CandidateSymbols;
                var keys = symbols.Select(s => KeyOf(s is IMethodSymbol { MethodKind: MethodKind.Constructor } ? s.ContainingType : s)).ToHashSet();
                foreach (var s in named)
                {
                    if (keys.Contains(s.Key))
                    {
                        s.Used = true;
                    }
                    else if (keys.Count == 0)
                    {
                        // 参照が足りないプロジェクトなど。使われていないとは言えない
                        var path = f.Document.FilePath ?? f.Document.Name;
                        s.Hints.Add(("unresolved", WorkspaceHost.RelativePath(root, path) ?? f.Document.Name, name.GetLocation().GetLineSpan().StartLinePosition.Line + 1));
                    }
                }
            }
        });
    }

    /// <summary>
    /// 読み込んだどのプロジェクトにもない .cs の中で、名前を探す。csproj が古いときや、Unity が csproj を作らないアセンブリのファイルで、
    /// 型は決められない。
    /// </summary>
    static async Task SearchOutsideProjectsAsync(string root, Solution solution, List<Script> scripts, IReadOnlyList<string> sources, CancellationToken ct)
    {
        var byName = scripts.Where(s => !s.Used).ToLookup(s => s.Type.Name, StringComparer.Ordinal);
        var outside = sources.Where(p => WorkspaceHost.DocumentIds(solution, WorkspaceHost.FullPath(root, p)).Count == 0);
        await Parallel.ForEachAsync(outside, ct, (path, _) =>
        {
            SourceText source;
            try
            {
                source = WorkspaceHost.ReadText(WorkspaceHost.FullPath(root, path));
            }
            catch (Exception e) when (e is FileNotFoundException or DirectoryNotFoundException)
            {
                return ValueTask.CompletedTask; // 一覧を作ったあとに消えた
            }
            catch (Exception e) when (e is IOException or UnauthorizedAccessException)
            {
                throw new RpcException(RpcException.RequestFailed, $"cannot read a file: {e.Message}");
            }
            var text = source.ToString();
            foreach (var word in Words(text))
            {
                foreach (var s in byName[text[word]])
                {
                    s.Hints.Add(("not_in_project", path, source.Lines.GetLineFromPosition(word.Start.Value).LineNumber + 1));
                }
            }
            return ValueTask.CompletedTask;
        });
    }

    /// <summary>全ファイルの全単語で呼ぶので、単語ごとの文字列は作らない。</summary>
    static bool HasAny(string text, Dictionary<string, List<Script>>.AlternateLookup<ReadOnlySpan<char>> names)
    {
        foreach (var word in Words(text))
        {
            if (names.ContainsKey(text.AsSpan(word)))
            {
                return true;
            }
        }
        return false;
    }

    static IEnumerable<Range> Words(string text)
    {
        for (var i = 0; i < text.Length; i++)
        {
            var start = i;
            while (i < text.Length && SyntaxFacts.IsIdentifierPartCharacter(text[i]))
            {
                i++;
            }
            if (i > start)
            {
                yield return start..i;
            }
        }
    }
}

using System.Collections.Concurrent;
using System.Text.RegularExpressions;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;

namespace CSharpAgentTools.Worker;

/// <summary>
/// 無効な <c>#if</c> の中で、シンボルと同じ名前がある行を探す。Roslyn は無効な分岐を解析しないので、
/// そこにある参照は <see cref="ReferenceFinder"/> では見つからない。型は分からないので、名前だけで比べる。
/// </summary>
internal static partial class InactiveFinder
{
    [GeneratedRegex(@"#\s*if\b", RegexOptions.CultureInvariant)]
    private static partial Regex IfDirective();

    /// <param name="symbols">参照を探したシンボル(オーバーライド元や、実装しているインターフェースのメンバーを含む)。</param>
    /// <param name="files">参照が見つかったファイル(ルートからの相対)。</param>
    /// <returns>どのプロジェクトでも無効な行。名前で探せないシンボルなら null。</returns>
    public static async Task<IReadOnlyList<InactiveLine>?> FindAsync(
        string root, Solution solution, bool dotnet, IReadOnlyCollection<ISymbol> symbols, IEnumerable<string> files, CancellationToken ct)
    {
        var names = symbols.SelectMany(NamesOf).ToHashSet(StringComparer.Ordinal);
        if (names.Count == 0)
        {
            return null;
        }
        // ローカル変数や引数は、宣言と参照があるファイルだけを見る。i のような名前が、ほかのファイルの無関係な行に当たるため
        var documents = symbols.All(IsLocal)
            ? files.Select(f => WorkspaceHost.FullPath(root, f))
                .Concat(symbols.SelectMany(s => s.Locations).Select(l => l.SourceTree?.FilePath).OfType<string>())
                .Distinct(StringComparer.OrdinalIgnoreCase)
                .SelectMany(path => solution.GetDocumentIdsWithFilePath(path)).Select(solution.GetDocument).OfType<Document>()
            : symbols.SelectMany(s => ProjectsThatCanUse(s, solution)).Distinct().SelectMany(p => p.Documents);

        var found = new ConcurrentDictionary<InactiveLine, bool>();
        await Parallel.ForEachAsync(documents, ct, async (document, token) =>
        {
            if (document.FilePath is not { } path
                || await DisabledLinesAsync(document, names, token) is not { Count: > 0 } lines
                || WorkspaceHost.RelativePath(root, path) is not { } relative
                || (dotnet && ReferenceFinder.IsUnderObj(relative)))
            {
                return;
            }
            // 同じファイルが、ターゲットごとのプロジェクトに入ることがある。1 つでも有効なら、参照として探してある
            foreach (var id in solution.GetDocumentIdsWithFilePath(path).Where(id => id != document.Id))
            {
                if (solution.GetDocument(id) is { } other)
                {
                    lines.IntersectWith(await DisabledLinesAsync(other, names, token));
                }
            }
            foreach (var line in lines)
            {
                found.TryAdd(new InactiveLine(relative, line), true);
            }
        });
        return [.. found.Keys.OrderBy(l => l.Path, StringComparer.Ordinal).ThenBy(l => l.Line)];
    }

    static bool IsLocal(ISymbol symbol) =>
        symbol is ILocalSymbol or IParameterSymbol or IRangeVariableSymbol or ILabelSymbol or ITypeParameterSymbol
            or IMethodSymbol { MethodKind: MethodKind.LocalFunction };

    static IEnumerable<string> NamesOf(ISymbol symbol)
    {
        var named = symbol switch
        {
            IMethodSymbol { MethodKind: MethodKind.Constructor or MethodKind.StaticConstructor or MethodKind.Destructor } m => m.ContainingType,
            IMethodSymbol { AssociatedSymbol: { } property } => property,
            _ => symbol,
        };
        if (named is IPropertySymbol { IsIndexer: true }
            or IMethodSymbol { MethodKind: MethodKind.UserDefinedOperator or MethodKind.BuiltinOperator or MethodKind.Conversion })
        {
            yield break;
        }
        // 明示的な実装の名前は「System.IDisposable.Dispose」の形
        var name = named.Name[(named.Name.LastIndexOf('.') + 1)..];
        if (name.Length == 0)
        {
            yield break;
        }
        yield return name;
        const string Suffix = "Attribute";
        if (named is INamedTypeSymbol && name.Length > Suffix.Length && name.EndsWith(Suffix, StringComparison.Ordinal))
        {
            yield return name[..^Suffix.Length];
        }
    }

    /// <summary>シンボルを定義するプロジェクトと、推移的にそれに依存するプロジェクト。private なら定義するプロジェクトだけ、DLL のシンボルならすべて。</summary>
    static IEnumerable<Project> ProjectsThatCanUse(ISymbol symbol, Solution solution)
    {
        // 宣言のファイルを含む、すべてのプロジェクト。symbol は 1 つのターゲットのものなので、そのプロジェクトだけでは、
        // ほかのターゲットを参照するプロジェクトが漏れる
        var defining = symbol.Locations.Where(l => l.IsInSource)
            .SelectMany(l => solution.GetDocumentIdsWithFilePath(l.SourceTree!.FilePath))
            .Select(id => solution.GetProject(id.ProjectId)!)
            .Distinct().ToList();
        if (defining.Count == 0)
        {
            return solution.Projects;
        }
        for (var s = symbol; s is not null; s = s.ContainingType)
        {
            if (s.DeclaredAccessibility == Accessibility.Private)
            {
                return defining;
            }
        }
        var graph = solution.GetProjectDependencyGraph();
        return defining.Concat(defining
            .SelectMany(p => graph.GetProjectsThatTransitivelyDependOnThisProject(p.Id))
            .Select(id => solution.GetProject(id)!));
    }

    /// <summary><paramref name="document"/> の無効な分岐で、<paramref name="names"/> のどれかを単語として含む行(1 始まり)。</summary>
    static async Task<HashSet<int>> DisabledLinesAsync(Document document, HashSet<string> names, CancellationToken ct)
    {
        var lines = new HashSet<int>();
        var source = await document.GetTextAsync(ct);
        var text = source.ToString();
        // 構文木を作るのは、名前と #if の両方があるファイルだけ
        if (!names.Any(n => text.Contains(n, StringComparison.Ordinal)) || !IfDirective().IsMatch(text) || await document.GetSyntaxRootAsync(ct) is not { ContainsDirectives: true } root)
        {
            return lines;
        }
        foreach (var trivia in root.DescendantTrivia(n => n.ContainsDirectives).Where(t => t.IsKind(SyntaxKind.DisabledTextTrivia)))
        {
            foreach (var name in names)
            {
                for (var at = trivia.SpanStart; (at = text.IndexOf(name, at, trivia.Span.End - at, StringComparison.Ordinal)) >= 0; at += name.Length)
                {
                    var end = at + name.Length;
                    if ((at == 0 || !SyntaxFacts.IsIdentifierPartCharacter(text[at - 1]))
                        && (end == text.Length || !SyntaxFacts.IsIdentifierPartCharacter(text[end])))
                    {
                        lines.Add(source.Lines.GetLineFromPosition(at).LineNumber + 1);
                    }
                }
            }
        }
        return lines;
    }
}

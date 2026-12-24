using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.CSharp.Syntax;
using Microsoft.CodeAnalysis.FindSymbols;

namespace CSharpAgentTools.Worker;

/// <param name="Name">Unity がイベントの相手を書く形の名前(<c>Game.Outer+Inner</c>)。</param>
/// <param name="Files">アセットの中の GUID が、このクラスを指すファイル。GUID で指せないクラスでは空。</param>
public sealed record ScriptType(string Name, IReadOnlyList<string> Files);

/// <summary>Unity のアセットの中で探すもの。アセットは Rust が読む。</summary>
/// <param name="Method">イベントから呼ばれるメソッドの名前。クラスを探すときは null。</param>
public sealed record AssetSearch(IReadOnlyList<ScriptType> Types, string? Method);

/// <summary>Unity のスクリプト(アセットから使えるクラス)。</summary>
internal static class UnityScripts
{
    public static bool IsScript(INamedTypeSymbol type) =>
        type.TypeKind == TypeKind.Class
        && (ReferenceFinder.DerivesFrom(type, "UnityEngine.MonoBehaviour") || ReferenceFinder.DerivesFrom(type, "UnityEngine.ScriptableObject"));

    /// <summary>
    /// アセットの中の GUID が <paramref name="type"/> を指すファイル(ルートからの相対)。GUID はファイルごとに 1 つなので、
    /// ファイルと同じ名前のスクリプトがあれば、そのスクリプトだけを指す。なければ、ファイルの中のどれかは決められないので、すべてを指すとみなす。
    /// 抽象クラスとジェネリックのクラスはアセットに付かないので、同じ名前でも、ほかのスクリプトを指すことがあるとみなす。
    /// </summary>
    public static async Task<IReadOnlyList<string>> FilesAsync(string root, Solution solution, INamedTypeSymbol type, CancellationToken ct)
    {
        var files = new HashSet<string>(StringComparer.Ordinal);
        foreach (var tree in type.DeclaringSyntaxReferences.Select(r => r.SyntaxTree))
        {
            if (WorkspaceHost.RelativePath(root, tree.FilePath) is { } path && solution.GetDocument(tree) is { } document
                && ((HasNameOf(path, type) && CanBeAttached(type)) || !await HasScriptWithItsNameAsync(document, path, ct)))
            {
                files.Add(path);
            }
        }
        return [.. files.OrderBy(f => !HasNameOf(f, type)).ThenBy(f => f, StringComparer.Ordinal)];
    }

    public static bool HasNameOf(string path, INamedTypeSymbol type) => Path.GetFileNameWithoutExtension(path) == type.Name;

    static bool CanBeAttached(INamedTypeSymbol type) => type is { IsAbstract: false, IsGenericType: false };

    static async Task<bool> HasScriptWithItsNameAsync(Document document, string path, CancellationToken ct)
    {
        var name = Path.GetFileNameWithoutExtension(path);
        foreach (var declaration in Classes((await document.GetSyntaxRootAsync(ct))!).Where(c => c.Identifier.ValueText == name))
        {
            if ((await document.GetSemanticModelAsync(ct))!.GetDeclaredSymbol(declaration, ct) is { } type && IsScript(type) && CanBeAttached(type))
            {
                return true;
            }
        }
        return false;
    }

    public static IEnumerable<ClassDeclarationSyntax> Classes(SyntaxNode root) =>
        root.DescendantNodes(n => n is CompilationUnitSyntax or BaseNamespaceDeclarationSyntax or TypeDeclarationSyntax).OfType<ClassDeclarationSyntax>();

    /// <summary>アセットから <paramref name="symbol"/> を使えるなら、アセットの中で探すもの。使えなければ null。</summary>
    /// <param name="related">参照を探したシンボル(オーバーライド元と先、インターフェースのメンバーを含む)。</param>
    public static async Task<AssetSearch?> AssetSearchAsync(
        string root, Solution solution, ISymbol symbol, IEnumerable<ISymbol> related, string kind, CancellationToken ct)
    {
        if (!symbol.Locations.Any(l => l.IsInSource))
        {
            return null;
        }
        var types = new Dictionary<object, INamedTypeSymbol>();
        string? method = null;
        switch (symbol)
        {
            case INamedTypeSymbol type when kind == "all":
                types[ReferenceFinder.Key(type)] = type;
                break;
            // UnityEvent は引数を 4 つまで渡せる
            case IMethodSymbol { MethodKind: MethodKind.Ordinary, IsStatic: false, IsGenericMethod: false, Parameters.Length: <= 4 } when kind is "all" or "calls":
                method = symbol.Name;
                break;
            case IPropertySymbol { IsStatic: false, IsIndexer: false, SetMethod: { DeclaredAccessibility: Accessibility.Public } setter } when kind is "all" or "writes":
                method = setter.Name;
                break;
            default:
                return null;
        }
        if (method is not null)
        {
            foreach (var owner in related.Select(s => s.ContainingType).OfType<INamedTypeSymbol>().Where(t => t.TypeKind == TypeKind.Class))
            {
                types.TryAdd(ReferenceFinder.Key(owner), owner);
                // オーバーライド元の派生クラスは、別のオーバーライドを持つことがあるので足さない
                if (IsStrictBase(owner, symbol.ContainingType))
                {
                    continue;
                }
                foreach (var derived in await SymbolFinder.FindDerivedClassesAsync(owner, solution, transitive: true, cancellationToken: ct))
                {
                    types.TryAdd(ReferenceFinder.Key(derived), derived);
                }
            }
        }
        var scripts = new List<ScriptType>();
        foreach (var type in types.Values.Where(IsScript))
        {
            scripts.Add(new ScriptType(MetadataName(type), await FilesAsync(root, solution, type, ct)));
        }
        return scripts.Count > 0 ? new AssetSearch([.. scripts.OrderBy(s => s.Name, StringComparer.Ordinal)], method) : null;
    }

    static bool IsStrictBase(INamedTypeSymbol type, INamedTypeSymbol derived)
    {
        for (var t = derived.BaseType; t is not null; t = t.BaseType)
        {
            if (ReferenceFinder.Key(t).Equals(ReferenceFinder.Key(type)))
            {
                return true;
            }
        }
        return false;
    }

    /// <summary>Unity がアセットに書く形の名前(<c>Game.Outer+Inner</c>)。</summary>
    public static string MetadataName(INamedTypeSymbol type) =>
        type.ContainingType is { } outer ? $"{MetadataName(outer)}+{type.MetadataName}"
        : type.ContainingNamespace.IsGlobalNamespace ? type.MetadataName
        : $"{type.ContainingNamespace.ToDisplayString()}.{type.MetadataName}";
}

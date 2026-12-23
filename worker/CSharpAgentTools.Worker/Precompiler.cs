using Microsoft.CodeAnalysis;

namespace CSharpAgentTools.Worker;

/// <summary>
/// 検索が要るプロジェクトを、先に並列でコンパイルする。Roslyn の検索は、要るプロジェクトを 1 つずつ順にコンパイルするので、
/// 起動直後や読み直しの直後は、コアが余っていても待たされる。コンパイルの順番を変えるだけで、検索の結果は変えない。
/// </summary>
internal static class Precompiler
{
    /// <summary><paramref name="projects"/> と、その推移的な依存を、並列にコンパイルする。</summary>
    public static Task CompileAsync(Solution solution, IEnumerable<ProjectId> projects, CancellationToken ct)
    {
        var graph = solution.GetProjectDependencyGraph();
        var all = new HashSet<ProjectId>();
        foreach (var id in projects)
        {
            all.Add(id);
            all.UnionWith(graph.GetProjectsThatThisProjectTransitivelyDependsOn(id));
        }
        // 依存の順には並べない。同じ依存を待つコンパイルは Roslyn が 1 つにまとめる。段に分けて待つより速かった
        return Parallel.ForEachAsync(all, ct, async (id, token) => await solution.GetProject(id)!.GetCompilationAsync(token));
    }

    /// <summary>
    /// <see cref="SearchesDependents"/> なシンボルを定義するプロジェクトと、推移的にそれに依存するプロジェクト。
    /// ソースにないシンボル(DLL のメンバー)なら、その DLL を参照するプロジェクト(使えるのは、そのプロジェクトだけ)。
    /// shortcut: DLL はファイル名で探す。ファイル名がアセンブリ名と違う DLL のシンボルでは何もしない(今と同じ速さのまま)。遅いと分かったら、参照の中身で探す
    /// </summary>
    public static IReadOnlyCollection<ProjectId> Dependents(Solution solution, IEnumerable<ISymbol> symbols, string kind)
    {
        var graph = solution.GetProjectDependencyGraph();
        var all = new HashSet<ProjectId>();
        foreach (var symbol in symbols.Where(s => SearchesDependents(s, kind)))
        {
            var defining = symbol.Locations
                .Where(l => l.IsInSource)
                .Select(l => solution.GetDocument(l.SourceTree)?.Project.Id)
                .OfType<ProjectId>()
                .ToList();
            if (defining.Count == 0)
            {
                var dll = symbol.ContainingAssembly?.Name;
                all.UnionWith(solution.Projects
                    .Where(p => p.MetadataReferences.OfType<PortableExecutableReference>()
                        .Any(r => string.Equals(Path.GetFileNameWithoutExtension(r.FilePath), dll, StringComparison.OrdinalIgnoreCase)))
                    .Select(p => p.Id));
                continue;
            }
            foreach (var id in defining)
            {
                all.Add(id);
                all.UnionWith(graph.GetProjectsThatTransitivelyDependOnThisProject(id));
            }
        }
        return all;
    }

    /// <summary>
    /// Roslyn の検索が、依存する側のプロジェクトをすべて順にコンパイルすることになるシンボルか。
    /// そうでないシンボル(非公開のフィールド、internal の型の中のメンバーなど)では、Roslyn は少しのプロジェクトしかコンパイルしない。
    /// そこで依存する側をすべてコンパイルすると、かえって遅くなる(計測で 4.5 秒が 9.7 秒になった)ので、広がる検索のときだけにする。
    /// 条件は、計測した SymbolFinder の動きに合わせてある。外れても検索の結果は変わらず、速さだけが変わる。
    /// shortcut: internal のシンボルの参照は対象にしない(今と同じ速さのまま)。遅いと分かったら、InternalsVisibleTo の相手だけを対象に足す
    /// </summary>
    internal static bool SearchesDependents(ISymbol symbol, string kind)
    {
        var references = kind != "implementations";
        // 参照の検索は、外から見えるシンボルでは、依存する側をすべて調べる。型が sealed でも構造体でも同じ
        if (references && symbol is INamedTypeSymbol or IMethodSymbol or IPropertySymbol or IEventSymbol or IFieldSymbol && IsPublic(symbol))
        {
            return true;
        }
        switch (symbol)
        {
            case INamedTypeSymbol type:
                // 派生・実装の検索は、型が非公開でも依存する側をすべて調べる
                return kind is "all" or "implementations" && (type.TypeKind == TypeKind.Interface || CanBeDerived(type));
            case IMethodSymbol or IPropertySymbol or IEventSymbol:
                // 実装・オーバーライドの検索は、派生する型を探す。実装しているインターフェースのメンバーの検索も、
                // 公開のメンバーでは派生クラスを探す(派生クラスが、基底のメンバーでインターフェースを実装できるため)
                var container = symbol.ContainingType;
                return container?.TypeKind == TypeKind.Interface
                    || ((symbol.IsVirtual || symbol.IsAbstract || symbol.IsOverride) && CanBeDerived(container))
                    || (references && symbol.DeclaredAccessibility == Accessibility.Public && CanBeDerived(container));
            default:
                return false;
        }
    }

    /// <summary>
    /// Roslyn が派生クラスを探す型か。sealed のクラスと構造体では探さない。
    /// ソースの static のクラスは IsSealed が false なので、Roslyn は探す(計測でも、依存する側をすべてコンパイルしていた)。
    /// </summary>
    static bool CanBeDerived(INamedTypeSymbol? type) => type is { TypeKind: TypeKind.Class, IsSealed: false };

    /// <summary>アセンブリの外から見えるか(シンボルと、それを囲む型がすべて公開)。</summary>
    static bool IsPublic(ISymbol symbol)
    {
        for (var s = symbol; s is not null and not INamespaceSymbol; s = s.ContainingType)
        {
            if (s.DeclaredAccessibility is not (Accessibility.Public or Accessibility.Protected or Accessibility.ProtectedOrInternal))
            {
                return false;
            }
        }
        return true;
    }
}

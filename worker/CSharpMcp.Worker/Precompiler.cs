using Microsoft.CodeAnalysis;

namespace CSharpMcp.Worker;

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
    /// ソースにないシンボル(DLL のメンバー)なら、どのプロジェクトからも使えるので、すべてのプロジェクト。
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
                return solution.ProjectIds;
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
    /// フィールドや非公開の構造体などでは、Roslyn は名前のあるプロジェクトしかコンパイルしない。
    /// そこで依存する側をすべてコンパイルすると、かえって遅くなるので、広がる検索のときだけにする。
    /// 条件は SymbolFinder の動きに合わせてある。外れても検索の結果は変わらず、速さだけが変わる。
    /// shortcut: internal の型の参照は対象にしない(今と同じ速さのまま)。遅いと分かったら、InternalsVisibleTo の相手だけを対象に足す
    /// </summary>
    internal static bool SearchesDependents(ISymbol symbol, string kind)
    {
        var references = kind != "implementations";
        switch (symbol)
        {
            case INamedTypeSymbol type:
                // 派生・実装の検索は、型が非公開でも依存する側をすべて調べる。参照の検索は、公開の型のときだけ
                return (kind is "all" or "implementations" && type.TypeKind is TypeKind.Class or TypeKind.Interface)
                    || (references && IsPublic(type));
            case IMethodSymbol or IPropertySymbol or IEventSymbol:
                // 実装・オーバーライドの検索は、派生する型を探す。実装しているインターフェースのメンバーの検索も、
                // 公開のメンバーでは派生クラスを探す(派生クラスが、基底のメンバーでインターフェースを実装できるため)
                return symbol.ContainingType?.TypeKind == TypeKind.Interface
                    || symbol.IsVirtual || symbol.IsAbstract || symbol.IsOverride
                    || (references && symbol.DeclaredAccessibility == Accessibility.Public
                        && symbol.ContainingType?.TypeKind is TypeKind.Class or TypeKind.Struct);
            default:
                return false;
        }
    }

    static bool IsPublic(INamedTypeSymbol type)
    {
        for (var t = type; t is not null; t = t.ContainingType)
        {
            if (t.DeclaredAccessibility is not (Accessibility.Public or Accessibility.Protected or Accessibility.ProtectedOrInternal))
            {
                return false;
            }
        }
        return true;
    }
}

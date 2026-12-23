using System.Text.Json;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;

namespace CSharpAgentTools.Worker.Tests;

/// <summary>参照の検索の前に行う、並列のコンパイル。プロジェクトは A ← B ← C(C が B を、B が A を参照)と、独立の D。</summary>
public class PrecompilerTests
{
    const string Source = """
        public class PublicClass
        {
            public int Field;
            public void PublicMethod() { int local = 0; local++; }
            void PrivateMethod() {}
            protected virtual void VirtualMethod() {}
            public int PublicProperty { get; set; }
            struct PrivateStruct {}
        }
        public struct PublicStruct { public void StructMethod() {} }
        public interface IThing { void InterfaceMethod(); }
        class InternalClass
        {
            public void InternalClassMethod() {}
            public struct NestedStruct { public int NestedField; public void NestedMethod() {} }
        }
        sealed class SealedInternalClass {}
        public sealed class SealedClass : PublicClass
        {
            public void SealedMethod() {}
            protected override void VirtualMethod() {}
        }
        public static class StaticClass { public static void StaticMethod() {} }
        """;

    readonly Solution _solution;
    readonly ProjectId _a, _b, _c, _d;

    /// <summary>B と D だけが参照する DLL。</summary>
    static readonly string s_linqDll = typeof(Enumerable).Assembly.Location;

    public PrecompilerTests()
    {
        var workspace = new AdhocWorkspace();
        ProjectId Add(string name, string source, ProjectId[] references, params string[] dlls)
        {
            var project = workspace.AddProject(ProjectInfo.Create(
                ProjectId.CreateNewId(), VersionStamp.Default, name, name, LanguageNames.CSharp,
                compilationOptions: new CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary),
                metadataReferences: dlls.Prepend(typeof(object).Assembly.Location).Select(d => MetadataReference.CreateFromFile(d)),
                projectReferences: references.Select(r => new ProjectReference(r))));
            workspace.AddDocument(project.Id, name + ".cs", Microsoft.CodeAnalysis.Text.SourceText.From(source));
            return project.Id;
        }
        _a = Add("A", Source, []);
        _b = Add("B", "class InB {}", [_a], s_linqDll);
        _c = Add("C", "class InC {}", [_b]);
        _d = Add("D", "class InD {}", [], s_linqDll);
        _solution = workspace.CurrentSolution;
    }

    bool Compiled(ProjectId id) => _solution.GetProject(id)!.TryGetCompilation(out _);

    /// <summary>A の中で、名前が <paramref name="name"/> の宣言のシンボル。</summary>
    async Task<ISymbol> SymbolAsync(string name)
    {
        var document = _solution.GetProject(_a)!.Documents.Single();
        var model = (await document.GetSemanticModelAsync())!;
        var root = await document.GetSyntaxRootAsync();
        // 「型.メンバー」なら、その型のメンバー。名前だけなら、最初に見つかった宣言
        var (type, member) = name.Split('.') is [var t, var m] ? (t, m) : (null, name);
        return root!.DescendantNodes().Select(n => model.GetDeclaredSymbol(n))
            .First(s => s?.Name == member && (type is null || s.ContainingType?.Name == type))!;
    }

    [Fact]
    public void Worker_UsesServerGc()
    {
        // 並列のコンパイルは、既定の GC では GC の停止で数コアしか使えない
        var path = Path.Combine(AppContext.BaseDirectory, "csharp-agent-tools-worker.runtimeconfig.json");
        using var json = JsonDocument.Parse(File.ReadAllText(path));
        var properties = json.RootElement.GetProperty("runtimeOptions").GetProperty("configProperties");
        Assert.True(properties.TryGetProperty("System.GC.Server", out var server) && server.GetBoolean());
    }

    [Fact]
    public async Task CompileAsync_CompilesProjectsAndDependencies()
    {
        await Precompiler.CompileAsync(_solution, [_c], CancellationToken.None);

        Assert.True(Compiled(_a));
        Assert.True(Compiled(_b));
        Assert.True(Compiled(_c));
        Assert.False(Compiled(_d));
    }

    [Fact]
    public async Task CompileAsync_Canceled_Throws()
    {
        await Assert.ThrowsAnyAsync<OperationCanceledException>(
            () => Precompiler.CompileAsync(_solution, [_c], new CancellationToken(canceled: true)));
    }

    [Theory]
    // 参照の検索: 外から見えるシンボル(囲む型もすべて公開)では、依存する側をすべて調べる。型が sealed でも構造体でも同じ
    [InlineData("PublicClass", "calls", true)]
    [InlineData("PublicStruct", "all", true)]
    [InlineData("PublicMethod", "all", true)]
    [InlineData("PublicProperty", "writes", true)]
    [InlineData("StructMethod", "all", true)]
    [InlineData("SealedMethod", "all", true)]
    [InlineData("StaticMethod", "all", true)]
    [InlineData("Field", "all", true)]
    [InlineData("SealedClass.VirtualMethod", "all", true)] // protected も外から見える
    [InlineData("InternalClass", "calls", false)]
    [InlineData("PrivateStruct", "all", false)]
    [InlineData("PrivateMethod", "all", false)]
    [InlineData("NestedStruct", "all", false)] // 囲む型が internal
    [InlineData("NestedField", "all", false)]
    [InlineData("local", "all", false)]
    // 派生・実装の検索: 型が非公開でも調べる。sealed のクラスと構造体では探さない。
    // static のクラスは、Roslyn が sealed として扱わないので探す
    [InlineData("PublicClass", "implementations", true)]
    [InlineData("InternalClass", "all", true)]
    [InlineData("IThing", "implementations", true)]
    [InlineData("StaticClass", "implementations", true)]
    [InlineData("SealedInternalClass", "all", false)]
    [InlineData("PublicStruct", "implementations", false)]
    // メンバーの実装・オーバーライドの検索は、派生できる型のメンバーのときだけ派生クラスを探す
    [InlineData("VirtualMethod", "implementations", true)]
    [InlineData("InterfaceMethod", "implementations", true)]
    [InlineData("PublicMethod", "implementations", false)]
    [InlineData("SealedClass.VirtualMethod", "implementations", false)]
    [InlineData("StructMethod", "implementations", false)]
    // 実装しているインターフェースのメンバーの検索は、公開のメンバーでは派生クラスを探す。構造体では探さない
    [InlineData("InternalClass.InternalClassMethod", "all", true)]
    [InlineData("NestedMethod", "all", false)]
    public async Task SearchesDependents(string name, string kind, bool expected)
    {
        Assert.Equal(expected, Precompiler.SearchesDependents(await SymbolAsync(name), kind));
    }

    [Fact]
    public async Task Dependents_SourceSymbol_DefiningProjectAndItsDependents()
    {
        var projects = Precompiler.Dependents(_solution, [await SymbolAsync("PublicClass")], "all");

        Assert.Equal(new[] { _a, _b, _c }.ToHashSet(), projects.ToHashSet());
    }

    [Fact]
    public async Task Dependents_SymbolThatStaysInItsProject_Nothing()
    {
        Assert.Empty(Precompiler.Dependents(_solution, [await SymbolAsync("PrivateMethod")], "all"));
    }

    [Fact]
    public async Task Dependents_MetadataSymbol_ProjectsThatReferenceTheDll()
    {
        var compilation = (await _solution.GetProject(_d)!.GetCompilationAsync())!;
        var toString = compilation.GetSpecialType(SpecialType.System_Object).GetMembers("ToString").Single();
        var enumerable = compilation.GetTypeByMetadataName("System.Linq.Enumerable")!;

        Assert.Equal(new[] { _a, _b, _c, _d }.ToHashSet(), Precompiler.Dependents(_solution, [toString], "all").ToHashSet());
        // C は B に依存するが、DLL を参照していないので、その型を使えない
        Assert.Equal(new[] { _b, _d }.ToHashSet(), Precompiler.Dependents(_solution, [enumerable], "all").ToHashSet());
    }
}

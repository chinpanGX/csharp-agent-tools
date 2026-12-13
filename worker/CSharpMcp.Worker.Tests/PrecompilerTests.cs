using System.Text.Json;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;

namespace CSharpMcp.Worker.Tests;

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
        public struct PublicStruct {}
        public interface IThing { void InterfaceMethod(); }
        class InternalClass {}
        """;

    readonly Solution _solution;
    readonly ProjectId _a, _b, _c, _d;

    public PrecompilerTests()
    {
        var workspace = new AdhocWorkspace();
        ProjectId Add(string name, string source, params ProjectId[] references)
        {
            var project = workspace.AddProject(ProjectInfo.Create(
                ProjectId.CreateNewId(), VersionStamp.Default, name, name, LanguageNames.CSharp,
                compilationOptions: new CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary),
                metadataReferences: [MetadataReference.CreateFromFile(typeof(object).Assembly.Location)],
                projectReferences: references.Select(r => new ProjectReference(r))));
            workspace.AddDocument(project.Id, name + ".cs", Microsoft.CodeAnalysis.Text.SourceText.From(source));
            return project.Id;
        }
        _a = Add("A", Source);
        _b = Add("B", "class InB {}", _a);
        _c = Add("C", "class InC {}", _b);
        _d = Add("D", "class InD {}");
        _solution = workspace.CurrentSolution;
    }

    bool Compiled(ProjectId id) => _solution.GetProject(id)!.TryGetCompilation(out _);

    /// <summary>A の中で、名前が <paramref name="name"/> の宣言のシンボル。</summary>
    async Task<ISymbol> SymbolAsync(string name)
    {
        var document = _solution.GetProject(_a)!.Documents.Single();
        var model = (await document.GetSemanticModelAsync())!;
        var root = await document.GetSyntaxRootAsync();
        return root!.DescendantNodes().Select(n => model.GetDeclaredSymbol(n)).First(s => s?.Name == name)!;
    }

    [Fact]
    public void Worker_UsesServerGc()
    {
        // 並列のコンパイルは、既定の GC では GC の停止で数コアしか使えない
        var path = Path.Combine(AppContext.BaseDirectory, "csharp-mcp-worker.runtimeconfig.json");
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
    // 型: 派生・実装の検索(クラスとインターフェース)か、公開の型の参照の検索
    [InlineData("PublicClass", "all", true)]
    [InlineData("PublicClass", "calls", true)]
    [InlineData("PublicClass", "implementations", true)]
    [InlineData("InternalClass", "all", true)]
    [InlineData("InternalClass", "calls", false)]
    [InlineData("IThing", "implementations", true)]
    [InlineData("PublicStruct", "all", true)]
    [InlineData("PublicStruct", "implementations", false)]
    [InlineData("PrivateStruct", "all", false)]
    // メンバー: 実装・オーバーライドがありうるか、公開(実装しているインターフェースのメンバーを、派生クラスから探す)
    [InlineData("PublicMethod", "all", true)]
    [InlineData("PublicMethod", "implementations", false)]
    [InlineData("PublicProperty", "writes", true)]
    [InlineData("PrivateMethod", "all", false)]
    [InlineData("VirtualMethod", "all", true)]
    [InlineData("VirtualMethod", "implementations", true)]
    [InlineData("InterfaceMethod", "implementations", true)]
    // それ以外
    [InlineData("Field", "all", false)]
    [InlineData("local", "all", false)]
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
        Assert.Empty(Precompiler.Dependents(_solution, [await SymbolAsync("Field")], "all"));
    }

    [Fact]
    public async Task Dependents_MetadataSymbol_AllProjects()
    {
        var compilation = (await _solution.GetProject(_d)!.GetCompilationAsync())!;
        var toString = compilation.GetSpecialType(SpecialType.System_Object).GetMembers("ToString").Single();

        var projects = Precompiler.Dependents(_solution, [toString], "all");

        Assert.Equal(new[] { _a, _b, _c, _d }.ToHashSet(), projects.ToHashSet());
    }
}

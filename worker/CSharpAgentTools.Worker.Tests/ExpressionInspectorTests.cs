namespace CSharpAgentTools.Worker.Tests;

public class ExpressionInspectorTests : IDisposable
{
    const string Path = "Assets/Player.cs";

    const string Extensions = """
        using System.Collections.Generic;
        namespace Game.Core
        {
            public static class FastLinq
            {
                public static List<T> Where<T>(this List<T> source, System.Func<T, bool> f) => source;
            }
        }
        """;

    const string Player = """
        using System.Collections.Generic;
        using System.Linq;
        using Game.Core;
        using UnityEngine;

        public class Enemy : MonoBehaviour { public int Hp; public Enemy Next; }

        public class Player : MonoBehaviour
        {
            Enemy enemy;
            void Run(int[] array, List<int> list)
            {
                var alive = array.Length > 0;
                var a = array.Where(x => x > 0);
                var b = list.Where(x => x > 0);
                /* 𠮷 */ var after = alive;
                var hp = enemy?.Hp;
                var e = enemy ?? this.enemy;
                var made = new Enemy();
                var next = enemy.Next?.Next;
                foreach (var item in list) { }
                enemy.Missing();
                string text = null;
            }
        }
        """;

    const string CasesPath = "Assets/Cases.cs";

    const string Cases = """
        using System.Collections.Generic;
        namespace Game.Deep { class A { } }
        class Broken
        {
            void Body() { int bad = "text"; }
        }
        class Lost : MissingBase { }
        class Cases
        {
            System.Func<int> make;
            Gone gone;
            List<Gone> many;
            Lost lost;
            void Take(int n) { }
            void Generic<T, U>(T item, U derived) where T : UnityEngine.MonoBehaviour where U : T
            {
                Lost unset;
                var i = item;
                var d = derived;
                var s = unset;
            }
            void Run()
            {
                make();
                Take("text");
                var g = gone;
                var m = many;
                var l = lost;
        #if NEVER_DEFINED
                int hidden = 1;
        #endif
            }
        }
        """;

    readonly FakeUnityProject _p = new();
    readonly WorkspaceHost _host = new();

    public ExpressionInspectorTests()
    {
        _p.Write("Assets/Core/FastLinq.cs", Extensions);
        _p.Write(Path, Player);
        _p.Csproj("Game.Core", ["Assets/Core/FastLinq.cs"]);
        _p.Write(CasesPath, Cases);
        _p.Csproj("Assembly-CSharp", [Path, CasesPath], projectReferences: ["Game.Core"]);
        _host.Load(_p.Root);
    }

    public void Dispose() => _p.Dispose();

    async Task<ExpressionAnswer> At(string needle, int occurrence = 1, int skip = 0, string path = Path)
    {
        var (line, column) = _p.Locate(path, needle, occurrence);
        var r = await _host.InspectExpressionAsync(path, line, column + skip, CancellationToken.None);
        return Assert.Single(r.Answers);
    }

    Task<ExpressionAnswer> InCases(string needle) => At(needle, path: CasesPath);

    [Fact]
    public async Task DelegateVariableGivesItsOwnTypeNotTheResultOfTheCall()
    {
        var make = await InCases("make();");
        Assert.Equal(("System.Func<int>", "Field"), (make.Type, make.Symbol?.Kind));
    }

    [Fact]
    public async Task ErrorIsTheOneOfThePosition()
    {
        // 本体の中のエラーは、宣言の名前のエラーではない
        Assert.Null((await InCases("Broken")).Error);
        Assert.Null((await InCases("Body")).Error);
        // 引数が合わない呼び出しは、エラーの場所が引数にある
        var take = await InCases("Take(\"text\")");
        Assert.Null(take.Symbol);
        Assert.Contains("CS1503", take.Error);
    }

    [Fact]
    public async Task UnresolvedTypesAndBasesAreReported()
    {
        Assert.Contains("'Gone'", (await InCases("g = gone")).Error);
        Assert.Contains("'Gone'", (await InCases("m = many")).Error);
        Assert.Contains("'MissingBase'", (await InCases("l = lost")).Error);
        // ほかのエラーがあっても、基底型が欠けたことを知らせる
        var (line, column) = _p.Locate(CasesPath, "unset;", 2);
        var unset = Assert.Single((await _host.InspectExpressionAsync(CasesPath, line, column, CancellationToken.None)).Answers);
        Assert.Contains("CS0165", unset.Error);
        Assert.Contains("'MissingBase'", unset.Error);
    }

    [Fact]
    public async Task TypeParameterGivesTheBasesOfItsConstraint()
    {
        string[] bases = ["UnityEngine.MonoBehaviour", "UnityEngine.Behaviour", "UnityEngine.Component", "UnityEngine.Object", "object"];
        Assert.Equal(bases, (await InCases("i = item")).BaseTypes);
        Assert.Equal(bases, (await InCases("d = derived")).BaseTypes);
    }

    [Fact]
    public async Task InactiveBranchIsNamedAsTheReason()
    {
        var (line, column) = _p.Locate(CasesPath, "hidden");
        var e = await Assert.ThrowsAsync<RpcException>(() => _host.InspectExpressionAsync(CasesPath, line, column, CancellationToken.None));
        Assert.Contains("#if", e.Message);
    }

    [Fact]
    public async Task ManyDefinitionsAreCutAndCounted()
    {
        _p.Write(CasesPath, string.Join('\n', Enumerable.Range(0, 15).Select(i => $"namespace Game.Deep {{ class A{i} {{ }} }}")));
        _host.EnqueueFilesChanged([CasesPath]);
        var symbol = (await InCases("Deep")).Symbol!;
        Assert.Equal((10, 5), (symbol.Locations.Count, symbol.MoreLocations));
    }

    [Fact]
    public async Task VarGivesTheInferredType()
    {
        Assert.Equal("bool", (await At("var alive")).Type);
        Assert.Equal("System.Collections.Generic.IEnumerable<int>", (await At("var a ")).Type);
        Assert.Equal("int", (await At("var item")).Type);
        Assert.Equal("int?", (await At("var hp")).Type);
        // 宣言した名前の位置でも、その型を返す
        var name = await At("alive");
        Assert.Equal(("bool", "alive"), (name.Type, name.Symbol?.Name));
    }

    [Fact]
    public async Task ExtensionMethodCallGivesTheDeclaringTypeAndWhereItIsDefined()
    {
        var linq = await At("Where(x");
        Assert.StartsWith("System.Linq.Enumerable.Where<int>(", linq.Symbol?.Name);
        Assert.Equal("System.Linq.Enumerable", linq.Symbol?.ContainingType);
        Assert.Equal("System.Linq", linq.Symbol?.Assembly);
        Assert.Empty(linq.Symbol!.Locations);
        Assert.Equal("System.Collections.Generic.IEnumerable<int>", linq.Type);

        var own = await At("Where(x", occurrence: 2);
        Assert.Equal("Game.Core.FastLinq", own.Symbol?.ContainingType);
        Assert.Equal("Game.Core", own.Symbol?.Assembly);
        var (line, column) = _p.Locate("Assets/Core/FastLinq.cs", "Where");
        Assert.Equal(new SourcePlace("Assets/Core/FastLinq.cs", line, column), Assert.Single(own.Symbol!.Locations));
    }

    [Fact]
    public async Task NullOperatorsGiveTheTypeOfTheLeftOperandAndItsBases()
    {
        foreach (var r in new[] { await At("?.Hp"), await At("?.Hp", skip: 1), await At("?? this"), await At("?? this", skip: 1), await At("?.Next") })
        {
            Assert.Equal("Enemy", r.Type);
            Assert.Equal(
                ["UnityEngine.MonoBehaviour", "UnityEngine.Behaviour", "UnityEngine.Component", "UnityEngine.Object", "object"],
                r.BaseTypes);
        }
    }

    [Fact]
    public async Task ConstructorTypeAndUnresolvedNames()
    {
        var created = await At("new Enemy()");
        Assert.Equal("Enemy", created.Type);
        Assert.Equal("Enemy.Enemy()", created.Symbol?.Name);
        // 型の名前は、その型
        Assert.Equal("Enemy", (await At("Enemy enemy")).Type);
        // 解決できない呼び出しは、解決先なしと、コンパイラの理由
        var missing = await At("Missing");
        Assert.Null(missing.Symbol);
        Assert.Contains("CS1061", missing.Error);
    }

    [Fact]
    public async Task PositionsAreOneBasedUtf16AndOutOfRangeIsAnError()
    {
        // 同じ行に、UTF-16 で 2 単位の文字がある
        Assert.Equal("bool", (await At("var after")).Type);
        foreach (var (line, column) in new[] { (0, 1), (1, 0), (9999, 1), (1, 9999) })
        {
            await Assert.ThrowsAsync<RpcException>(() => _host.InspectExpressionAsync(Path, line, column, CancellationToken.None));
        }
        // 式も名前もない位置
        var (l, c) = _p.Locate(Path, "{ public int Hp");
        await Assert.ThrowsAsync<RpcException>(() => _host.InspectExpressionAsync(Path, l, c, CancellationToken.None));
        await Assert.ThrowsAsync<RpcException>(() => _host.InspectExpressionAsync("Assets/None.cs", 1, 1, CancellationToken.None));
    }

    [Fact]
    public async Task AnswersFromTheChangedText()
    {
        _p.Write(Path, Player.Replace("array.Length > 0", "array.Length"));
        _host.EnqueueFilesChanged([Path]);
        Assert.Equal("int", (await At("var alive")).Type);
    }
}

public class ExpressionInspectorTargetTests
{
    [Fact]
    public async Task TargetsThatDifferAreReportedByNameAndTheSameAnswerOnce()
    {
        using var p = DotnetProbe.Create(restore: false);
        p.Write("Lib/Inspect.cs", """
            namespace Lib;
            public class Inspect
            {
            #if NET10_0_OR_GREATER
                static long Value() => 1;
            #else
                static int Value() => 1;
            #endif
                void Run() { var differs = Value(); var same = 1; }
            }
            """);
        p.Restore(DotnetProbe.Slnx);
        var host = new WorkspaceHost();
        host.LoadDotnet(p.Root, [DotnetProbe.Slnx]);
        async Task<ExpressionResult> At(string needle)
        {
            var lines = File.ReadAllLines(p.Full("Lib/Inspect.cs"));
            var line = Array.FindIndex(lines, l => l.Contains(needle, StringComparison.Ordinal));
            return await host.InspectExpressionAsync("Lib/Inspect.cs", line + 1, lines[line].IndexOf(needle, StringComparison.Ordinal) + 1, CancellationToken.None);
        }
        var differs = await At("var differs");
        Assert.Equal(2, differs.Answers.Count);
        Assert.Contains(differs.Answers, a => a.Type == "int" && a.Projects!.Single().Contains("net8.0"));
        Assert.Contains(differs.Answers, a => a.Type == "long" && a.Projects!.Single().Contains("net10.0"));
        var same = Assert.Single((await At("var same")).Answers);
        Assert.Equal("int", same.Type);
        Assert.Null(same.Projects);
    }
}

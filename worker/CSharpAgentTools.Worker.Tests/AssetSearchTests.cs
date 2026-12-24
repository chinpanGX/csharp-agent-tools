namespace CSharpAgentTools.Worker.Tests;

/// <summary>参照を探したシンボルを、Unity のアセットの中でどう探すか。</summary>
public class AssetSearchTests : IDisposable
{
    const string EnemyPath = "Assets/Enemy.cs";

    const string Enemy = """
        using UnityEngine;
        namespace Game
        {
            public interface IHit { void Hit(int damage); }
            public class Enemy : MonoBehaviour, IHit
            {
                public int hp;
                public float Speed { get; set; }
                public float Fixed { get; private set; }
                public virtual void Hit(int damage) {}
                public void Two(int a, int b) {}
                public static void Shared() {}
                public class Part : ScriptableObject { public void Break() {} }
            }
            public class Helper : MonoBehaviour {}
            public class Plain { public void Hit(int damage) {} }
        }
        """;

    const string Boss = """
        namespace Game
        {
            public partial class Boss : Enemy { public override void Hit(int damage) {} }
            public class Minion : Boss {}
        }
        """;

    readonly FakeUnityProject _p = new();
    readonly WorkspaceHost _host = new();

    public AssetSearchTests()
    {
        _p.Write(EnemyPath, Enemy);
        _p.Write("Assets/Bosses.cs", Boss);
        _p.Write("Assets/Boss.cs", "namespace Game { public partial class Boss {} }");
        _p.Csproj("Core", [EnemyPath]);
        _p.Csproj("Game", ["Assets/Bosses.cs", "Assets/Boss.cs"], ["Core"]);
        _host.Load(_p.Root);
    }

    public void Dispose() => _p.Dispose();

    async Task<string?> Search(string path, string needle, int occurrence = 1, string kind = "all")
    {
        var (line, column) = _p.Locate(path, needle, occurrence);
        var assets = (await _host.FindReferencesAsync(path, line, column, kind, CancellationToken.None)).Assets;
        return assets is null
            ? null
            : string.Join(" ", assets.Types.Select(t => $"{t.Name}={string.Join(",", t.Files)}")) + $" | {assets.Method}";
    }

    [Fact]
    public async Task AFileBelongsToTheScriptWithItsName() =>
        Assert.Equal("Game.Enemy=Assets/Enemy.cs | ", await Search(EnemyPath, "Enemy"));

    [Fact]
    public async Task AFileWithoutAScriptOfItsNameBelongsToAllItsScripts()
    {
        Assert.Equal("Game.Boss=Assets/Boss.cs,Assets/Bosses.cs | ", await Search("Assets/Bosses.cs", "Boss"));
        Assert.Equal("Game.Minion=Assets/Bosses.cs | ", await Search("Assets/Bosses.cs", "Minion"));
    }

    [Theory]
    [InlineData("Helper")]
    [InlineData("Part")]
    [InlineData("Plain")]
    [InlineData("IHit")]
    [InlineData("hp")]
    [InlineData("Two")]
    [InlineData("Shared")]
    [InlineData("Fixed")]
    public async Task SymbolsThatNoAssetCanUseAreNotLookedFor(string name) =>
        Assert.Null(await Search(EnemyPath, name));

    [Fact]
    public async Task MethodsOfPlainClassesAreNotLookedFor() => Assert.Null(await Search(EnemyPath, "Hit(int", 3));

    [Theory]
    [InlineData("all")]
    [InlineData("calls")]
    public async Task MethodsAreLookedForOnTheScriptsThatHaveThem(string kind)
    {
        // Minion は上書きしないが、Boss のメソッドを持つ
        const string All = "Game.Boss=Assets/Boss.cs,Assets/Bosses.cs Game.Enemy=Assets/Enemy.cs Game.Minion=Assets/Bosses.cs | Hit";
        Assert.Equal(All, await Search(EnemyPath, "Hit(int", 2, kind));
        Assert.Equal(All, await Search(EnemyPath, "Hit(int", 1, kind));
        Assert.Equal(All, await Search("Assets/Bosses.cs", "Hit", 1, kind));
    }

    [Theory]
    [InlineData("all")]
    [InlineData("writes")]
    public async Task PropertiesAreLookedForByTheirSetter(string kind) =>
        Assert.EndsWith(" | set_Speed", await Search(EnemyPath, "Speed", kind: kind));

    [Fact]
    public async Task OtherKindsDoNotLookInAssets()
    {
        Assert.Null(await Search(EnemyPath, "Enemy", kind: "implementations"));
        Assert.Null(await Search(EnemyPath, "Enemy", kind: "calls"));
        Assert.Null(await Search(EnemyPath, "Hit(int", 2, "writes"));
        Assert.Null(await Search(EnemyPath, "Speed", kind: "calls"));
    }
}

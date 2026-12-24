namespace CSharpAgentTools.Worker.Tests;

/// <summary>無効な <c>#if</c> の中で、参照を探したシンボルと名前が同じ行。</summary>
public class InactiveReferencesTests : IDisposable
{
    const string WidgetPath = "Assets/Core/Widget.cs";

    const string Widget = """
        public interface IRun { void Go(int speed); }
        public partial class Widget
        {
            int _secret;
            public int this[int i] => _secret;
            public void Move(int speed) { var local = speed; _secret = local; }
            public static Widget operator +(Widget a, Widget b) => a;
        #if MOBILE
            void InMove() { int local = speed; }
        #endif
            class Hidden { public int Move; }
        }
        public class HotAttribute : System.Attribute {}
        """;

    // クラスの半分が、まるごと無効なファイル
    const string Partial = """
        #if MOBILE
        public partial class Widget { void Reset() { _secret = 0; } }
        #endif
        """;

    const string Hud = """
        public class Runner : IRun { public void Go(int speed) {} }
        public class Hud
        {
            void Run(Widget w)
            {
                w.Move(1);
        #if MOBILE
                w.Move(2); // 直す
                w.Remove(3); int _secret, local, speed;
        #elif Move
                w
                    .Move(4);
        #if NESTED
                Move(5); Move(6);
        #endif
        #endif
            }
        #if MOBILE
            [Hot] Widget Make() => new Widget();
        #endif
        }
        """;

    // Core だけを参照し、Runner を知らない
    const string Tool = """
        public class Tool
        {
        #if MOBILE
            void Run(IRun r) { r.Go(1); }
        #endif
        }
        """;

    // どのプロジェクトも参照しない
    const string Unrelated = """
        #if MOBILE
        class Unrelated { Widget w; int _secret, local, speed; void Move() { Go(); } }
        #endif
        """;

    readonly FakeUnityProject _p = new();
    readonly WorkspaceHost _host = new();

    public InactiveReferencesTests()
    {
        _p.Write(WidgetPath, Widget);
        _p.Write("Assets/Core/Widget.Mobile.cs", Partial);
        _p.Write("Assets/Hud.cs", Hud);
        _p.Write("Assets/Tool.cs", Tool);
        _p.Write("Assets/Unrelated.cs", Unrelated);
        _p.Csproj("Core", [WidgetPath, "Assets/Core/Widget.Mobile.cs"]);
        _p.Csproj("Game", ["Assets/Hud.cs"], ["Core"]);
        _p.Csproj("Tool", ["Assets/Tool.cs"], ["Core"]);
        _p.Csproj("Unrelated", ["Assets/Unrelated.cs"]);
        _host.Load(_p.Root);
    }

    public void Dispose() => _p.Dispose();

    async Task<string?> Inactive(string path, string needle, int occurrence = 1, string kind = "all")
    {
        var (line, column) = _p.Locate(path, needle, occurrence);
        var r = await _host.FindReferencesAsync(path, line, column, kind, CancellationToken.None);
        return r.Inactive is { } lines ? string.Join(" ", lines.Select(l => $"{l.Path}:{l.Line}")) : null;
    }

    [Theory]
    [InlineData("all")]
    [InlineData("calls")]
    [InlineData("implementations")]
    public async Task LinesWithTheNameAreReturnedFromTheProjectsThatCanUseTheSymbol(string kind) =>
        Assert.Equal("Assets/Hud.cs:8 Assets/Hud.cs:12 Assets/Hud.cs:14", await Inactive(WidgetPath, "Move", kind: kind));

    [Fact]
    public async Task PrivateMembersAreLookedForInTheirProjectOnly() =>
        Assert.Equal("Assets/Core/Widget.Mobile.cs:2", await Inactive(WidgetPath, "_secret"));

    [Fact]
    public async Task PublicMembersOfPrivateTypesAreLookedForInTheirProjectOnly() =>
        Assert.Equal("", await Inactive(WidgetPath, "Move", occurrence: 3));

    [Fact]
    public async Task LocalsAreLookedForInTheirFileOnly() =>
        Assert.Equal($"{WidgetPath}:9", await Inactive(WidgetPath, "local"));

    [Fact]
    public async Task ParametersAreLookedForInTheirFileOnly() =>
        Assert.Equal($"{WidgetPath}:9", await Inactive(WidgetPath, "speed", occurrence: 2));

    [Fact]
    public async Task CallsThroughTheInterfaceAreFoundFromTheImplementation() =>
        Assert.Equal("Assets/Tool.cs:4", await Inactive("Assets/Hud.cs", "Go"));

    [Fact]
    public async Task ConstructorsAreLookedForByTheTypeName() =>
        Assert.Equal(
            "Assets/Core/Widget.Mobile.cs:2 Assets/Hud.cs:19",
            await Inactive(WidgetPath, "Widget"));

    [Fact]
    public async Task AttributesAreAlsoFoundInTheirShortForm() =>
        Assert.Equal("Assets/Hud.cs:19", await Inactive(WidgetPath, "HotAttribute"));

    [Fact]
    public async Task SymbolsWithoutANameAreNotLookedFor()
    {
        Assert.Null(await Inactive(WidgetPath, "this["));
        Assert.Null(await Inactive(WidgetPath, "+(Widget"));
    }

    [Fact]
    public async Task NoMatchIsAnEmptyListNotNull() =>
        Assert.Equal("", await Inactive("Assets/Hud.cs", "Hud"));
}

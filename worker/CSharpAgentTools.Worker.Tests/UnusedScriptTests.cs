namespace CSharpAgentTools.Worker.Tests;

/// <summary>アセットからもコードからも使われていないスクリプト。</summary>
public class UnusedScriptTests : IDisposable
{
    // テスト用の UnityEngine.dll にないもの
    const string Engine = """
        namespace UnityEngine
        {
            public class RuntimeInitializeOnLoadMethodAttribute : System.Attribute {}
            public class AddComponentMenu : System.Attribute { public AddComponentMenu(string name) {} }
        }
        namespace UnityEditor
        {
            public class EditorWindow : UnityEngine.ScriptableObject {}
            public class InitializeOnLoadAttribute : System.Attribute {}
            public class MenuItem : System.Attribute { public MenuItem(string name) {} }
        }
        """;

    static readonly Lazy<string> s_extraDll = new(() => FakeUnityProject.BuildDll("UnityExtra", Engine, FakeUnityProject.EngineDll));

    readonly FakeUnityProject _p = new();
    readonly List<string> _files = [];

    public void Dispose() => _p.Dispose();

    void Write(string path, string text)
    {
        _p.Write(path, text);
        _files.Add(path);
    }

    void Script(string name, string body = "", string attributes = "", string file = "") =>
        Write($"Assets/{(file == "" ? name : file)}.cs", $"using UnityEngine;\n{attributes}\npublic class {name} : MonoBehaviour {{ {body} }}\n");

    async Task<UnusedScriptsResult> Find(string[]? attached = null, string[]? files = null)
    {
        _p.Csproj("Core", _files, extraHintPaths: [s_extraDll.Value]);
        var host = new WorkspaceHost();
        host.Load(_p.Root);
        return await host.FindUnusedScriptsAsync(files ?? [.. _files], attached ?? [], CancellationToken.None);
    }

    static string Show(UnusedScriptsResult r) =>
        string.Join("\n", r.Scripts.Select(s => $"{s.Path}:{s.Line} {s.Name}{(s.Reason is null ? "" : $" ({s.Reason}: {s.At})")}"));

    [Fact]
    public async Task AScriptThatNothingUsesIsReturned()
    {
        Script("Old", "static Old s_instance; string name = \"Old\"; Old Make() => new Old();");
        Script("OnPrefab");
        var r = await Find(attached: ["Assets/OnPrefab.cs"]);
        Assert.Equal("Assets/Old.cs:3 Old", Show(r));
        Assert.Equal((2, 1, 0), (r.Checked, r.InAssets, r.InCode));
        Assert.Equal(["Assets/Old.cs"], r.Scripts[0].Files);
    }

    [Theory]
    [InlineData("public class Derived : Used { }")]
    [InlineData("public class Spawner { void Run<T>() {} void Go() { Run<Used>(); } }")]
    [InlineData("public class Spawner { object o = typeof(Used); }")]
    [InlineData("public class Spawner { Used _field; }")]
    [InlineData("public class Spawner { string s = nameof(Used); }")]
    [InlineData("public class Spawner { int n = Used.Count; }")]
    [InlineData("using U = Used; public class Spawner { U _field; }")]
    // 引数の数が違うので、シンボルが 1 つに決まらない
    [InlineData("public class Spawner { object o = new Used(1); }")]
    public async Task AnyReferenceOutsideTheScriptIsAUse(string source)
    {
        Script("Used", "public static int Count;");
        Write("Assets/Spawner.cs", source);
        var r = await Find(attached: ["Assets/Spawner.cs"]);
        Assert.Equal("", Show(r));
        Assert.Equal(1, r.InCode);
    }

    [Fact]
    public async Task MethodsThatUnityRunsByAttributeAreAUse()
    {
        Script("Boot", "[RuntimeInitializeOnLoadMethod] static void Init() {}");
        Script("Menu", "[UnityEditor.MenuItem(\"A/B\")] static void Open() {}");
        Script("Loaded", attributes: "[UnityEditor.InitializeOnLoad]");
        var r = await Find();
        Assert.Equal("", Show(r));
        Assert.Equal(3, r.InCode);
    }

    [Fact]
    public async Task ScriptsThatMayBeUsedByNameGetAReason()
    {
        Script("InString");
        Script("InInterpolation");
        Script("Inactive");
        Script("Registered", attributes: "[Register]");
        Write("Assets/RegisterAttribute.cs", "public class RegisterAttribute : System.Attribute {}");
        Script("InMenu", attributes: "[AddComponentMenu(\"X\")]");
        Script("InComment");
        Script("Inside");
        Write("Assets/Loader.cs", """
            // InComment
            public class Loader
            {
                string a = "Game.InString, Core";
                string b = $"InInterpolation{1}";
                string c = "InsideOut";
            #if MOBILE
                Inactive d;
            #endif
            }
            """);
        Assert.Equal(
            """
            Assets/Inactive.cs:3 Inactive (inactive: Assets/Loader.cs:8)
            Assets/InComment.cs:3 InComment
            Assets/InInterpolation.cs:3 InInterpolation (string: Assets/Loader.cs:5)
            Assets/InMenu.cs:3 InMenu
            Assets/Inside.cs:3 Inside
            Assets/InString.cs:3 InString (string: Assets/Loader.cs:4)
            Assets/Registered.cs:3 Registered (attribute: RegisterAttribute)
            """.ReplaceLineEndings("\n"),
            Show(await Find()));
    }

    [Fact]
    public async Task OnlyScriptsForTheRuntimeAreChecked()
    {
        Write("Assets/Plain.cs", "public class Plain {} public class Tool : UnityEditor.EditorWindow {} public struct S {}");
        Write("Assets/Data.cs", "public class Data : UnityEngine.ScriptableObject {}");
        var r = await Find();
        Assert.Equal("Assets/Data.cs:1 Data", Show(r));
        Assert.Equal(1, r.Checked);
    }

    [Fact]
    public async Task OnlyTheScriptWithTheNameOfTheFileIsOnTheAsset()
    {
        Write("Assets/Pair.cs", "public class Pair : UnityEngine.MonoBehaviour {}\npublic class Other : UnityEngine.MonoBehaviour {}");
        Write("Assets/Both.cs", "public class One : UnityEngine.MonoBehaviour {}\npublic class Two : UnityEngine.MonoBehaviour {}");
        Assert.Equal("Assets/Pair.cs:2 Other", Show(await Find(attached: ["Assets/Pair.cs", "Assets/Both.cs"])));
    }

    [Fact]
    public async Task ScriptsWithTheSameNameAreToldApart()
    {
        Write("Assets/A.cs", "namespace A { public class Same : UnityEngine.MonoBehaviour {} }");
        Write("Assets/B.cs", "namespace B { public class Same : UnityEngine.MonoBehaviour {} class User { Same s; } }");
        Assert.Equal("Assets/A.cs:1 A.Same", Show(await Find()));
    }

    [Fact]
    public async Task PartialScriptsAreCheckedOnceWithAllTheirFiles()
    {
        Write("Assets/Part.cs", "public partial class Part : UnityEngine.MonoBehaviour { Part a; }");
        Write("Assets/Part.More.cs", "public partial class Part { Part b; }");
        foreach (var files in new string[][] { [.. _files], ["Assets/Part.More.cs"] })
        {
            var r = await Find(files: files);
            Assert.Equal($"{(files.Length == 1 ? "Assets/Part.More.cs" : "Assets/Part.cs")}:1 Part", Show(r));
            Assert.Equal(1, r.Checked);
            Assert.Equal(["Assets/Part.cs", "Assets/Part.More.cs"], r.Scripts[0].Files);
        }
        Assert.Equal("", Show(await Find(attached: ["Assets/Part.cs"])));
    }

    [Fact]
    public async Task ANameThatCannotBeResolvedIsAReason()
    {
        Script("Old");
        _p.Write("Assets/Broken.cs", "public class Broken { Old o; }");
        _p.Csproj("Broken", ["Assets/Broken.cs"]); // Core を参照していない
        Assert.Equal("Assets/Old.cs:3 Old (unresolved: Assets/Broken.cs:1)", Show(await Find()));
    }

    [Fact]
    public async Task FilesOutsideTheProjectsAreReported()
    {
        Script("Old");
        var r = await Find(files: ["Assets/Old.cs", "Assets/Samples/New.cs"]);
        Assert.Equal("Assets/Old.cs:3 Old", Show(r));
        Assert.Equal(["Assets/Samples/New.cs"], r.NotInProject);
    }
}
